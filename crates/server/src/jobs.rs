//! 后台任务：一条工作线程串行执行，独占一个数据库连接（单写者）。
//!
//! 翻译引擎用的是 `Rc`（非 `Send`），只在工作线程里构建和使用。

use std::collections::VecDeque;
use std::path::PathBuf;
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
}

#[derive(Debug, Clone, Serialize)]
pub struct Job {
    pub id: u64,
    pub label: String,
    pub kind: JobKind,
    pub state: JobState,
    /// 结果摘要（多行文本）或错误信息。
    pub summary: String,
    pub created_at: i64,
    pub finished_at: Option<i64>,
    /// 定时任务发起的为 true。
    pub scheduled: bool,
}

/// 任务表：最近 200 条，新的在后。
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
            created_at: now(),
            finished_at: None,
            scheduled,
        };
        self.list.push_back(job.clone());
        while self.list.len() > 200 {
            self.list.pop_front();
        }
        job
    }

    fn set(&mut self, id: u64, state: JobState, summary: Option<String>) -> Option<Job> {
        let j = self.list.iter_mut().find(|j| j.id == id)?;
        j.state = state;
        if let Some(s) = summary {
            j.summary = s;
        }
        if matches!(state, JobState::Done | JobState::Failed) {
            j.finished_at = Some(now());
        }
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
}

/// 推给界面的事件（SSE 的 data）。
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

pub struct Runner {
    pub jobs: Arc<Mutex<Jobs>>,
    tx: std::sync::mpsc::Sender<u64>,
    pub events: broadcast::Sender<String>,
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
        let (tx, rx) = std::sync::mpsc::channel::<u64>();
        let worker_jobs = jobs.clone();
        let worker_events = events.clone();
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
                    let kind = {
                        let mut j = worker_jobs.lock().expect("任务表锁");
                        let Some(job) = j.set(id, JobState::Running, None) else {
                            continue;
                        };
                        emit(&worker_events, &Notice::Job { job: job.clone() });
                        job.kind
                    };
                    let res = match store.as_mut() {
                        Some(s) => run(s, &reg, &paths, &kind),
                        None => Err(anyhow::anyhow!("数据库不可用")),
                    };
                    let (state, summary, mod_id) = match res {
                        Ok((s, m)) => (JobState::Done, s, m),
                        Err(e) => (JobState::Failed, format!("{e:#}"), None),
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
        Runner { jobs, tx, events }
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
    Option<unilang_ops::translate::LlmEngine>,
    Vec<String>,
)> {
    if !paths.engines.exists() {
        if required {
            anyhow::bail!("还没有引擎配置：先运行 `unilang engine init` 并启用引擎");
        }
        return Ok((Vec::new(), None, Vec::new()));
    }
    let cfg = unilang_ops::env::load_engines(&paths.engines)?;
    let r = unilang_ops::env::select_engines(&cfg, pick)?;
    if required && r.0.is_empty() && r.1.is_none() {
        anyhow::bail!("没有可用的引擎：检查密钥和启用状态");
    }
    Ok(r)
}

fn translate_lines(r: &unilang_ops::translate::Report) -> Vec<String> {
    let mut out = vec![format!(
        "待翻译 {} 条：机翻写入 {}，大模型写入 {}，有疑问 {}，缓存命中 {}",
        r.considered, r.mt_filled, r.llm_filled, r.doubtful, r.cache_hits
    )];
    out.extend(r.sent.iter().map(|(e, n)| format!("{e} 发送 {n} 字符")));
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
            let opts = ops::translate::Options {
                limit: *limit,
                only: only.as_ref().map(|v| v.iter().copied().collect()),
                context: ops::translate::ContextOpts {
                    terms: !*no_terms,
                    examples: !*no_examples,
                    neighbors: !*no_neighbors,
                },
                ..Default::default()
            };
            let r = ops::translate::translate(
                store,
                reg.get(&m.game_id)?,
                *mod_id,
                &mt,
                llm.as_ref(),
                &opts,
            )?;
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
                (Vec::new(), None, Vec::new())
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
            let r =
                ops::personal::sync(store, reg.get(game)?, g.as_ref(), &mt, llm.as_ref(), &opts)?;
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
            v.push(format!("把 {} 里的文件上传到 ParaTranz 项目即可", dir.display()));
            (lines(v), None)
        }
        JobKind::TermExtract { mod_id, min } => {
            let r = ops::terms::extract(store, *mod_id, min.unwrap_or(3))?;
            (
                format!("候选 {} 个，新增 {}（未确认）", r.candidates, r.inserted),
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
    }
}

fn yes() -> bool {
    true
}
