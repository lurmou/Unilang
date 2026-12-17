//! 后台任务：一条工作线程串行执行，独占一个数据库连接（单写者）。
//!
//! 翻译引擎用的是 `Rc`（非 `Send`），只在工作线程里构建和使用。

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;
use unilang_profiles::Registry;
use unilang_store::Store;

use crate::now;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum JobKind {
    Import {
        game: String,
        root: String,
        name: Option<String>,
    },
    Sync {
        mod_id: Option<i64>,
        #[serde(default)]
        offline: bool,
    },
    Pretranslate {
        mod_id: i64,
    },
    Translate {
        mod_id: i64,
        limit: Option<usize>,
        mt: Option<Vec<String>>,
        llm: Option<String>,
        #[serde(default)]
        no_llm: bool,
        #[serde(default)]
        no_mt: bool,
        /// 只翻这些条目（界面里勾选的）。
        #[serde(default)]
        only: Option<Vec<i64>>,
        /// 大模型上下文开关（默认全开）。
        #[serde(default)]
        no_terms: bool,
        #[serde(default)]
        no_examples: bool,
        #[serde(default)]
        no_neighbors: bool,
        /// 关闭同批重复原文去重合并（默认 false = 开启合并省 Token）。
        #[serde(default)]
        no_dedup: bool,
        /// 显式开启同实体描述/名称上下文（默认 false，仅对适配器声明的游戏生效）。
        #[serde(default)]
        with_related: bool,
        /// 仅重翻已标 `doubt = true` 且未锁定的机翻/草稿条目（不动已校对/定稿与未译条目）。
        #[serde(default)]
        only_doubt: bool,
    },
    Export {
        mod_id: i64,
        out: Option<String>,
    },
    PlaySync {
        game: String,
        game_dir: Option<String>,
        #[serde(default)]
        no_engines: bool,
        limit: Option<usize>,
    },
    PlayRemove {
        game: String,
        game_dir: Option<String>,
    },
    TmRebuild,
    /// 设置或清除工作副本（path 为空表示清除），然后重新导入。
    SetWorking {
        mod_id: i64,
        resource_id: Option<i64>,
        path: Option<String>,
    },
    /// 按英文结构导出给原作者。
    Deliver {
        mod_id: i64,
        out: Option<String>,
        #[serde(default)]
        in_place: bool,
        #[serde(default)]
        keep_newlines: bool,
        #[serde(default = "yes")]
        record: bool,
        note: Option<String>,
    },
    /// 本体官译进翻译记忆和术语库。
    Vanilla {
        game: String,
        game_dir: Option<String>,
    },
    TermExtract {
        mod_id: i64,
        min: Option<usize>,
    },
    /// 导出成 ParaTranz 的 JSON 文件。
    ParatranzExport {
        mod_id: i64,
        out: Option<String>,
    },
    /// 批量 AI 巡检：结合游戏官方背景、Mod 背景与术语表只标出疑点与建议，不覆盖译文。
    AiAudit {
        mod_id: i64,
        llm: Option<String>,
        limit: Option<usize>,
        #[serde(default)]
        only: Option<Vec<i64>>,
    },
}

