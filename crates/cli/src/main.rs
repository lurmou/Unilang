use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use unilang_core::State;
use unilang_ops as ops;
use unilang_ops::{FileFindings, ScanItem};
use unilang_profiles::Registry;
use unilang_qa::{Options as QaOptions, Severity};
use unilang_store::Store;

#[derive(Parser)]
#[command(name = "unilang", version, about = "Unilang：多游戏 mod 汉化工具")]
struct Cli {
    /// 数据目录（存放 server.json / 默认 unilang.db / engines.toml，可用 UNILANG_DATA_DIR 覆盖）
    #[arg(long, global = true, env = "UNILANG_DATA_DIR")]
    data_dir: Option<PathBuf>,
    /// 数据库路径（默认：数据目录/unilang.db，可用 UNILANG_DB 覆盖）
    #[arg(long, global = true, env = "UNILANG_DB")]
    db: Option<PathBuf>,
    /// 额外的游戏配置目录（同 id 覆盖内置配置）
    #[arg(long, global = true, env = "UNILANG_PROFILES")]
    profiles: Option<PathBuf>,
    /// 引擎配置文件（默认：系统数据目录/Unilang/engines.toml，可用 UNILANG_ENGINES 覆盖）
    #[arg(long, global = true, env = "UNILANG_ENGINES")]
    engines: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Option<Cmd>,
}

