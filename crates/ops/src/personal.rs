//! 个人模式（架构文档 §12）：只翻译当前游戏已启用的 mod，合成一个汉化包并自动加入加载列表。
//!
//! 与工作室模式共用内核：同一个数据库、同一批 mod 行、同一个 TM 和术语库。
//! 差别只在编排：
//! - 范围：游戏当前启用的 mod（按游戏自己的清单列文本文件）；
//! - 跳过：任何已启用的包（含游戏本体）已经提供了中文的 key；
//! - 输出：一个汉化包（不改原 mod 的任何文件），改加载列表前先备份；
//! - 游戏运行时拒绝写入。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use unilang_core::{Event, Origin, State};
use unilang_formats::FormatKind;
use unilang_games::{EnabledMod, Game, InstallReport, PackFile};
use unilang_profiles::{Discovered, Profile};
use unilang_store::{EventRec, ModSource, Store};

use crate::translate::{self, LlmEngine, MtEngine};
use crate::{canonical_root, import_found, rel_path};

#[derive(Debug, Clone)]
pub struct Options {
    pub dry_run: bool,
    /// 加载列表等游戏文件的备份目录。
    pub backup_dir: PathBuf,
    /// 传给机翻流水线。
    pub translate: translate::Options,
    /// 不要汉化的 mod 目录（和游戏列出的目录比，不分大小写和斜杠方向）。
    pub exclude: Vec<String>,
}

