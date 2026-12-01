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
    /// 数据库路径（默认：系统数据目录/Unilang/unilang.db，可用 UNILANG_DB 覆盖）
    #[arg(long, global = true, env = "UNILANG_DB")]
    db: Option<PathBuf>,
    /// 额外的游戏配置目录（同 id 覆盖内置配置）
    #[arg(long, global = true, env = "UNILANG_PROFILES")]
    profiles: Option<PathBuf>,
    /// 引擎配置文件（默认：系统数据目录/Unilang/engines.toml，可用 UNILANG_ENGINES 覆盖）
    #[arg(long, global = true, env = "UNILANG_ENGINES")]
    engines: Option<PathBuf>,
    #[command(subcommand)]
    cmd: Cmd,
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
    /// 翻译记忆：收录、查询、TMX 导入导出
    Tm {
        #[command(subcommand)]
        cmd: TmCmd,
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
        #[arg(long, short, value_parser = ["xml-keyed", "json"])]
        format: String,
        file: PathBuf,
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
    let dir = dirs::data_dir()
        .context("找不到系统数据目录，请用 --db 指定")?
        .join("Unilang");
    std::fs::create_dir_all(&dir).with_context(|| format!("创建 {}", dir.display()))?;
    Ok(dir.join("unilang.db"))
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
    match cli.cmd {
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
            let files = ops::check(profile, &root, matcher.as_ref(), QaOptions { strict })?;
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
    }
    Ok(ExitCode::SUCCESS)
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
    use unilang_mt::Built;
    use unilang_mt::config::Kind;
    let (mt_ids, llm_id, no_llm, no_mt) = pick;
    let m = store
        .get_mod(mod_id)?
        .with_context(|| format!("没有 id 为 {mod_id} 的 mod"))?;
    let profile = reg.get(&m.game_id)?;
    let (mt, llm) = if opts.dry_run {
        (Vec::new(), None)
    } else {
        let (_, cfg) = load_engines(engines)?;
        let mt_ids: Vec<String> = if no_mt {
            Vec::new()
        } else {
            mt_ids.unwrap_or_else(|| {
                cfg.engines
                    .iter()
                    .filter(|e| e.enabled && e.kind != Kind::Openai)
                    .map(|e| e.id.clone())
                    .collect()
            })
        };
        let mut mt = Vec::new();
        for id in &mt_ids {
            let c = cfg
                .get(id)
                .with_context(|| format!("配置里没有引擎 `{id}`"))?;
            match c.build() {
                Ok(Built::Mt(e)) => mt.push(ops::translate::MtEngine {
                    config: c.clone(),
                    engine: e,
                }),
                Ok(Built::Llm(_)) => anyhow::bail!("`{id}` 是大模型，请用 --llm 指定"),
                Err(e) => println!("跳过 {id}：{e}"),
            }
        }
        let llm_id = if no_llm {
            None
        } else {
            llm_id.or_else(|| {
                cfg.engines
                    .iter()
                    .find(|e| e.enabled && e.kind == Kind::Openai)
                    .map(|e| e.id.clone())
            })
        };
        let llm = match llm_id {
            Some(id) => {
                let c = cfg
                    .get(&id)
                    .with_context(|| format!("配置里没有引擎 `{id}`"))?;
                match c.build()? {
                    Built::Llm(e) => Some(ops::translate::LlmEngine {
                        config: c.clone(),
                        engine: e,
                    }),
                    Built::Mt(_) => anyhow::bail!("`{id}` 不是大模型"),
                }
            }
            None => None,
        };
        if mt.is_empty() && llm.is_none() {
            anyhow::bail!("没有可用的引擎：运行 `unilang engine list` 查看密钥和启用状态");
        }
        (mt, llm)
    };
    let names: Vec<&str> = mt.iter().map(|e| e.config.id.as_str()).collect();
    if !opts.dry_run {
        println!(
            "机翻：{}；精修：{}",
            if names.is_empty() {
                "无".into()
            } else {
                names.join(" → ")
            },
            llm.as_ref().map_or("无", |l| l.config.id.as_str())
        );
    }
    let r = ops::translate::translate(store, profile, mod_id, &mt, llm.as_ref(), &opts)?;
    if opts.dry_run {
        println!(
            "待翻译 {} 条，共 {} 字符（未调用任何引擎）",
            r.considered, r.chars
        );
        return Ok(ExitCode::SUCCESS);
    }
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
    Ok(if r.failed.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    })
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