#[derive(Subcommand)]
enum Cmd {
    /// 列出可用的游戏配置
    Profiles,
    /// 扫描 mod 目录，列出识别到的原文 / 译文文件（不写数据库）
    Scan {
        #[arg(long, short)]
        game: String,
        root: PathBuf,
    },
    /// 检查译文文件（key 对应、占位符、空译文等）；有错误时退出码为 1
    Check {
        #[arg(long, short)]
        game: String,
        root: PathBuf,
        /// 警告也算错误（例如要求中英 key 完全一致）
        #[arg(long)]
        strict: bool,
        /// 只显示每个文件前 N 条
        #[arg(long, default_value_t = 20)]
        limit: usize,
        /// 不使用库里的术语
        #[arg(long)]
        no_terms: bool,
    },
    /// 导入 mod 目录：原文进库，已有译文文件一并导入；可重复执行（增量）
    Import {
        #[arg(long, short)]
        game: String,
        root: PathBuf,
        #[arg(long)]
        name: Option<String>,
    },
    /// 各 mod 的翻译进度
    Status,
    /// 把库里的译文写回译文文件
    Export {
        mod_id: i64,
        /// 写到这个目录，而不是原地写回 mod 目录
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// 设置工作副本：译文从这里读写，mod 目录里自带的译文只作对照基线。不存在时从自带译文复制一份
    Working {
        mod_id: i64,
        /// 工作副本路径；不给则显示当前设置
        path: Option<PathBuf>,
        /// mod 有多个文本文件时指定资源 id
        #[arg(long)]
        resource: Option<i64>,
        /// 取消工作副本
        #[arg(long, conflicts_with = "path")]
        clear: bool,
    },
    /// 和 mod 自带译文对照：已修订、新增、缺失、告警的数量
    Compare {
        mod_id: i64,
        /// 标点和空白的差异也算修订
        #[arg(long)]
        strict: bool,
    },
    /// 交给原作者：按英文文件的结构导出译文，并记一次交稿
    Deliver {
        mod_id: i64,
        /// 输出目录（默认：数据目录/exports/<mod 名>）
        #[arg(long)]
        out: Option<PathBuf>,
        /// 直接覆盖工作副本（先备份）
        #[arg(long, conflicts_with = "out")]
        in_place: bool,
        /// 保留译文里的真换行（默认写成 \n）
        #[arg(long)]
        keep_newlines: bool,
        /// 只导出，不记交稿
        #[arg(long)]
        no_record: bool,
        #[arg(long)]
        note: Option<String>,
    },
    /// 生成改动说明（Markdown），默认对照 mod 自带译文
    Changelog {
        mod_id: i64,
        /// 对照上一次交稿
        #[arg(long)]
        since_delivery: bool,
        #[arg(long)]
        strict: bool,
        /// 写到文件；不给则打印
        #[arg(long, short)]
        out: Option<PathBuf>,
    },
    /// 把游戏本体的官方中文收进翻译记忆，名称类收进术语库
    Vanilla {
        game: String,
        #[arg(long)]
        game_dir: Option<PathBuf>,
    },
    /// 翻译记忆：收录、查询、TMX 导入导出
    Tm {
        #[command(subcommand)]
        cmd: TmCmd,
    },
    /// Translation Hub：只读导出静态包
    Hub {
        #[command(subcommand)]
        cmd: HubCmd,
    },
    /// 用 TM 精确匹配填充未翻译 / 需复核的条目（结果为草稿）
    Pretranslate { mod_id: i64 },
    /// 用机翻引擎 + 大模型批量翻译未翻译 / 需复核的条目（结果为草稿）
    Translate {
        mod_id: i64,
        /// 机翻引擎，按顺序尝试（逗号分隔）；默认用配置里所有已启用的机翻引擎
        #[arg(long, value_delimiter = ',')]
        mt: Option<Vec<String>>,
        /// 精修用的大模型；默认用配置里第一个已启用的大模型
        #[arg(long)]
        llm: Option<String>,
        /// 不用大模型
        #[arg(long, conflicts_with = "llm")]
        no_llm: bool,
        /// 不用机翻，只用大模型直接翻译
        #[arg(long, conflicts_with = "mt")]
        no_mt: bool,
        #[arg(long, default_value_t = 20)]
        batch: usize,
        /// 最多处理多少条
        #[arg(long)]
        limit: Option<usize>,
        /// 只统计条数和字符数，不调用引擎
        #[arg(long)]
        dry_run: bool,
    },
    /// 翻译引擎配置、密钥与用量
    Engine {
        #[command(subcommand)]
        cmd: EngineCmd,
    },
    /// 维护：检查已收录 mod 的本地文件和创意工坊状态；原文变了就增量导入并用 TM 预翻译
    Sync {
        /// 只检查这个 mod
        mod_id: Option<i64>,
        /// 不查询 Steam Web API
        #[arg(long)]
        offline: bool,
        /// 原文变化后不自动用 TM 预翻译
        #[arg(long)]
        no_tm: bool,
    },
    /// 持续维护：每隔一段时间运行一次 sync（可同时维护个人汉化包）。在前台运行，Ctrl+C 结束
    Watch {
        /// 检查间隔（分钟）
        #[arg(long, default_value_t = 30)]
        every: u64,
        #[arg(long)]
        offline: bool,
        /// 每轮同时为这个游戏更新个人汉化包（例如 barotrauma）
        #[arg(long)]
        play: Option<String>,
        #[arg(long)]
        game_dir: Option<PathBuf>,
    },
    /// 个人模式：只汉化当前游戏启用的 mod，自动打成一个汉化包并加入加载列表
    Play {
        #[command(subcommand)]
        cmd: PlayCmd,
    },
    /// 术语库
    Term {
        /// 源语言
        #[arg(long, default_value = "en", global = true)]
        src: String,
        /// 目标语言
        #[arg(long, default_value = "zh-Hans", global = true)]
        tgt: String,
        #[command(subcommand)]
        cmd: TermCmd,
    },
    /// 自检：解析文件并原样写回，确认逐字节一致
    Roundtrip {
        #[arg(long, short, value_parser = ["xml-keyed", "json", "paradox-yaml", "ini"])]
        format: String,
        file: PathBuf,
    },
    /// 启动后台服务（网页界面 + 接口 + 定时维护）。Ctrl+C 结束
    Serve {
        /// 监听地址（本机用 127.0.0.1，Linux 自部署/Docker 用 0.0.0.0）
        #[arg(long, default_value = "127.0.0.1", env = "UNILANG_HOST")]
        host: String,
        #[arg(long, default_value_t = unilang_server::DEFAULT_PORT, env = "UNILANG_PORT")]
        port: u16,
        /// 访问密码（设置后需登录才能使用；推荐公网/局域网自部署时设置）
        #[arg(long, env = "UNILANG_PASSWORD")]
        password: Option<String>,
        /// 空闲自动退出分钟数（供外部管理器静默拉起时释放内存，不传则常驻）
        #[arg(long, env = "UNILANG_IDLE_EXIT_MIN")]
        idle_exit_min: Option<u64>,
        /// 启动后用浏览器打开界面
        #[arg(long)]
        open: bool,
    },
}

#[derive(Subcommand)]
enum HubCmd {
    /// 从本地数据库只读导出 Hub 静态 JSON 包（不包含原文）
    Export {
        /// 游戏 ID
        #[arg(long, short)]
        game: String,
        /// 目标语言（如 zh-Hans）
        #[arg(long, default_value = "zh-Hans")]
        lang: String,
        /// 创意工坊 ID（写入包元数据；未传 --mod-ref 时同时作为过滤条件）
        #[arg(long)]
        workshop_id: String,
        /// 可选：按 mod root URI 或名称过滤（用于未记录 workshop_id 的外部导入 mod）
        #[arg(long)]
        mod_ref: Option<String>,
        /// 输出 JSON 文件路径
        #[arg(long, short)]
        out: PathBuf,
    },
}

#[derive(Subcommand)]
enum TmCmd {
    /// 把库里已翻译 / 已校对 / 定稿的译文全部收进 TM
    Rebuild,
    /// 查询 TM（精确 + 模糊）
    Search {
        text: String,
        #[arg(long, short, default_value = "")]
        game: String,
        #[arg(long, default_value = "en")]
        src: String,
        #[arg(long, default_value = "zh-Hans")]
        tgt: String,
        /// 最低匹配度
        #[arg(long, default_value_t = 70)]
        min: u8,
        #[arg(long, default_value_t = 10)]
        limit: usize,
    },
    /// 导入 TMX
    Import {
        file: PathBuf,
        /// 条目归属的游戏（TMX 里有 x-game 时以 TMX 为准）
        #[arg(long, short, default_value = "")]
        game: String,
    },
    /// 导出 TMX
    Export {
        file: PathBuf,
        #[arg(long, default_value = "en")]
        src: String,
        #[arg(long, default_value = "zh-Hans")]
        tgt: String,
    },
}

#[derive(Subcommand)]
enum TermCmd {
    /// 添加或更新术语。作用域：global / game:<id> / mod:<id>
    Add {
        scope: String,
        source: String,
        target: String,
        /// 禁用译法，可多次给出
        #[arg(long)]
        forbid: Vec<String>,
        #[arg(long)]
        note: Option<String>,
        #[arg(long)]
        pos: Option<String>,
        /// 区分大小写
        #[arg(long)]
        case: bool,
    },
    /// 列出某作用域的术语
    List { scope: String },
    /// 删除术语
    Rm { id: i64 },
    /// 确认候选术语（之后参与检查）
    Approve { id: i64 },
    /// 从 CSV / TBX 导入
    Import { scope: String, file: PathBuf },
    /// 导出为 CSV
    Export { scope: String, file: PathBuf },
    /// 从 mod 原文提取候选术语（写进该游戏作用域，未确认）
    Extract {
        mod_id: i64,
        /// 最少出现次数
        #[arg(long, default_value_t = 3)]
        min: usize,
    },
}

fn default_db() -> Result<PathBuf> {
    ops::env::default_db()
}

fn registry(extra: Option<&Path>) -> Result<Registry> {
    let mut r = Registry::builtin()?;
    if let Some(d) = extra {
        r.load_dir(d)?;
    }
    Ok(r)
}

fn db_path(db: Option<PathBuf>) -> Result<PathBuf> {
    match db {
        Some(p) => Ok(p),
        None => default_db(),
    }
}

fn open_store(db: Option<PathBuf>) -> Result<Store> {
    let path = db_path(db)?;
    Store::open(&path).with_context(|| format!("打开数据库 {}", path.display()))
}

fn print_scan(items: &[ScanItem]) {
    if items.is_empty() {
        println!("没有找到可识别的原文文件。");
        return;
    }
    for it in items {
        let tgt = match it.target_entries {
            Some(n) => format!("{n} 条"),
            None => "不存在".into(),
        };
        println!(
            "[{}] {}（{} 条）→ {}（{}）",
            it.format.as_str(),
            it.found.source_rel,
            it.source_entries,
            it.found.target_rel,
            tgt
        );
    }
}

fn print_check(files: &[FileFindings], limit: usize) -> (usize, usize) {
    let (mut errors, mut warnings) = (0, 0);
    for f in files {
        let e = f
            .findings
            .iter()
            .filter(|x| x.severity == Severity::Error)
            .count();
        let w = f
            .findings
            .iter()
            .filter(|x| x.severity == Severity::Warning)
            .count();
        errors += e;
        warnings += w;
        let mark = if e > 0 { "✗" } else { "✓" };
        let exists = if f.target_exists {
            ""
        } else {
            "（文件不存在）"
        };
        println!(
            "{mark} {}{exists}  错误 {e}，警告 {w}，提示 {}",
            f.target_rel,
            f.findings.len() - e - w
        );
        for x in f.findings.iter().take(limit) {
            println!(
                "    {:<7} {:<14} 第 {:>4} 行  {}  {}",
                x.severity.as_str(),
                x.kind.as_str(),
                x.line,
                x.key,
                x.detail
            );
        }
        if f.findings.len() > limit {
            println!("    … 还有 {} 条（--limit 调整）", f.findings.len() - limit);
        }
    }
    (errors, warnings)
}

fn run(cli: Cli) -> Result<ExitCode> {
    let reg = registry(cli.profiles.as_deref())?;
    let cmd = cli.cmd.unwrap_or_else(|| Cmd::Serve {
        host: std::env::var("UNILANG_HOST").unwrap_or_else(|_| "127.0.0.1".to_string()),
        port: std::env::var("UNILANG_PORT")
            .ok()
            .and_then(|v| v.parse::<u16>().ok())
            .unwrap_or(unilang_server::DEFAULT_PORT),
        password: std::env::var("UNILANG_PASSWORD")
            .ok()
            .filter(|s| !s.is_empty()),
        idle_exit_min: std::env::var("UNILANG_IDLE_EXIT_MIN")
            .ok()
            .and_then(|v| v.parse::<u64>().ok()),
        open: true,
    });
    match cmd {
        Cmd::Profiles => {
            for p in reg.all() {
                let appid = p
                    .steam_appid
                    .map(|a| format!("  steam:{a}"))
                    .unwrap_or_default();
                println!("{:<12} {}{appid}", p.id, p.name);
            }
        }
        Cmd::Scan { game, root } => print_scan(&ops::scan(reg.get(&game)?, &root)?),
        Cmd::Check {
            game,
            root,
            strict,
            limit,
            no_terms,
        } => {
            let profile = reg.get(&game)?;
            let path = db_path(cli.db)?;
            let matcher = if !no_terms && path.exists() {
                let store = Store::open(&path)?;
                let langs = profile
                    .rules
                    .first()
                    .map(|r| ops::terms::Langs::new(&r.source_lang, &r.target_lang))
                    .context("游戏配置没有资源规则")?;
                let m = ops::terms::matcher(&store, &game, None, &langs)?;
                (!m.is_empty()).then_some(m)
            } else {
                None
            };
            if let Some(m) = &matcher {
                println!("使用术语 {} 条", m.terms().len());
            }
            let files = ops::check(profile, &root, matcher.as_deref(), QaOptions { strict })?;
            if files.is_empty() {
                println!("没有找到可识别的原文文件。");
                return Ok(ExitCode::from(2));
            }
            let (e, w) = print_check(&files, limit);
            println!("合计：错误 {e}，警告 {w}");
            if e > 0 {
                return Ok(ExitCode::from(1));
            }
        }
        Cmd::Import { game, root, name } => {
            let mut store = open_store(cli.db)?;
            let r = ops::import(&mut store, reg.get(&game)?, &root, name.as_deref())?;
            println!(
                "mod #{}：{} 个文件；新增 {}，原文变化 {}，删除 {}，恢复 {}；导入译文 {}（与原文相同未导入 {}）；TM 新增 {}",
                r.mod_id,
                r.resources,
                r.added,
                r.changed,
                r.removed,
                r.restored,
                r.imported,
                r.same_as_source,
                r.tm_added
            );
            if !r.conflicts.is_empty() {
                println!(
                    "冲突 {} 条（文件与库中已锁定的译文不同，保留库中版本）：",
                    r.conflicts.len()
                );
                for c in r.conflicts.iter().take(20) {
                    println!("    {c}");
                }
            }
        }
        Cmd::Status => {
            let store = open_store(cli.db)?;
            let list = ops::status(&store)?;
            if list.is_empty() {
                println!("库里还没有 mod。先运行 `unilang import`。");
            }
            for m in list {
                let c = &m.counts;
                let active = c.active().max(1);
                let pct = c.done() as f64 * 100.0 / active as f64;
                let parts: Vec<String> = State::ALL
                    .iter()
                    .filter_map(|&s| {
                        let n = ops::count_of(c, s);
                        (n > 0).then(|| format!("{} {n}", s.as_str()))
                    })
                    .collect();
                println!(
                    "#{:<3} [{}] {:<28} {:>5.1}%  {:<15} {}",
                    m.id,
                    m.game_id,
                    m.name,
                    pct,
                    m.status.as_str(),
                    parts.join(" · ")
                );
            }
        }
        Cmd::Working {
            mod_id,
            path,
            resource,
            clear,
        } => {
            let mut store = open_store(cli.db)?;
            if path.is_none() && !clear {
                for r in store.resources(mod_id)? {
                    println!(
                        "资源 #{} {}：工作副本 {}",
                        r.id,
                        r.source_path,
                        r.working_path
                            .as_deref()
                            .unwrap_or("（未设置，用 mod 目录里的译文）")
                    );
                }
            } else {
                let w =
                    ops::layers::set_working(&mut store, &reg, mod_id, resource, path.as_deref())?;
                match &w.path {
                    Some(p) => println!(
                        "{} 的工作副本：{}{}",
                        w.resource,
                        p.display(),
                        if w.copied_from_baseline {
                            "（从自带译文复制）"
                        } else {
                            ""
                        }
                    ),
                    None => println!("{} 已取消工作副本", w.resource),
                }
                println!(
                    "重新导入：译文 {} 条，基线 {} 条，冲突 {} 条",
                    w.import.imported,
                    w.import.baseline,
                    w.import.conflicts.len()
                );
            }
        }
        Cmd::Compare { mod_id, strict } => {
            let store = open_store(cli.db)?;
            let c = ops::layers::counts(&store, &reg, mod_id, !strict, None)?;
            if c.with_baseline == 0 {
                println!("这个 mod 没有自带译文，没有可对照的基线。");
            }
            println!(
                "一致 {}，已修订 {}，新增（自带没有）{}，缺失（自带有、我没有）{}，有告警 {}",
                c.same, c.modified, c.no_baseline, c.baseline_only, c.lint
            );
        }
        Cmd::Deliver {
            mod_id,
            out,
            in_place,
            keep_newlines,
            no_record,
            note,
        } => {
            let store = open_store(cli.db)?;
            let m = store
                .get_mod(mod_id)?
                .with_context(|| format!("没有 id 为 {mod_id} 的 mod"))?;
            ops::deliver::ensure_has_text(&store, mod_id)?;
            let dest = if in_place {
                ops::deliver::MirrorOut::InPlace {
                    backup_dir: backup_dir()?.join("working"),
                }
            } else {
                let safe: String = m
                    .name
                    .chars()
                    .map(|c| {
                        if c.is_alphanumeric() || c == '-' || c == '_' {
                            c
                        } else {
                            '_'
                        }
                    })
                    .collect();
                ops::deliver::MirrorOut::Dir(
                    out.unwrap_or(ops::env::data_dir()?.join("exports").join(safe)),
                )
            };
            let opts = ops::deliver::MirrorOptions {
                out: dest,
                escape_newlines: !keep_newlines,
                deliver: !no_record,
                note,
            };
            for f in ops::deliver::export_mirror(&store, reg.get(&m.game_id)?, mod_id, &opts)? {
                println!("已写入 {}（译文 {} 条）", f.path.display(), f.updated);
            }
            if !no_record {
                println!(
                    "已记一次交稿；以后可以用 `unilang changelog {mod_id} --since-delivery` 对照这一次。"
                );
            }
        }
        Cmd::Changelog {
            mod_id,
            since_delivery,
            strict,
            out,
        } => {
            let store = open_store(cli.db)?;
            let against = if since_delivery {
                ops::deliver::Against::LastDelivery
            } else {
                ops::deliver::Against::Baseline
            };
            let (md, st) = ops::deliver::changelog(&store, mod_id, against, !strict)?;
            match out {
                Some(p) => {
                    std::fs::write(&p, &md).with_context(|| format!("写入 {}", p.display()))?;
                    println!(
                        "新增 {}，修订 {}，移除 {}，仍缺 {}；已写入 {}",
                        st.added,
                        st.modified,
                        st.removed,
                        st.missing,
                        p.display()
                    );
                }
                None => print!("{md}"),
            }
        }
        Cmd::Vanilla { game, game_dir } => {
            let mut store = open_store(cli.db)?;
            let g = open_game(&game, game_dir)?;
            let r = ops::reference::import_vanilla(&mut store, g.as_ref(), "en", "zh-Hans")?;
            println!(
                "本体中英对照 {} 条；翻译记忆新增 {}；术语新增 {}",
                r.pairs, r.tm_added, r.terms_added
            );
        }
        Cmd::Export { mod_id, out } => {
            let store = open_store(cli.db)?;
            let m = store
                .get_mod(mod_id)?
                .with_context(|| format!("没有 id 为 {mod_id} 的 mod"))?;
            let files = ops::export(&store, reg.get(&m.game_id)?, mod_id, out.as_deref())?;
            for f in files {
                let action = if !f.written {
                    "未改动"
                } else if f.created {
                    "新建"
                } else {
                    "已写入"
                };
                println!(
                    "{action} {}（改 {}，增 {}）",
                    f.path.display(),
                    f.updated,
                    f.inserted
                );
                if let Some(n) = f.note {
                    println!("    注意：{n}");
                }
            }
        }
        Cmd::Tm { cmd } => {
            let mut store = open_store(cli.db)?;
            run_tm(&mut store, cmd)?;
        }
        Cmd::Translate {
            mod_id,
            mt,
            llm,
            no_llm,
            no_mt,
            batch,
            limit,
            dry_run,
        } => {
            let mut store = open_store(cli.db)?;
            let opts = ops::translate::Options {
                batch,
                limit,
                dry_run,
                only: None,
                context: Default::default(),
                ..Default::default()
            };
            return run_translate(
                &mut store,
                &reg,
                cli.engines,
                mod_id,
                (mt, llm, no_llm, no_mt),
                opts,
            );
        }
        Cmd::Engine { cmd } => run_engine(cli.db, cli.engines, cmd)?,
        Cmd::Sync {
            mod_id,
            offline,
            no_tm,
        } => {
            let mut store = open_store(cli.db)?;
            run_sync(&mut store, &reg, mod_id, offline, no_tm)?;
        }
        Cmd::Watch {
            every,
            offline,
            play,
            game_dir,
        } => {
            let mut store = open_store(cli.db)?;
            println!("每 {every} 分钟检查一次；Ctrl+C 结束。");
            loop {
                let t = unilang_mt::engines::utc_date(
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs() as i64)
                        .unwrap_or(0),
                );
                println!("── {t} ──");
                if let Err(e) = run_sync(&mut store, &reg, None, offline, false) {
                    println!("本轮维护出错：{e:#}");
                }
                if let Some(g) = &play {
                    let cmd = PlayCmd::Sync {
                        game: g.clone(),
                        game_dir: game_dir.clone(),
                        dry_run: false,
                        no_engines: false,
                        limit: None,
                    };
                    if let Err(e) = run_play(&mut store, &reg, cli.engines.clone(), cmd) {
                        println!("个人汉化包本轮未更新：{e:#}");
                    }
                }
                std::thread::sleep(std::time::Duration::from_secs(every.max(1) * 60));
            }
        }
        Cmd::Play { cmd } => {
            let mut store = open_store(cli.db)?;
            return run_play(&mut store, &reg, cli.engines, cmd);
        }
        Cmd::Pretranslate { mod_id } => {
            let mut store = open_store(cli.db)?;
            let r = ops::tm::pretranslate(&mut store, mod_id)?;
            println!(
                "检查 {} 条未翻译 / 需复核；TM 填充 {}；人工锁定未覆盖 {}",
                r.considered, r.filled, r.locked
            );
        }
        Cmd::Term { src, tgt, cmd } => {
            let mut store = open_store(cli.db)?;
            run_term(&mut store, &ops::terms::Langs::new(&src, &tgt), cmd)?;
        }
        Cmd::Serve {
            host,
            port,
            password,
            idle_exit_min,
            open,
        } => run_serve(
            cli.data_dir,
            cli.db,
            cli.engines,
            cli.profiles,
            host,
            port,
            password,
            idle_exit_min,
            open,
        )?,
        Cmd::Roundtrip { format, file } => {
            let kind = unilang_formats::FormatKind::parse_name(&format).expect("clap 已校验");
            let text = std::fs::read_to_string(&file)
                .with_context(|| format!("读取 {}", file.display()))?;
            let parsed = unilang_formats::parse(kind, &text)?;
            let ups: Vec<_> = parsed
                .entries
                .iter()
                .map(|e| (e.key.clone(), e.value.clone()))
                .collect();
            let out = unilang_formats::write(kind, &text, &ups)?;
            let ok = out.text == text && !out.changed();
            println!(
                "{} {}：{} 条，重复 {}，跳过 {}",
                if ok {
                    "✓ 逐字节一致"
                } else {
                    "✗ 不一致"
                },
                file.display(),
                parsed.entries.len(),
                parsed.duplicates.len(),
                parsed.skipped.len()
            );
            if !ok {
                return Ok(ExitCode::from(1));
            }
        }
        Cmd::Hub { cmd } => match cmd {
            HubCmd::Export {
                game,
                lang,
                workshop_id,
                mod_ref,
                out,
            } => {
                let path = db_path(cli.db)?;
                let pack = ops::hub_client::export_hub_pack(
                    &path,
                    &game,
                    &lang,
                    &workshop_id,
                    mod_ref.as_deref(),
                )?;
                let json = serde_json::to_string_pretty(&pack).context("序列化 HubPack 失败")?;
                if let Some(parent) = out.parent().filter(|p| !p.as_os_str().is_empty()) {
                    std::fs::create_dir_all(parent)
                        .with_context(|| format!("创建输出目录 {}", parent.display()))?;
                }
                std::fs::write(&out, json.as_bytes())
                    .with_context(|| format!("写入 {}", out.display()))?;
                println!(
                    "已导出 {} 条（{}/{}/{}）到 {}",
                    pack.entries.len(),
                    pack.game_id,
                    pack.workshop_id,
                    pack.target_lang,
                    out.display()
                );
            }
        },
    }
    Ok(ExitCode::SUCCESS)
}