/// mod 名字里只留字母数字和 `-_`，用作导出目录名。
fn safe_name(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

fn exports_dir(paths: &Paths) -> PathBuf {
    paths
        .backups
        .parent()
        .map(|p| p.join("exports"))
        .unwrap_or_else(|| PathBuf::from("exports"))
}

impl JobKind {
    pub fn label(&self) -> String {
        match self {
            JobKind::Import { root, .. } => format!("导入 {root}"),
            JobKind::Sync {
                mod_id: Some(m), ..
            } => format!("维护检查 mod #{m}"),
            JobKind::Sync { .. } => "维护检查（全部）".into(),
            JobKind::Pretranslate { mod_id } => format!("TM 预翻译 mod #{mod_id}"),
            JobKind::Translate { mod_id, .. } => format!("机翻 mod #{mod_id}"),
            JobKind::Export { mod_id, .. } => format!("导出 mod #{mod_id}"),
            JobKind::PlaySync { game, .. } => format!("更新个人汉化包（{game}）"),
            JobKind::PlayRemove { game, .. } => format!("卸载个人汉化包（{game}）"),
            JobKind::TmRebuild => "重建 TM".into(),
            JobKind::SetWorking {
                mod_id,
                path: Some(_),
                ..
            } => format!("设置工作副本 mod #{mod_id}"),
            JobKind::SetWorking { mod_id, .. } => format!("取消工作副本 mod #{mod_id}"),
            JobKind::Deliver { mod_id, .. } => format!("导出给作者 mod #{mod_id}"),
            JobKind::Vanilla { game, .. } => format!("导入本体官译（{game}）"),
            JobKind::TermExtract { mod_id, .. } => format!("提取候选术语 mod #{mod_id}"),
            JobKind::ParatranzExport { mod_id, .. } => format!("导出到 ParaTranz mod #{mod_id}"),
            JobKind::AiAudit { mod_id, .. } => format!("AI 批量巡检 mod #{mod_id}"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    Queued,
    Running,
    Done,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize)]
pub struct JobProgress {
    pub done: usize,
    pub total: usize,
    pub detail: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct Job {
    pub id: u64,
    pub label: String,
    pub kind: JobKind,
    pub state: JobState,
    /// 结果摘要（多行文本）或错误信息。
    pub summary: String,
    /// 运行中任务的实时进度（完成后清空）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub progress: Option<JobProgress>,
    pub created_at: i64,
    pub finished_at: Option<i64>,
    /// 定时任务发起的为 true。
    pub scheduled: bool,
}

/// 任务表保留上限。只淘汰已结束的任务：排队 / 运行中的任务被淘汰会静默丢失
/// （工作线程按 id 查不到就跳过，界面也再看不到），所以活跃任务不受上限约束，
/// 表可以暂时超过上限，等它们结束后再收敛。
const MAX_JOBS: usize = 200;

/// 任务表：最近 200 条已结束任务 + 全部活跃任务，新的在后。
#[derive(Default)]
pub struct Jobs {
    next: u64,
    list: VecDeque<Job>,
}

impl Jobs {
    fn push(&mut self, kind: JobKind, scheduled: bool) -> Job {
        self.next += 1;
        let job = Job {
            id: self.next,
            label: kind.label(),
            kind,
            state: JobState::Queued,
            summary: String::new(),
            progress: None,
            created_at: now(),
            finished_at: None,
            scheduled,
        };
        self.list.push_back(job.clone());
        self.trim();
        job
    }

    /// 超过上限时从最旧的已结束任务开始淘汰；全是活跃任务时不淘汰任何一条。
    fn trim(&mut self) {
        while self.list.len() > MAX_JOBS {
            let Some(pos) = self.list.iter().position(|j| {
                matches!(
                    j.state,
                    JobState::Done | JobState::Failed | JobState::Cancelled
                )
            }) else {
                break;
            };
            self.list.remove(pos);
        }
    }

    fn set(&mut self, id: u64, state: JobState, summary: Option<String>) -> Option<Job> {
        let j = self.list.iter_mut().find(|j| j.id == id)?;
        j.state = state;
        if let Some(s) = summary {
            j.summary = s;
        }
        let terminal = matches!(
            state,
            JobState::Done | JobState::Failed | JobState::Cancelled
        );
        if terminal {
            j.progress = None;
            j.finished_at = Some(now());
        }
        let out = j.clone();
        if terminal {
            // 活跃任务积压超过上限时，结束一条收敛一条，不必等下一次提交。
            self.trim();
        }
        Some(out)
    }

    fn set_progress(&mut self, id: u64, done: usize, total: usize, detail: String) -> Option<Job> {
        let j = self.list.iter_mut().find(|j| j.id == id)?;
        if j.state != JobState::Running {
            return None;
        }
        j.progress = Some(JobProgress {
            done,
            total,
            detail,
        });
        Some(j.clone())
    }

    pub fn all(&self) -> Vec<Job> {
        self.list.iter().cloned().collect()
    }

    pub fn get(&self, id: u64) -> Option<Job> {
        self.list.iter().find(|j| j.id == id).cloned()
    }

    /// 同类任务已在排队或运行中（定时任务用来避免堆积）。
    pub fn pending_same(&self, kind: &JobKind) -> bool {
        self.list.iter().any(|j| {
            matches!(j.state, JobState::Queued | JobState::Running)
                && std::mem::discriminant(&j.kind) == std::mem::discriminant(kind)
        })
    }

    pub fn has_active(&self) -> bool {
        self.list
            .iter()
            .any(|j| matches!(j.state, JobState::Queued | JobState::Running))
    }
}

/// 推给界面的事件（SSE 的 data）。
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Notice {
    Job {
        job: Job,
    },
    /// 数据变了（任务完成或人工编辑后），界面按需刷新。
    Changed {
        mod_id: Option<i64>,
    },
}

type ActiveCancel = Arc<Mutex<Option<(u64, Arc<AtomicBool>)>>>;

pub struct Runner {
    pub jobs: Arc<Mutex<Jobs>>,
    tx: std::sync::mpsc::Sender<u64>,
    pub events: broadcast::Sender<String>,
    active_cancel: ActiveCancel,
}

pub struct Paths {
    pub db: PathBuf,
    pub engines: PathBuf,
    pub backups: PathBuf,
    /// 运行时读取个人模式的排除列表。
    pub settings: PathBuf,
}

fn emit(events: &broadcast::Sender<String>, n: &Notice) {
    if let Ok(s) = serde_json::to_string(n) {
        let _ = events.send(s);
    }
}

impl Runner {
    pub fn start(paths: Paths, reg: Arc<Registry>, events: broadcast::Sender<String>) -> Runner {
        let jobs = Arc::new(Mutex::new(Jobs::default()));
        let active_cancel: ActiveCancel = Arc::new(Mutex::new(None));
        let (tx, rx) = std::sync::mpsc::channel::<u64>();
        let worker_jobs = jobs.clone();
        let worker_events = events.clone();
        let worker_cancel = active_cancel.clone();
        std::thread::Builder::new()
            .name("unilang-jobs".into())
            .spawn(move || {
                let mut store = match Store::open(&paths.db) {
                    Ok(s) => Some(s),
                    Err(e) => {
                        eprintln!("任务线程打开数据库失败：{e}");
                        None
                    }
                };
                while let Ok(id) = rx.recv() {
                    // 先登记取消标志、再发布 Running：反过来中间有个窗口，
                    // cancel() 看到 Running 却找不到标志，取消会被静默丢掉。
                    let cancel_flag = Arc::new(AtomicBool::new(false));
                    *worker_cancel.lock().expect("取消锁") =
                        Some((id, cancel_flag.clone()));
                    let kind = {
                        let mut j = worker_jobs.lock().expect("任务表锁");
                        if j.get(id).is_none_or(|x| x.state == JobState::Cancelled) {
                            None
                        } else {
                            j.set(id, JobState::Running, None).map(|job| {
                                emit(&worker_events, &Notice::Job { job: job.clone() });
                                job.kind
                            })
                        }
                    };
                    let Some(kind) = kind else {
                        let mut active = worker_cancel.lock().expect("取消锁");
                        if active.as_ref().is_some_and(|(a, _)| *a == id) {
                            *active = None;
                        }
                        continue;
                    };
                    let prog_jobs = worker_jobs.clone();
                    let prog_events = worker_events.clone();
                    let on_progress = unilang_ops::translate::ProgressHook(Arc::new(
                        move |done: usize, total: usize, detail: String| {
                            if let Some(job) = prog_jobs
                                .lock()
                                .expect("任务表锁")
                                .set_progress(id, done, total, detail)
                            {
                                emit(&prog_events, &Notice::Job { job });
                            }
                        },
                    ));
                    let res = match store.as_mut() {
                        Some(s) => run(s, &reg, &paths, &kind, &cancel_flag, &on_progress),
                        None => Err(anyhow::anyhow!("数据库不可用")),
                    };
                    {
                        let mut active = worker_cancel.lock().expect("取消锁");
                        if active.as_ref().is_some_and(|(a, _)| *a == id) {
                            *active = None;
                        }
                    }
                    let was_cancelled = cancel_flag.load(Ordering::Relaxed);
                    let (state, summary, mod_id) = match res {
                        Ok((s, m)) if was_cancelled => (JobState::Cancelled, s, m),
                        Ok((s, m)) => (JobState::Done, s, m),
                        Err(e) => {
                            let msg = format!("{e:#}");
                            crate::diag::log_warn(&format!("后台任务 #{id} 失败：{msg}"));
                            (JobState::Failed, msg, None)
                        }
                    };
                    let job = worker_jobs
                        .lock()
                        .expect("任务表锁")
                        .set(id, state, Some(summary));
                    if let Some(job) = job {
                        emit(&worker_events, &Notice::Job { job });
                    }
                    emit(&worker_events, &Notice::Changed { mod_id });
                }
            })
            .expect("启动任务线程");
        Runner {
            jobs,
            tx,
            events,
            active_cancel,
        }
    }

    /// 取消排队中或正在运行的任务（运行中任务会在当前批次落库后安全停跑）。
    pub fn cancel(&self, id: u64) -> Option<Job> {
        // 状态判定与状态变更在同一把任务表锁内完成：先读状态再改，
        // 工作线程可能在中间把 Queued 推成 Running，取消就会写错对象。
        // 锁序固定为任务表 → 取消标志；工作线程登记 / 清除标志时不持有任务表锁。
        let job = {
            let mut j = self.jobs.lock().expect("任务表锁");
            match j.get(id)?.state {
                JobState::Queued => {
                    j.set(id, JobState::Cancelled, Some("已在排队时取消".into()))?
                }
                JobState::Running => {
                    // 工作线程先登记标志再发布 Running，所以这里必然找得到；
                    // 找不到说明任务刚结束、标志已被清除，按已结束处理。
                    let active = self.active_cancel.lock().expect("取消锁");
                    let (_, flag) = active.as_ref().filter(|(a, _)| *a == id)?;
                    flag.store(true, Ordering::Relaxed);
                    drop(active);
                    j.set(
                        id,
                        JobState::Running,
                        Some("正在安全停止（当前批次完成后退出）…".into()),
                    )?
                }
                JobState::Done | JobState::Failed | JobState::Cancelled => return None,
            }
        };
        emit(&self.events, &Notice::Job { job: job.clone() });
        Some(job)
    }

    pub fn submit(&self, kind: JobKind, scheduled: bool) -> Job {
        let job = self.jobs.lock().expect("任务表锁").push(kind, scheduled);
        emit(&self.events, &Notice::Job { job: job.clone() });
        let _ = self.tx.send(job.id);
        job
    }

    pub fn notify_changed(&self, mod_id: Option<i64>) {
        emit(&self.events, &Notice::Changed { mod_id });
    }
}

fn lines(v: Vec<String>) -> String {
    v.join("\n")
}

fn engines_for(
    paths: &Paths,
    pick: &unilang_ops::env::Pick,
    required: bool,
) -> Result<(
    Vec<unilang_ops::translate::MtEngine>,
    Vec<unilang_ops::translate::LlmEngine>,
    Vec<String>,
)> {
    if !paths.engines.exists() {
        if required {
            anyhow::bail!("还没有引擎配置：先运行 `unilang engine init` 并启用引擎");
        }
        return Ok((Vec::new(), Vec::new(), Vec::new()));
    }
    let cfg = unilang_ops::env::load_engines(&paths.engines)?;
    let r = unilang_ops::env::select_engines(&cfg, pick)?;
    if required && r.0.is_empty() && r.1.is_empty() {
        anyhow::bail!("没有可用的引擎：检查密钥和启用状态");
    }
    Ok(r)
}

fn translate_lines(r: &unilang_ops::translate::Report) -> Vec<String> {
    let mut extras = Vec::new();
    if r.glossary_filled > 0 {
        extras.push(format!("术语直填 {}", r.glossary_filled));
    }
    if r.tm_filled > 0 {
        extras.push(format!("记忆复用 {}", r.tm_filled));
    }
    let prefix = if extras.is_empty() {
        String::new()
    } else {
        format!("{}，", extras.join("，"))
    };
    let mut out = vec![format!(
        "待翻译 {} 条：{prefix}机翻写入 {}，大模型写入 {}，有疑问 {}，缓存命中 {}",
        r.considered, r.mt_filled, r.llm_filled, r.doubtful, r.cache_hits
    )];
    out.extend(r.sent.iter().map(|(e, n)| format!("{e} 发送 {n} 字符")));
    if r.prompt_tokens > 0 || r.completion_tokens > 0 {
        out.push(format!(
            "大模型消耗 {} tokens（输入 {} / 输出 {}）",
            r.prompt_tokens + r.completion_tokens,
            r.prompt_tokens,
            r.completion_tokens
        ));
    }
    if r.refused > 0 {
        out.push(format!(
            "模型安全拒答隔离 {} 条（已记入未完成，其余条目不受影响）",
            r.refused
        ));
    }
    if r.cancelled {
        out.push("任务已手动取消（已完成批次已保存到数据库，下次可继续断点续翻）".into());
    }
    out.extend(r.skipped.iter().map(|(e, w)| format!("跳过 {e}：{w}")));
    if !r.failed.is_empty() {
        out.push(format!("未完成 {} 条", r.failed.len()));
    }
    out
}

/// 执行一个任务，返回（摘要，受影响的 mod）。
fn run(
    store: &mut Store,
    reg: &Registry,
    paths: &Paths,
    kind: &JobKind,
    cancel: &Arc<AtomicBool>,
    on_progress: &unilang_ops::translate::ProgressHook,
) -> Result<(String, Option<i64>)> {
    use unilang_ops as ops;
    Ok(match kind {
        JobKind::Import { game, root, name } => {
            let r = ops::import(
                store,
                reg.get(game)?,
                std::path::Path::new(root),
                name.as_deref(),
            )?;
            (
                format!(
                    "mod #{}：{} 个文件；新增 {}，修改 {}，删除 {}；导入现成译文 {}；TM 新增 {}",
                    r.mod_id, r.resources, r.added, r.changed, r.removed, r.imported, r.tm_added
                ),
                Some(r.mod_id),
            )
        }
        JobKind::Sync { mod_id, offline } => {
            let opts = ops::maintain::Options {
                remote: !offline,
                pretranslate: true,
                ..Default::default()
            };
            let r = ops::maintain::check(store, reg, *mod_id, &opts)?;
            let mut out = Vec::new();
            if let Some(e) = &r.remote_error {
                out.push(format!("创意工坊查询失败（本地检查照常完成）：{e}"));
            }
            for m in &r.mods {
                for c in &m.changes {
                    out.push(format!("#{} {}：{}", m.mod_id, m.name, change_text(c)));
                }
                if m.filled_from_tm > 0 {
                    out.push(format!(
                        "#{} {}：TM 预翻译 {} 条",
                        m.mod_id, m.name, m.filled_from_tm
                    ));
                }
            }
            if out.is_empty() {
                out.push(format!("检查了 {} 个 mod，没有变化", r.checked));
            }
            (lines(out), *mod_id)
        }
        JobKind::Pretranslate { mod_id } => {
            let r = ops::tm::pretranslate(store, *mod_id)?;
            (
                format!(
                    "检查 {} 条；TM 填充 {}；人工锁定未覆盖 {}",
                    r.considered, r.filled, r.locked
                ),
                Some(*mod_id),
            )
        }
        JobKind::Translate {
            mod_id,
            limit,
            mt,
            llm,
            no_llm,
            no_mt,
            only,
            no_terms,
            no_examples,
            no_neighbors,
            no_dedup,
            with_related,
            only_doubt,
        } => {
            let m = store
                .get_mod(*mod_id)?
                .with_context(|| format!("没有 mod #{mod_id}"))?;
            let pick = ops::env::Pick {
                mt: mt.clone(),
                llm: llm.clone(),
                no_llm: *no_llm,
                no_mt: *no_mt,
            };
            let (mt, llm, mut notes) = engines_for(paths, &pick, true)?;
            let settings = crate::Settings::load(&paths.settings).unwrap_or_default();
            let extra_protect = ops::translate::compile_protect(&settings.protect_patterns)?;
            let to_rules = |v: &[crate::TextRule]| -> Vec<ops::translate::ReplaceRule> {
                v.iter()
                    .filter(|r| r.enabled && !r.pattern.is_empty())
                    .map(|r| ops::translate::ReplaceRule {
                        pattern: r.pattern.clone(),
                        replace: r.replace.clone(),
                        regex: r.regex,
                    })
                    .collect()
            };
            let opts = ops::translate::Options {
                limit: *limit,
                only: only.as_ref().map(|v| v.iter().copied().collect()),
                context: ops::translate::ContextOpts {
                    terms: !*no_terms,
                    examples: !*no_examples,
                    neighbors: !*no_neighbors,
                    related: *with_related,
                },
                dedup_source: !*no_dedup,
                only_doubt: *only_doubt,
                cancel: Some(cancel.clone()),
                on_progress: Some(on_progress.clone()),
                extra_protect,
                pre_replace: to_rules(&settings.pre_replace),
                post_replace: to_rules(&settings.post_replace),
                ..Default::default()
            };
            let r =
                ops::translate::translate(store, reg.get(&m.game_id)?, *mod_id, &mt, &llm, &opts)?;
            notes.extend(translate_lines(&r));
            (lines(notes), Some(*mod_id))
        }
        JobKind::Export { mod_id, out } => {
            let m = store
                .get_mod(*mod_id)?
                .with_context(|| format!("没有 mod #{mod_id}"))?;
            let files = ops::export(
                store,
                reg.get(&m.game_id)?,
                *mod_id,
                out.as_deref().map(std::path::Path::new),
            )?;
            let v = files
                .iter()
                .map(|f| {
                    let act = if !f.written {
                        "未改动"
                    } else if f.created {
                        "新建"
                    } else {
                        "已写入"
                    };
                    let note = f
                        .note
                        .as_ref()
                        .map(|n| format!("（{n}）"))
                        .unwrap_or_default();
                    format!(
                        "{act} {}（改 {}，增 {}）{note}",
                        f.path.display(),
                        f.updated,
                        f.inserted
                    )
                })
                .collect();
            (lines(v), Some(*mod_id))
        }
        JobKind::PlaySync {
            game,
            game_dir,
            no_engines,
            limit,
        } => {
            let dir = match game_dir {
                Some(d) => PathBuf::from(d),
                None => ops::personal::locate_game(game, None)?,
            };
            let g = unilang_games::open(game, dir)?;
            let (mt, llm, mut notes) = if *no_engines {
                (Vec::new(), Vec::new(), Vec::new())
            } else {
                engines_for(paths, &ops::env::Pick::default(), false)?
            };
            let opts = ops::personal::Options {
                dry_run: false,
                backup_dir: paths.backups.join(game),
                translate: ops::translate::Options {
                    limit: *limit,
                    ..Default::default()
                },
                exclude: crate::Settings::load(&paths.settings)?
                    .play_exclude
                    .remove(game)
                    .unwrap_or_default(),
            };
            let r = ops::personal::sync(store, reg.get(game)?, g.as_ref(), &mt, &llm, &opts)?;
            for m in &r.mods {
                notes.push(format!(
                    "{}：{} 条，已有中文 {}，汉化包 {}，仍缺 {}",
                    m.name, m.source_keys, m.covered, m.packed, m.missing
                ));
            }
            if r.tm_filled > 0 {
                notes.push(format!("TM 预翻译 {} 条", r.tm_filled));
            }
            if let Some(t) = &r.translate {
                notes.extend(translate_lines(t));
            }
            notes.push(match &r.install {
                Some(i) if i.enabled_now => {
                    format!("汉化包已安装并加入加载列表：{}", i.pack_dir.display())
                }
                Some(i) => format!("汉化包已更新：{}", i.pack_dir.display()),
                None if r.removed_pack => "没有可写的译文，已移除旧汉化包".into(),
                None => "没有可写的译文".into(),
            });
            (lines(notes), None)
        }
        JobKind::PlayRemove { game, game_dir } => {
            let dir = match game_dir {
                Some(d) => PathBuf::from(d),
                None => ops::personal::locate_game(game, None)?,
            };
            let g = unilang_games::open(game, dir)?;
            let changed = ops::personal::remove(g.as_ref(), &paths.backups.join(game))?;
            (
                (if changed {
                    "已卸载汉化包"
                } else {
                    "没有安装过汉化包"
                })
                .into(),
                None,
            )
        }
        JobKind::TmRebuild => {
            let r = ops::tm::harvest(store, None)?;
            (
                format!(
                    "扫描 {} 条；新增 {}，合并 {}；TM 共 {} 条",
                    r.scanned,
                    r.inserted,
                    r.merged,
                    store.tm_count()?
                ),
                None,
            )
        }
        JobKind::SetWorking {
            mod_id,
            resource_id,
            path,
        } => {
            let w = ops::layers::set_working(
                store,
                reg,
                *mod_id,
                *resource_id,
                // Windows「复制为路径」会带双引号：去掉。
                path.as_deref()
                    .map(|p| std::path::Path::new(p.trim().trim_matches('"'))),
            )?;
            let head = match &w.path {
                Some(p) => format!(
                    "{} 的工作副本：{}{}",
                    w.resource,
                    p.display(),
                    if w.copied_from_baseline {
                        "（从自带译文复制）"
                    } else {
                        ""
                    }
                ),
                None => format!("{} 已取消工作副本", w.resource),
            };
            (
                format!(
                    "{head}\n重新导入：译文 {} 条，基线 {} 条，冲突 {} 条",
                    w.import.imported,
                    w.import.baseline,
                    w.import.conflicts.len()
                ),
                Some(*mod_id),
            )
        }
        JobKind::Deliver {
            mod_id,
            out,
            in_place,
            keep_newlines,
            record,
            note,
        } => {
            let m = store
                .get_mod(*mod_id)?
                .with_context(|| format!("没有 mod #{mod_id}"))?;
            ops::deliver::ensure_has_text(store, *mod_id)?;
            let dest = if *in_place {
                ops::deliver::MirrorOut::InPlace {
                    backup_dir: paths.backups.join("working"),
                }
            } else {
                let dir = match out {
                    Some(o) => PathBuf::from(o),
                    None => exports_dir(paths).join(safe_name(&m.name)),
                };
                ops::deliver::MirrorOut::Dir(dir)
            };
            let opts = ops::deliver::MirrorOptions {
                out: dest,
                escape_newlines: !keep_newlines,
                deliver: *record,
                note: note.clone(),
            };
            let files = ops::deliver::export_mirror(store, reg.get(&m.game_id)?, *mod_id, &opts)?;
            let mut v: Vec<String> = files
                .iter()
                .map(|f| format!("已写入 {}（译文 {} 条）", f.path.display(), f.updated))
                .collect();
            if *record {
                v.push("已记一次交稿".into());
            }
            (lines(v), Some(*mod_id))
        }
        JobKind::Vanilla { game, game_dir } => {
            let dir = match game_dir {
                Some(d) => PathBuf::from(d),
                None => ops::personal::locate_game(game, None)?,
            };
            let g = unilang_games::open(game, dir)?;
            let r = ops::reference::import_vanilla(store, g.as_ref(), "en", "zh-Hans")?;
            (
                format!(
                    "本体中英对照 {} 条；翻译记忆新增 {}；术语新增 {}",
                    r.pairs, r.tm_added, r.terms_added
                ),
                None,
            )
        }
        JobKind::ParatranzExport { mod_id, out } => {
            let m = store
                .get_mod(*mod_id)?
                .with_context(|| format!("没有 mod #{mod_id}"))?;
            let dir = match out {
                Some(o) => PathBuf::from(o),
                None => exports_dir(paths)
                    .join("paratranz")
                    .join(safe_name(&m.name)),
            };
            let r = ops::paratranz::export(store, *mod_id, &dir)?;
            let mut v: Vec<String> = r
                .files
                .iter()
                .map(|(p, n)| format!("已写入 {}（{n} 条）", p.display()))
                .collect();
            v.push(format!(
                "把 {} 里的文件上传到 ParaTranz 项目即可",
                dir.display()
            ));
            (lines(v), None)
        }
        JobKind::TermExtract { mod_id, min } => {
            (on_progress.0)(0, 0, "正在扫描词频并提取候选术语…".into());
            let r = ops::terms::extract(store, *mod_id, min.unwrap_or(3))?;
            (
                format!("候选 {} 个，新增 {}（未确认）", r.candidates, r.inserted),
                Some(*mod_id),
            )
        }
        JobKind::AiAudit {
            mod_id,
            llm,
            limit,
            only,
        } => {
            let m = store
                .get_mod(*mod_id)?
                .with_context(|| format!("没有 mod #{mod_id}"))?;
            let cfg = ops::env::load_engines_or_empty(&paths.engines)?;
            let picked = llm
                .as_deref()
                .and_then(|eid| cfg.get(eid))
                .filter(|e| e.kind == unilang_mt::config::Kind::Openai)
                .or_else(|| {
                    cfg.engines
                        .iter()
                        .find(|e| e.enabled && e.kind == unilang_mt::config::Kind::Openai)
                })
                .cloned()
                .context("没有可用的大模型引擎，请先在「引擎」页配置并启用一个 OpenAI 兼容模型")?;
            let client = picked.build_llm()?;
            let res = store.resources(*mod_id)?;
            let (src_lang, tgt_lang) = res
                .first()
                .map(|r| (r.source_lang.clone(), r.target_lang.clone()))
                .unwrap_or_else(|| ("en".into(), "zh-Hans".into()));
            let game_brief = store
                .game_brief(&m.game_id)
                .ok()
                .flatten()
                .or_else(|| reg.get(&m.game_id).ok().and_then(|p| p.llm_brief.clone()));
            let mod_brief = store.mod_brief(*mod_id).ok().flatten();
            let langs = ops::terms::Langs::new(&src_lang, &tgt_lang);
            let matcher = ops::terms::matcher(store, &m.game_id, Some(*mod_id), &langs)?;
            let only_set: Option<std::collections::HashSet<i64>> =
                only.as_ref().map(|v| v.iter().copied().collect());
            let page = store.browse_units(
                *mod_id,
                &unilang_store::UnitFilter {
                    states: vec![
                        unilang_core::State::Draft,
                        unilang_core::State::Translated,
                        unilang_core::State::Reviewed,
                        unilang_core::State::NeedsReview,
                    ],
                    limit: 0,
                    ..Default::default()
                },
            )?;
            let max_units = limit.unwrap_or(200).clamp(1, 2000);
            let candidates: Vec<unilang_mt::llm::AuditItem> = page
                .items
                .into_iter()
                .filter(|u| only_set.as_ref().is_none_or(|s| s.contains(&u.unit_id)))
                .filter_map(|u| {
                    let t = u.text.filter(|s| !s.trim().is_empty())?;
                    Some(unilang_mt::llm::AuditItem {
                        id: u.unit_id,
                        key: ops::translate::sanitize_key_for_llm(&m.game_id, &u.key),
                        source: u.source,
                        text: t,
                    })
                })
                .take(max_units)
                .collect();
            if candidates.is_empty() {
                return Ok(("没有可巡检的已译条目".into(), None));
            }
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            let total = candidates.len();
            let mut audited = 0usize;
            let mut flagged = 0usize;
            let mut total_prompt = 0u64;
            let mut total_comp = 0u64;
            let month = unilang_mt::engines::utc_month_now();
            (on_progress.0)(
                0,
                total,
                format!("准备巡检 {total} 条（模型：{}）…", picked.id),
            );
            for chunk in candidates.chunks(20) {
                if cancel.load(Ordering::Relaxed) {
                    break;
                }
                let mut seen_terms = std::collections::HashSet::new();
                let mut batch_terms: Vec<(String, String)> = Vec::new();
                for item in chunk {
                    for t in matcher.relevant(&item.source) {
                        if seen_terms.insert(t.source.clone()) {
                            batch_terms.push((t.source.clone(), t.target.clone()));
                        }
                    }
                }
                let ctx = unilang_mt::llm::Context {
                    game: Some(m.game_id.clone()),
                    game_brief: game_brief.clone(),
                    mod_name: Some(m.name.clone()),
                    mod_brief: mod_brief.clone(),
                    terms: batch_terms,
                    examples: Vec::new(),
                    ..Default::default()
                };
                let (flags, usage) =
                    rt.block_on(client.audit_batch(chunk, &src_lang, &tgt_lang, &ctx))?;
                total_prompt += usage.prompt;
                total_comp += usage.completion;
                for f in flags {
                    let _ = ops::edit::set_doubt(store, f.id, true, "ai-audit");
                    let existing = store.unit_note(f.id).ok().flatten().unwrap_or_default();
                    let line = if f.suggestion.trim().is_empty() {
                        format!("[AI巡检] {}", f.reason.trim())
                    } else {
                        format!(
                            "[AI巡检] {} → 建议：{}",
                            f.reason.trim(),
                            f.suggestion.trim()
                        )
                    };
                    let next_note = if existing.trim().is_empty() {
                        line
                    } else if existing.contains(&line) {
                        existing
                    } else {
                        format!("{existing}\n{line}")
                    };
                    let _ = store.set_unit_note(f.id, &next_note);
                    flagged += 1;
                }
                audited += chunk.len();
                (on_progress.0)(
                    audited,
                    total,
                    format!("已巡检 {audited}/{total} 条，已标出 {flagged} 条疑点"),
                );
            }
            if total_prompt > 0 || total_comp > 0 {
                let _ = store.add_tokens(&picked.id, &month, total_prompt, total_comp);
            }
            let cancelled = cancel.load(Ordering::Relaxed);
            (
                format!(
                    "{}巡检 {audited}/{total} 条，标出 {flagged} 条疑点（已标「有疑问」并写入校对备注）",
                    if cancelled { "已取消：" } else { "" }
                ),
                Some(*mod_id),
            )
        }
    })
}

pub fn change_text(c: &unilang_ops::maintain::Change) -> String {
    use unilang_ops::maintain::Change;
    match c {
        Change::Tracked => "开始跟踪".into(),
        Change::Reimported(r) => format!(
            "原文更新：新增 {}，修改 {}，删除 {}",
            r.added, r.changed, r.removed
        ),
        Change::RemoteNewer { remote, .. } => {
            format!(
                "创意工坊有新版本（{}），等 Steam 下载后自动处理",
                unilang_mt::engines::utc_date(*remote)
            )
        }
        Change::RemoteMissing => "创意工坊上已找不到".into(),
        Change::LocalMissing => "本地目录不见了".into(),
        Change::Failed(e) => format!("检查失败，下次同步重试：{e}"),
    }
}

fn yes() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn push_n(jobs: &mut Jobs, n: usize) -> Vec<u64> {
        (0..n)
            .map(|_| jobs.push(JobKind::TmRebuild, false).id)
            .collect()
    }

    #[test]
    fn trim_never_evicts_queued_or_running_jobs() {
        let mut jobs = Jobs::default();
        let ids = push_n(&mut jobs, MAX_JOBS + 5);
        // 全部排队时一条都不能丢：丢了工作线程按 id 查不到、静默跳过。
        assert_eq!(jobs.list.len(), MAX_JOBS + 5);
        assert!(ids.iter().all(|id| jobs.get(*id).is_some()));

        jobs.set(ids[0], JobState::Running, None).unwrap();
        let more = push_n(&mut jobs, 5);
        assert_eq!(jobs.get(ids[0]).unwrap().state, JobState::Running);
        assert!(more.iter().all(|id| jobs.get(*id).is_some()));
        assert!(jobs.pending_same(&JobKind::TmRebuild));
    }

    #[test]
    fn trim_evicts_oldest_finished_first_and_converges_on_finish() {
        let mut jobs = Jobs::default();
        let ids = push_n(&mut jobs, MAX_JOBS + 3);
        // 结束最旧的三条后表收敛回上限，活跃的一条不少。
        for id in &ids[..3] {
            jobs.set(*id, JobState::Done, None).unwrap();
        }
        assert_eq!(jobs.list.len(), MAX_JOBS);
        assert!(ids[3..].iter().all(|id| jobs.get(*id).is_some()));

        // 健康路径：已结束任务照常被新任务挤出，只保留最近 MAX_JOBS 条。
        let mut jobs = Jobs::default();
        let ids = push_n(&mut jobs, MAX_JOBS);
        for id in &ids {
            jobs.set(*id, JobState::Done, None).unwrap();
        }
        let extra = jobs.push(JobKind::TmRebuild, false).id;
        assert_eq!(jobs.list.len(), MAX_JOBS);
        assert!(jobs.get(ids[0]).is_none());
        assert!(jobs.get(ids[1]).is_some());
        assert!(jobs.get(extra).is_some());
    }

    #[test]
    fn cancelled_queued_job_counts_as_finished_for_trim() {
        let mut jobs = Jobs::default();
        let ids = push_n(&mut jobs, MAX_JOBS + 1);
        jobs.set(ids[0], JobState::Cancelled, None).unwrap();
        assert_eq!(jobs.list.len(), MAX_JOBS);
        assert!(ids[1..].iter().all(|id| jobs.get(*id).is_some()));
    }
}