fn norm_root(p: &str) -> String {
    p.replace('/', "\\")
        .trim_end_matches('\\')
        .trim_start_matches(r"\\?\")
        .to_lowercase()
}

impl Options {
    fn excluded(&self, m: &EnabledMod) -> bool {
        let r = norm_root(&m.root.to_string_lossy());
        self.exclude.iter().any(|e| norm_root(e) == r)
    }
}

#[derive(Debug, Clone, Default)]
pub struct ModPlan {
    pub name: String,
    pub order: usize,
    pub mod_id: Option<i64>,
    pub source_keys: usize,
    /// 别的包（或本 mod 自带的中文）已经提供的 key 数。
    pub covered: usize,
    /// 写进汉化包的条数。
    pub packed: usize,
    /// 还没有译文的条数。
    pub missing: usize,
    /// 已有中文主要来自哪个包（可能是 mod 自己、游戏本体或别的汉化包）。只在试跑时算。
    pub provider: Option<String>,
    /// 还缺的条目的英文字符数（估算机翻用量）。只在试跑时算。
    pub missing_chars: u64,
}

#[derive(Debug, Clone, Default)]
pub struct Report {
    pub mods: Vec<ModPlan>,
    pub skipped: Vec<(String, String)>,
    pub tm_filled: usize,
    pub translate: Option<translate::Report>,
    pub install: Option<InstallReport>,
    /// 没有可写的译文，汉化包被移除。
    pub removed_pack: bool,
}

/// （key，值，是否 `<Override>` 覆盖条目）
type Parsed = std::sync::Arc<Vec<(String, String, bool)>>;

/// 解析结果按（路径、修改时间、大小）缓存：打包预览会反复读游戏本体的大文件。
fn parse_keyed(path: &Path) -> Option<Parsed> {
    use std::sync::{Mutex, OnceLock};
    type Key = (PathBuf, Option<std::time::SystemTime>, u64);
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, (Key, Parsed)>>> = OnceLock::new();
    let meta = std::fs::metadata(path).ok()?;
    let key: Key = (path.to_path_buf(), meta.modified().ok(), meta.len());
    let cache = CACHE.get_or_init(Default::default);
    if let Some((k, v)) = cache.lock().ok()?.get(path)
        && *k == key
    {
        return Some(v.clone());
    }
    let text = std::fs::read_to_string(path).ok()?;
    let p = unilang_formats::parse(FormatKind::XmlKeyed, &text).ok()?;
    let v: Parsed = std::sync::Arc::new(
        p.entries
            .into_iter()
            .map(|e| (e.key, e.value, e.is_override))
            .collect(),
    );
    let mut c = cache.lock().ok()?;
    if c.len() > 256 {
        c.clear();
    }
    c.insert(path.to_path_buf(), (key, v.clone()));
    Some(v)
}

/// 已有目标语言文本：游戏实际会显示的那一条。
pub(crate) struct Existing {
    pub text: String,
    pub provider: String,
    pub is_override: bool,
}

/// 所有启用的包（含本体）里已有的目标语言 key → 游戏实际显示的译文与提供者。
///
/// 按 Barotrauma 本体的取舍（TextPack/TagLString）：候选按包的加载顺序排列，
/// 只要有 `<Override>` 条目，就只从第一个定义了 Override 的包里取（普通条目
/// 全部落选，哪怕排在前面）；没有 Override 时游戏在普通条目间随机取，这里
/// 取第一个。空的 Override 同样胜出（游戏显示空白），所以它也算已覆盖、
/// 且不能被后面的普通/覆盖条目顶掉；空的普通条目不算覆盖（维持原行为：
/// 仍可翻译打包，游戏随机取舍的边界见 PR 说明）。
fn existing_target(mods: &[EnabledMod], lang: &str) -> HashMap<String, Existing> {
    let mut out: HashMap<String, Existing> = HashMap::new();
    for m in mods {
        for t in m.texts.iter().filter(|t| t.lang == lang) {
            if let Some(entries) = parse_keyed(&rel_path(&m.root, &t.rel)) {
                for (k, v, is_override) in entries.iter() {
                    if *is_override {
                        match out.get(k) {
                            // 第一个 Override 包胜出，后面的不再顶掉。
                            Some(e) if e.is_override => {}
                            _ => {
                                out.insert(
                                    k.clone(),
                                    Existing {
                                        text: v.clone(),
                                        provider: m.name.clone(),
                                        is_override: true,
                                    },
                                );
                            }
                        }
                    } else if !v.trim().is_empty() && !out.contains_key(k) {
                        out.insert(
                            k.clone(),
                            Existing {
                                text: v.clone(),
                                provider: m.name.clone(),
                                is_override: false,
                            },
                        );
                    }
                }
            }
        }
    }
    out
}

fn source_files(m: &EnabledMod, source_lang: &str) -> Vec<String> {
    m.texts
        .iter()
        .filter(|t| t.lang == source_lang)
        .map(|t| t.rel.clone())
        .collect()
}

/// 跑一次个人模式同步。`engines` 为空时只用 TM。
pub fn sync(
    store: &mut Store,
    profile: &Profile,
    game: &dyn Game,
    mt: &[MtEngine],
    llm: &[LlmEngine],
    opts: &Options,
) -> Result<Report> {
    if !opts.dry_run {
        unilang_games::guard(game)?;
    }
    let rule = profile.rules.first().context("游戏配置没有资源规则")?;
    let (sl, tl) = (
        unilang_core::lang::canonical(&rule.source_lang),
        unilang_core::lang::canonical(&rule.target_lang),
    );
    let mods = game.enabled_mods()?;
    let existing = existing_target(&mods, &tl);
    let mut rep = Report::default();

    // ① 导入每个启用 mod 的原文（同一目录与工作室模式共用一条 mod 记录）。
    let mut tracked: Vec<(EnabledMod, i64, PathBuf, Vec<String>)> = Vec::new();
    for m in mods.iter().filter(|m| !m.core) {
        if opts.excluded(m) {
            rep.skipped.push((m.name.clone(), "设为不汉化".into()));
            continue;
        }
        let files = source_files(m, &sl);
        if files.is_empty() {
            rep.skipped.push((m.name.clone(), "没有英文文本".into()));
            continue;
        }
        if opts.dry_run {
            let mut seen = std::collections::HashSet::new();
            // (key, 英文)
            let keys: Vec<(String, String)> = files
                .iter()
                .filter_map(|f| parse_keyed(&rel_path(&m.root, f)))
                .flat_map(|v| {
                    v.iter()
                        .map(|(k, s, _)| (k.clone(), s.clone()))
                        .collect::<Vec<_>>()
                })
                .filter(|(k, _)| seen.insert(k.clone()))
                .collect();
            let covered = keys
                .iter()
                .filter(|(k, _)| existing.contains_key(k))
                .count();
            // 中文主要由谁提供（条数最多的那个包）。
            let mut by: HashMap<&str, usize> = HashMap::new();
            for (k, _) in &keys {
                if let Some(e) = existing.get(k) {
                    *by.entry(e.provider.as_str()).or_default() += 1;
                }
            }
            let provider = by
                .into_iter()
                .max_by_key(|(_, n)| *n)
                .map(|(p, _)| p.to_owned());
            // 库里已经有的译文（以前同步过、或工作室模式翻过）也会进汉化包。
            let mod_id = match canonical_root(&m.root) {
                Ok(root) => store.find_mod(&profile.id, &root.to_string_lossy())?,
                Err(_) => None,
            };
            let mut have = std::collections::HashSet::new();
            if let Some(id) = mod_id {
                for r in store.resources(id)? {
                    for (k, _, _) in store.exportable(r.id, &r.target_lang)? {
                        have.insert(k);
                    }
                }
            }
            let packed = keys
                .iter()
                .filter(|(k, _)| !existing.contains_key(k) && have.contains(k))
                .count();
            let missing_chars = keys
                .iter()
                .filter(|(k, _)| !existing.contains_key(k) && !have.contains(k))
                .map(|(_, s)| s.chars().count() as u64)
                .sum();
            rep.mods.push(ModPlan {
                name: m.name.clone(),
                order: m.order,
                mod_id,
                source_keys: keys.len(),
                covered,
                packed,
                missing: keys.len() - covered - packed,
                provider,
                missing_chars,
            });
            continue;
        }
        let root = canonical_root(&m.root)?;
        let found: Vec<Discovered> = files
            .iter()
            .map(|f| Discovered {
                rule: 0,
                source_rel: f.clone(),
                target_rel: f.replace(&rule.rename_from, &rule.rename_to),
            })
            .filter(|d| d.target_rel != d.source_rel)
            .collect();
        if found.is_empty() {
            rep.skipped
                .push((m.name.clone(), "原文文件名无法推导译文路径".into()));
            continue;
        }
        let r = import_found(store, profile, &root, Some(&m.name), &found)?;
        // 记录来源与指纹，维护引擎据此判断以后是否变化。
        let fp = unilang_sync::fingerprint(&root, &files)
            .with_context(|| format!("读取 {}", root.display()))?;
        let mut src = store.mod_source(r.mod_id)?.unwrap_or(ModSource {
            mod_id: r.mod_id,
            ..Default::default()
        });
        src.workshop_id = src
            .workshop_id
            .or(m.workshop_id)
            .or_else(|| crate::maintain::workshop_id_from_path(&root));
        src.appid = src.appid.or(profile.steam_appid);
        src.title = src.title.or_else(|| Some(m.name.clone()));
        if src.fingerprint.as_deref() != Some(fp.as_str()) {
            store.add_mod_version(
                r.mod_id,
                &fp,
                src.local_time_updated,
                (r.added, r.changed, r.removed),
            )?;
            src.fingerprint = Some(fp);
        }
        store.put_mod_source(&src)?;
        tracked.push((m.clone(), r.mod_id, root, files));
    }
    if opts.dry_run {
        return Ok(rep);
    }

    // ② 别的包已提供的中文：作为现成译文导入（进 TM，也就不会再拿去机翻）。
    for (_, mod_id, _, _) in &tracked {
        let resources = store.resources(*mod_id)?;
        store.with_tx(|s| -> Result<()> {
            for r in &resources {
                for u in s.units_with_translation(r.id, &r.target_lang)? {
                    let Some(e) = existing.get(&u.key) else {
                        continue;
                    };
                    // 空 Override 在游戏里显示空白：算已覆盖（不打包），
                    // 但空译文不能导入库里冒充已有译文。
                    if e.text.trim().is_empty() {
                        continue;
                    }
                    let (text, from) = (&e.text, &e.provider);
                    let status =
                        u.tr.as_ref()
                            .map_or(unilang_core::Status::NEW, |t| t.status);
                    if status.state != State::Untranslated {
                        continue;
                    }
                    let next = status.apply(Event::Import)?;
                    s.put_translation(
                        u.unit_id,
                        &r.target_lang,
                        Some(text),
                        next,
                        Some(Origin::Import),
                    )?;
                    s.log_event(EventRec {
                        unit_id: Some(u.unit_id),
                        lang: Some(&r.target_lang),
                        kind: "import_external",
                        actor: &format!("package:{from}"),
                        old_text: None,
                        new_text: Some(text),
                    })?;
                }
            }
            Ok(())
        })?;
    }
    crate::tm::harvest(store, None)?;

    // ③ TM 预翻译，④ 机翻 / 大模型。
    for (_, mod_id, _, _) in &tracked {
        rep.tm_filled += crate::tm::pretranslate(store, *mod_id)?.filled;
    }
    if !mt.is_empty() || !llm.is_empty() {
        let mut total = translate::Report::default();
        for (_, mod_id, _, _) in &tracked {
            let r = translate::translate(store, profile, *mod_id, mt, llm, &opts.translate)?;
            total.considered += r.considered;
            total.chars += r.chars;
            total.mt_filled += r.mt_filled;
            total.llm_filled += r.llm_filled;
            total.doubtful += r.doubtful;
            total.cache_hits += r.cache_hits;
            for (k, v) in r.sent {
                *total.sent.entry(k).or_insert(0) += v;
            }
            for (e, why) in r.skipped {
                if !total.skipped.iter().any(|(x, _)| *x == e) {
                    total.skipped.push((e, why));
                }
            }
            total.failed.extend(r.failed);
        }
        rep.translate = Some(total);
    }

    // ⑤ 合成汉化包：只放「没有任何包提供中文」的 key。
    let mut files: Vec<PackFile> = Vec::new();
    let mut packed_mods: Vec<(i64, String)> = Vec::new();
    for (m, mod_id, _, _) in &tracked {
        let mut plan = ModPlan {
            name: m.name.clone(),
            order: m.order,
            mod_id: Some(*mod_id),
            ..Default::default()
        };
        for r in store.resources(*mod_id)? {
            let units = store.units_with_translation(r.id, &r.target_lang)?;
            plan.source_keys += units.len();
            plan.covered += units
                .iter()
                .filter(|u| existing.contains_key(&u.key))
                .count();
            let entries: Vec<(String, String)> = store
                .exportable(r.id, &r.target_lang)?
                .into_iter()
                .filter(|(k, _, _)| !existing.contains_key(k))
                .map(|(k, t, _)| (k, t))
                .collect();
            plan.packed += entries.len();
            if entries.is_empty() {
                continue;
            }
            let out = unilang_formats::write(FormatKind::XmlKeyed, game.text_template(), &entries)
                .with_context(|| format!("生成 {} 的汉化文本", m.name))?;
            files.push(PackFile {
                rel: game.pack_text_path(m, &r.source_path),
                content: out.text,
            });
        }
        plan.missing = plan.source_keys - plan.covered - plan.packed;
        if plan.packed > 0
            && let Some(fp) = store.mod_source(*mod_id)?.and_then(|s| s.fingerprint)
        {
            packed_mods.push((*mod_id, fp));
        }
        rep.mods.push(plan);
    }

    unilang_games::guard(game)?;
    if files.is_empty() {
        rep.removed_pack = game.uninstall(&opts.backup_dir)?;
        return Ok(rep);
    }
    let text_paths: Vec<String> = files.iter().map(|f| f.rel.clone()).collect();
    files.extend(game.pack_manifest(&text_paths));
    let inst = game.install(&files, &opts.backup_dir)?;
    for (mod_id, fp) in packed_mods {
        store.set_published(mod_id, &fp, "personal-pack")?;
    }
    rep.install = Some(inst);
    Ok(rep)
}

/// 已安装的汉化包：（条数，最后修改时间 unix 秒）。没安装时为空。
pub fn pack_info(game: &dyn Game) -> Option<(usize, i64)> {
    let dir = game.pack_dir();
    if !dir.exists() {
        return None;
    }
    let (mut n, mut newest) = (0usize, 0i64);
    let mut stack = vec![dir];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).ok()?.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
                continue;
            }
            if let Ok(t) = e.metadata().and_then(|m| m.modified())
                && let Ok(s) = t.duration_since(std::time::UNIX_EPOCH)
            {
                newest = newest.max(s.as_secs() as i64);
            }
            let manifest = p
                .file_name()
                .is_some_and(|f| f.eq_ignore_ascii_case("filelist.xml"));
            if !manifest
                && p.extension().is_some_and(|x| x.eq_ignore_ascii_case("xml"))
                && let Some(v) = parse_keyed(&p)
            {
                n += v.len();
            }
        }
    }
    Some((n, newest))
}

/// 卸载个人汉化包。
pub fn remove(game: &dyn Game, backup_dir: &Path) -> Result<bool> {
    unilang_games::guard(game)?;
    Ok(game.uninstall(backup_dir)?)
}

/// 用 Steam 找到游戏目录。
pub fn locate_game(game_id: &str, steam_root: Option<&Path>) -> Result<PathBuf> {
    let Some(&(_, appid)) = unilang_games::SUPPORTED.iter().find(|(g, _)| *g == game_id) else {
        bail!("个人模式暂不支持 `{game_id}`")
    };
    let root = match steam_root {
        Some(r) => r.to_path_buf(),
        None => unilang_sync::steam::steam_root()?,
    };
    let libs = unilang_sync::steam::libraries(&root)?;
    let app = unilang_sync::steam::find_app(&libs, appid)?
        .with_context(|| format!("在 Steam 库里没找到 appid {appid}；可以用 --game-dir 指定"))?;
    Ok(app.install_dir)
}

#[cfg(test)]
#[path = "personal_tests.rs"]
mod tests;