#[derive(Subcommand)]
enum PlayCmd {
    /// 汉化当前启用的 mod 并安装汉化包（游戏运行时拒绝写入）
    Sync {
        /// 游戏配置 id
        game: String,
        /// 游戏目录（默认从 Steam 库里找）
        #[arg(long)]
        game_dir: Option<PathBuf>,
        /// 只列出每个 mod 要翻多少条，不写任何文件
        #[arg(long)]
        dry_run: bool,
        /// 不调用翻译引擎，只用 TM 和已有汉化
        #[arg(long)]
        no_engines: bool,
        /// 每个 mod 最多机翻多少条
        #[arg(long)]
        limit: Option<usize>,
    },
    /// 卸载汉化包并从加载列表移除
    Remove {
        game: String,
        #[arg(long)]
        game_dir: Option<PathBuf>,
    },
    /// 列出当前启用的 mod 及其文本语言
    Mods {
        game: String,
        #[arg(long)]
        game_dir: Option<PathBuf>,
    },
}

#[derive(Subcommand)]
enum EngineCmd {
    /// 写出带全部引擎的配置模板（默认都关闭）
    Init {
        /// 覆盖已有配置
        #[arg(long)]
        force: bool,
    },
    /// 列出引擎、密钥状态和本月用量
    List,
    /// 把密钥存进系统钥匙串（名字对应配置里的 keyring = "..."）
    SetKey { name: String },
    /// 用一句话测试某个引擎
    Test {
        id: String,
        #[arg(default_value = "Connect the Storage Bus to the Power Core.")]
        text: String,
        #[arg(long, default_value = "zh-Hans")]
        tgt: String,
    },
}

fn engines_path(p: Option<PathBuf>) -> Result<PathBuf> {
    match p {
        Some(p) => Ok(p),
        None => Ok(default_db()?.with_file_name("engines.toml")),
    }
}

fn load_engines(p: Option<PathBuf>) -> Result<(PathBuf, unilang_mt::EnginesConfig)> {
    let path = engines_path(p)?;
    let text = std::fs::read_to_string(&path).with_context(|| {
        format!(
            "读取引擎配置 {}（先运行 `unilang engine init`）",
            path.display()
        )
    })?;
    let cfg = unilang_mt::EnginesConfig::from_toml(&text)
        .map_err(|e| anyhow::anyhow!("引擎配置 {} 无效：{e}", path.display()))?;
    Ok((path, cfg))
}

fn run_engine(cli_db: Option<PathBuf>, engines: Option<PathBuf>, cmd: EngineCmd) -> Result<()> {
    use unilang_mt::config::{Kind, TEMPLATE, store_secret};
    match cmd {
        EngineCmd::Init { force } => {
            let path = engines_path(engines)?;
            if path.exists() && !force {
                anyhow::bail!("{} 已存在；要覆盖请加 --force", path.display());
            }
            std::fs::write(&path, TEMPLATE).with_context(|| format!("写入 {}", path.display()))?;
            println!(
                "已写出 {}。填好密钥后把要用的引擎改成 enabled = true。",
                path.display()
            );
        }
        EngineCmd::List => {
            let (path, cfg) = load_engines(engines)?;
            let store = open_store(cli_db)?;
            let month = unilang_mt::engines::utc_month_now();
            println!("配置：{}    月份：{month}", path.display());
            for e in &cfg.engines {
                let key = match e.build() {
                    Ok(_) => "就绪".to_owned(),
                    Err(err) => format!("{err}"),
                };
                let u = store.usage(&e.id, &month)?;
                let quota = match e.monthly_chars {
                    Some(l) => format!("{} / {l}", u.chars),
                    None => format!("{} / 不限", u.chars),
                };
                let flag = if u.exhausted {
                    "  [本月已用尽]"
                } else {
                    ""
                };
                let kind = if e.kind == Kind::Openai {
                    "大模型"
                } else {
                    "机翻"
                };
                let on = if e.enabled { "启用" } else { "关闭" };
                println!("{:<12} {kind:<4} {on}  用量 {quota}{flag}  {key}", e.id);
            }
        }
        EngineCmd::SetKey { name } => {
            let v = rpassword::prompt_password(format!("输入 `{name}` 的密钥（不回显）："))?;
            if v.trim().is_empty() {
                anyhow::bail!("密钥为空，未保存");
            }
            store_secret(&name, v.trim())?;
            println!("已存入系统钥匙串：unilang / {name}");
        }
        EngineCmd::Test { id, text, tgt } => {
            let (_, cfg) = load_engines(engines)?;
            let e = cfg
                .get(&id)
                .with_context(|| format!("配置里没有引擎 `{id}`"))?;
            let built = e.build()?;
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()?;
            let engine = built.engine();
            let batch = unilang_mt::Batch {
                texts: vec![text.clone()],
                source_lang: "en".into(),
                target_lang: unilang_core::lang::canonical(&tgt),
            };
            let t0 = std::time::Instant::now();
            let out = rt.block_on(unilang_mt::translate_with_retry(engine.as_ref(), &batch, 1))?;
            let shown = match engine.mask_style() {
                unilang_mt::MaskStyle::XmlTag => unilang_mt::mask::html_unescape(&out[0]),
                unilang_mt::MaskStyle::Brackets => out[0].clone(),
            };
            println!("{text}\n→ {shown}\n（{} ms）", t0.elapsed().as_millis());
        }
    }
    Ok(())
}

fn run_translate(
    store: &mut Store,
    reg: &Registry,
    engines: Option<PathBuf>,
    mod_id: i64,
    pick: (Option<Vec<String>>, Option<String>, bool, bool),
    opts: ops::translate::Options,
) -> Result<ExitCode> {
    let (mt_ids, llm_id, no_llm, no_mt) = pick;
    let m = store
        .get_mod(mod_id)?
        .with_context(|| format!("没有 id 为 {mod_id} 的 mod"))?;
    let profile = reg.get(&m.game_id)?;
    let (mt, llm) = if opts.dry_run {
        (Vec::new(), Vec::new())
    } else {
        let (_, cfg) = load_engines(engines)?;
        let (mt, llm) = select_engines(&cfg, (mt_ids, llm_id, no_llm, no_mt))?;
        if mt.is_empty() && llm.is_empty() {
            anyhow::bail!("没有可用的引擎：运行 `unilang engine list` 查看密钥和启用状态");
        }
        (mt, llm)
    };
    print_translate_header(&mt, &llm, opts.dry_run);
    let r = ops::translate::translate(store, profile, mod_id, &mt, &llm, &opts)?;
    if opts.dry_run {
        println!(
            "待翻译 {} 条，共 {} 字符（未调用任何引擎）",
            r.considered, r.chars
        );
        return Ok(ExitCode::SUCCESS);
    }
    print_translate_report(&r);
    Ok(if r.failed.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    })
}

type EnginePick = (Option<Vec<String>>, Option<String>, bool, bool);

/// 按命令行选择与配置里的启用状态挑出引擎（与后台服务共用规则）。密钥缺失的跳过并提示。
fn select_engines(
    cfg: &unilang_mt::EnginesConfig,
    pick: EnginePick,
) -> Result<(
    Vec<ops::translate::MtEngine>,
    Vec<ops::translate::LlmEngine>,
)> {
    let (mt, llm, no_llm, no_mt) = pick;
    let (mt, llm, notes) = ops::env::select_engines(
        cfg,
        &ops::env::Pick {
            mt,
            llm,
            no_llm,
            no_mt,
        },
    )?;
    for n in notes {
        println!("{n}");
    }
    Ok((mt, llm))
}

fn print_translate_header(
    mt: &[ops::translate::MtEngine],
    llm: &[ops::translate::LlmEngine],
    dry_run: bool,
) {
    if dry_run {
        return;
    }
    let names: Vec<&str> = mt.iter().map(|e| e.config.id.as_str()).collect();
    println!(
        "机翻：{}；精修：{}",
        if names.is_empty() {
            "无".into()
        } else {
            names.join(" → ")
        },
        if llm.is_empty() {
            "无".into()
        } else {
            llm.iter()
                .map(|l| l.config.id.as_str())
                .collect::<Vec<_>>()
                .join(" → ")
        }
    );
}

fn print_translate_report(r: &ops::translate::Report) {
    println!(
        "待翻译 {} 条：机翻写入 {}，大模型写入 {}；其中有疑问 {}；缓存命中 {}",
        r.considered, r.mt_filled, r.llm_filled, r.doubtful, r.cache_hits
    );
    for (e, n) in &r.sent {
        println!("    {e} 发送 {n} 字符");
    }
    for (e, why) in &r.skipped {
        println!("    跳过 {e}：{why}");
    }
    if !r.failed.is_empty() {
        println!("未完成 {} 条：", r.failed.len());
        for (k, why) in r.failed.iter().take(20) {
            println!("    {k}：{why}");
        }
    }
}

fn backup_dir() -> Result<PathBuf> {
    ops::env::backup_dir()
}

#[allow(clippy::too_many_arguments)]
fn run_serve(
    explicit_data_dir: Option<PathBuf>,
    db: Option<PathBuf>,
    engines: Option<PathBuf>,
    profiles: Option<PathBuf>,
    host: String,
    port: u16,
    password: Option<String>,
    idle_exit_min: Option<u64>,
    open: bool,
) -> Result<()> {
    let isolated = explicit_data_dir.is_some();
    let data_dir = ops::env::resolve_data_dir(explicit_data_dir)?;
    let has_pwd = password.as_deref().is_some_and(|s| !s.trim().is_empty());
    let is_remote = host != "127.0.0.1" && host != "localhost" && host != "::1";
    let resolved_db = match db {
        Some(p) => p,
        None if isolated => data_dir.join("unilang.db"),
        None => default_db()?,
    };
    let resolved_engines = match engines {
        Some(p) => p,
        None if isolated => data_dir.join("engines.toml"),
        None => engines_path(None)?,
    };
    let cfg = unilang_server::ServeConfig {
        host: host.clone(),
        port,
        db: resolved_db,
        engines: resolved_engines,
        data_dir,
        profiles,
        scheduler: true,
        password,
        idle_exit_min,
        register_ecosystem: !isolated,
    };
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    rt.block_on(async move {
        let (tx, rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(unilang_server::serve(cfg, Some(tx)));
        if let Ok((addr, _)) = rx.await {
            let url = format!("http://{addr}/");
            println!("Unilang 后台服务已启动：{url}");
            if is_remote {
                if has_pwd {
                    println!("自部署模式：已启用密码登录保护。Ctrl+C 结束。");
                } else {
                    println!("警告：监听 {host} 但未设置 UNILANG_PASSWORD，建议配合密码或反向代理鉴权使用。");
                }
            } else {
                println!("只接受本机访问。Ctrl+C 结束。");
            }
            if open {
                #[cfg(windows)]
                let _ = std::process::Command::new("explorer").arg(&url).spawn();
                #[cfg(not(windows))]
                let _ = std::process::Command::new("xdg-open").arg(&url).spawn();
            }
        }
        server
            .await
            .map_err(|e| anyhow::anyhow!("服务线程异常：{e}"))?
    })
}

fn open_game(game: &str, game_dir: Option<PathBuf>) -> Result<Box<dyn unilang_games::Game>> {
    let dir = match game_dir {
        Some(d) => d,
        None => ops::personal::locate_game(game, None)?,
    };
    Ok(unilang_games::open(game, dir)?)
}

fn change_line(c: &ops::maintain::Change) -> String {
    use ops::maintain::Change;
    match c {
        Change::Tracked => "开始跟踪".into(),
        Change::Reimported(r) => format!(
            "原文更新：新增 {}，修改 {}，删除 {}",
            r.added, r.changed, r.removed
        ),
        Change::RemoteNewer { local, remote } => format!(
            "创意工坊有新版本（本地 {} → 远程 {}），等 Steam 下载后自动处理",
            local.map_or("未知".into(), fmt_time),
            fmt_time(*remote)
        ),
        Change::RemoteMissing => "创意工坊上已找不到".into(),
        Change::LocalMissing => "本地目录不见了".into(),
        Change::Failed(e) => format!("检查失败，下次同步重试：{e}"),
    }
}

fn fmt_time(ts: i64) -> String {
    unilang_mt::engines::utc_date(ts)
}

fn run_sync(
    store: &mut Store,
    reg: &Registry,
    mod_id: Option<i64>,
    offline: bool,
    no_tm: bool,
) -> Result<()> {
    let opts = ops::maintain::Options {
        remote: !offline,
        pretranslate: !no_tm,
        ..Default::default()
    };
    let r = ops::maintain::check(store, reg, mod_id, &opts)?;
    if let Some(e) = &r.remote_error {
        println!("创意工坊查询失败（本地检查照常完成）：{e}");
    }
    if r.mods.is_empty() {
        println!("检查了 {} 个 mod，没有变化。", r.checked);
    }
    for m in &r.mods {
        for c in &m.changes {
            println!("#{:<3} {}：{}", m.mod_id, m.name, change_line(c));
        }
        if m.filled_from_tm > 0 {
            println!(
                "#{:<3} {}：TM 预翻译 {} 条",
                m.mod_id, m.name, m.filled_from_tm
            );
        }
    }
    Ok(())
}

fn print_personal(r: &ops::personal::Report, dry_run: bool) {
    for m in &r.mods {
        if dry_run {
            println!(
                "{:>3}. {:<32} {} 条：已有中文 {}，需要翻译 {}",
                m.order, m.name, m.source_keys, m.covered, m.missing
            );
        } else {
            println!(
                "{:>3}. {:<32} {} 条：已有中文 {}，汉化包 {}，仍缺 {}",
                m.order, m.name, m.source_keys, m.covered, m.packed, m.missing
            );
        }
    }
    for (n, why) in &r.skipped {
        println!("     跳过 {n}：{why}");
    }
    if dry_run {
        return;
    }
    if r.tm_filled > 0 {
        println!("TM 预翻译 {} 条", r.tm_filled);
    }
    if let Some(t) = &r.translate {
        print_translate_report(t);
    }
    match &r.install {
        Some(i) => {
            println!("汉化包：{}（{} 个文件）", i.pack_dir.display(), i.files);
            if i.enabled_now {
                println!(
                    "已加入加载列表；原配置备份在 {}",
                    i.backup
                        .as_ref()
                        .map_or("-".into(), |b| b.display().to_string())
                );
            }
        }
        None if r.removed_pack => println!("没有可写的译文，已移除旧的汉化包。"),
        None => println!("没有可写的译文：先配置翻译引擎，或用 TM / 术语库积累译文。"),
    }
}

#[allow(clippy::too_many_arguments)]
fn run_play(
    store: &mut Store,
    reg: &Registry,
    engines: Option<PathBuf>,
    cmd: PlayCmd,
) -> Result<ExitCode> {
    match cmd {
        PlayCmd::Sync {
            game,
            game_dir,
            dry_run,
            no_engines,
            limit,
        } => {
            let g = open_game(&game, game_dir)?;
            let profile = reg.get(&game)?;
            let path = engines_path(engines)?;
            let (mt, llm) = if dry_run || no_engines || !path.exists() {
                (Vec::new(), Vec::new())
            } else {
                let (_, cfg) = load_engines(Some(path))?;
                select_engines(&cfg, (None, None, false, false))?
            };
            print_translate_header(&mt, &llm, dry_run || (mt.is_empty() && llm.is_empty()));
            let opts = ops::personal::Options {
                dry_run,
                backup_dir: backup_dir()?.join(&game),
                translate: ops::translate::Options {
                    limit,
                    ..Default::default()
                },
                exclude: Vec::new(),
            };
            let r = ops::personal::sync(store, profile, g.as_ref(), &mt, &llm, &opts)?;
            print_personal(&r, dry_run);
        }
        PlayCmd::Remove { game, game_dir } => {
            let g = open_game(&game, game_dir)?;
            let changed = ops::personal::remove(g.as_ref(), &backup_dir()?.join(&game))?;
            println!(
                "{}",
                if changed {
                    "已卸载汉化包，并从加载列表移除。"
                } else {
                    "没有安装过汉化包。"
                }
            );
        }
        PlayCmd::Mods { game, game_dir } => {
            let g = open_game(&game, game_dir)?;
            println!("游戏目录：{}", g.game_dir().display());
            for m in g.enabled_mods()? {
                let langs: Vec<&str> = m.texts.iter().map(|t| t.lang.as_str()).collect();
                let ws = m
                    .workshop_id
                    .map(|w| format!("  创意工坊 {w}"))
                    .unwrap_or_default();
                let kind = if m.core { "本体" } else { "mod" };
                println!(
                    "{:>3}. [{kind}] {}{ws}  语言：{}",
                    m.order,
                    m.name,
                    langs.join(" ")
                );
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn run_tm(store: &mut Store, cmd: TmCmd) -> Result<()> {
    match cmd {
        TmCmd::Rebuild => {
            let r = ops::tm::harvest(store, None)?;
            println!(
                "扫描 {} 条译文；TM 新增 {}，合并 {}；TM 共 {} 条",
                r.scanned,
                r.inserted,
                r.merged,
                store.tm_count()?
            );
        }
        TmCmd::Search {
            text,
            game,
            src,
            tgt,
            min,
            limit,
        } => {
            let hits = ops::tm::lookup(
                store,
                ops::tm::Query {
                    source: &text,
                    source_lang: &src,
                    target_lang: &tgt,
                    game_id: &game,
                    key: None,
                },
                min,
                limit,
            )?;
            if hits.is_empty() {
                println!("没有匹配度 ≥ {min} 的条目。");
            }
            for h in hits {
                let from = match (&h.hit.game_id, &h.hit.mod_name) {
                    (g, Some(m)) if !g.is_empty() => format!("{g}/{m}"),
                    (g, _) if !g.is_empty() => g.clone(),
                    _ => "-".into(),
                };
                println!(
                    "{:>3}%  {}  →  {}    [{} · {}]",
                    h.score, h.hit.source, h.hit.target, h.hit.quality, from
                );
            }
        }
        TmCmd::Import { file, game } => {
            let text = std::fs::read_to_string(&file)
                .with_context(|| format!("读取 {}", file.display()))?;
            let (ins, merged) = ops::tm::import_tmx(store, &text, &game)?;
            println!("TMX 导入：新增 {ins}，合并 {merged}");
        }
        TmCmd::Export { file, src, tgt } => {
            let (xml, n) = ops::tm::export_tmx(store, &src, &tgt)?;
            std::fs::write(&file, xml).with_context(|| format!("写入 {}", file.display()))?;
            println!("导出 {n} 条到 {}", file.display());
        }
    }
    Ok(())
}

fn run_term(store: &mut Store, l: &ops::terms::Langs, cmd: TermCmd) -> Result<()> {
    use ops::terms::Scope;
    match cmd {
        TermCmd::Add {
            scope,
            source,
            target,
            forbid,
            note,
            pos,
            case,
        } => {
            let scope: Scope = scope.parse()?;
            let mut t = unilang_termbase::Term::new(source, target);
            t.forbidden = forbid;
            t.note = note;
            t.pos = pos;
            t.case_sensitive = case;
            let id = ops::terms::put(store, &scope, l, &t)?;
            println!("术语 #{id} 已保存到 {scope}");
        }
        TermCmd::List { scope } => {
            let scope: Scope = scope.parse()?;
            let rows = ops::terms::list(store, &scope, l)?;
            if rows.is_empty() {
                println!("{scope} 下没有术语。");
            }
            for r in rows {
                let t = &r.term;
                let mark = if t.approved { " " } else { "?" };
                let forbid = if t.forbidden.is_empty() {
                    String::new()
                } else {
                    format!("  禁用：{}", t.forbidden.join("、"))
                };
                let note = t
                    .note
                    .as_deref()
                    .map(|n| format!("  （{n}）"))
                    .unwrap_or_default();
                println!(
                    "{mark}#{:<5} {}  →  {}{forbid}{note}",
                    r.id, t.source, t.target
                );
            }
        }
        TermCmd::Rm { id } => {
            println!(
                "{}",
                if store.term_delete(id)? {
                    "已删除"
                } else {
                    "没有这个术语"
                }
            );
        }
        TermCmd::Approve { id } => {
            println!(
                "{}",
                if store.term_set_approved(id, true)? {
                    "已确认"
                } else {
                    "没有这个术语"
                }
            );
        }
        TermCmd::Import { scope, file } => {
            let scope: Scope = scope.parse()?;
            let n = ops::terms::import_file(store, &scope, l, &file)?;
            println!("导入 {n} 条到 {scope}");
        }
        TermCmd::Export { scope, file } => {
            let scope: Scope = scope.parse()?;
            let (csv, n) = ops::terms::export_csv(store, &scope, l)?;
            std::fs::write(&file, csv).with_context(|| format!("写入 {}", file.display()))?;
            println!("导出 {n} 条到 {}", file.display());
        }
        TermCmd::Extract { mod_id, min } => {
            let r = ops::terms::extract(store, mod_id, min)?;
            println!(
                "找到候选 {} 个，新增 {}（未确认；用 `term list` 查看、`term approve` 确认）",
                r.candidates, r.inserted
            );
        }
    }
    Ok(())
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("错误：{e:#}");
            ExitCode::from(2)
        }
    }
}
