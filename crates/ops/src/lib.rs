//! 应用用例层：把内核（core / formats / profiles / qa / store）组合成具体操作。
//!
//! 这是架构文档「编排层」的起点。M1 的用例都属于工作室模式的基础：
//! 扫描、检查、导入、导出、状态。个人模式（M3 之后）复用同一批函数，
//! 只替换范围（Scope）与输出（Sink）。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use unilang_core::{Event, ModStatus, Origin, State, StateCounts, Status, source_hash};
use unilang_formats::{Entry, FormatKind, Parsed};
use unilang_profiles::{Discovered, Profile, Rule};
use unilang_qa::{Finding, Options as QaOptions};
use unilang_store::{EventRec, Store, StoreError};

pub mod bulk;
pub mod deliver;
pub mod edit;
pub mod env;
pub mod hub_client;
pub mod layers;
pub mod maintain;
pub mod paratranz;
pub mod personal;
pub mod reference;
pub mod routing;
pub mod terms;
pub mod tm;
pub mod translate;
pub mod versions;

const ACTOR_IMPORT: &str = "import";

fn read_text(path: &Path) -> Result<String> {
    std::fs::read_to_string(path).with_context(|| format!("读取 {}", path.display()))
}

fn parse_file(kind: FormatKind, path: &Path) -> Result<Parsed> {
    let text = read_text(path)?;
    unilang_formats::parse(kind, &text).with_context(|| format!("解析 {}", path.display()))
}

pub(crate) fn rel_path(root: &Path, rel: &str) -> PathBuf {
    rel.split('/')
        .fold(root.to_path_buf(), |p, seg| p.join(seg))
}

fn first_by_key(entries: &[Entry]) -> Vec<&Entry> {
    let mut seen = std::collections::HashSet::new();
    entries
        .iter()
        .filter(|e| seen.insert(e.key.as_str()))
        .collect()
}

// ───────────────────────────── scan ─────────────────────────────

#[derive(Debug, Clone)]
pub struct ScanItem {
    pub found: Discovered,
    pub format: FormatKind,
    pub source_entries: usize,
    /// `None` 表示译文文件不存在。
    pub target_entries: Option<usize>,
}

pub fn scan(profile: &Profile, root: &Path) -> Result<Vec<ScanItem>> {
    let mut out = Vec::new();
    for d in profile.discover(root)? {
        let rule = &profile.rules[d.rule];
        let src = parse_file(rule.format, &rel_path(root, &d.source_rel))?;
        let tpath = rel_path(root, &d.target_rel);
        let target_entries = if tpath.exists() {
            Some(parse_file(rule.format, &tpath)?.entries.len())
        } else {
            None
        };
        out.push(ScanItem {
            format: rule.format,
            source_entries: first_by_key(&src.entries).len(),
            target_entries,
            found: d,
        });
    }
    Ok(out)
}

// ───────────────────────────── check ─────────────────────────────

#[derive(Debug, Clone)]
pub struct FileFindings {
    pub target_rel: String,
    pub target_exists: bool,
    pub findings: Vec<Finding>,
}

/// 只读检查：直接比对文件，不经过数据库。可挂进 pre-commit / CI。
pub fn check(
    profile: &Profile,
    root: &Path,
    terms: Option<&unilang_termbase::Matcher>,
    opts: QaOptions,
) -> Result<Vec<FileFindings>> {
    let mut out = Vec::new();
    for d in profile.discover(root)? {
        let rule = &profile.rules[d.rule];
        let src = parse_file(rule.format, &rel_path(root, &d.source_rel))?;
        let tpath = rel_path(root, &d.target_rel);
        let exists = tpath.exists();
        let tgt = if exists {
            parse_file(rule.format, &tpath)?
        } else {
            Parsed::default()
        };
        let findings = unilang_qa::check(
            &src.entries,
            &tgt.entries,
            &tgt.duplicates,
            &profile.placeholders,
            terms,
            opts,
        );
        out.push(FileFindings {
            target_rel: d.target_rel,
            target_exists: exists,
            findings,
        });
    }
    Ok(out)
}

// ───────────────────────────── import ─────────────────────────────

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportReport {
    pub mod_id: i64,
    pub resources: usize,
    pub added: usize,
    pub changed: usize,
    pub removed: usize,
    pub restored: usize,
    /// 从已有译文文件导入的条数。
    pub imported: usize,
    /// 译文与原文完全相同、未当作译文导入的条数。
    pub same_as_source: usize,
    /// 文件中的译文与库里已锁定 / 已校对的译文不一致，保留库里的版本。
    pub conflicts: Vec<String>,
    /// 本次收进 TM 的新条目数。
    pub tm_added: usize,
    /// 有基线（mod 目录自带译文）的条目数。
    pub baseline: usize,
    /// 设置了但找不到的工作副本。
    pub working_missing: Vec<String>,
}

fn record(
    store: &Store,
    unit_id: i64,
    lang: &str,
    kind: &str,
    old: Option<&str>,
    new: Option<&str>,
) -> Result<(), StoreError> {
    store.log_event(EventRec {
        unit_id: Some(unit_id),
        lang: Some(lang),
        kind,
        actor: ACTOR_IMPORT,
        old_text: old,
        new_text: new,
    })
}

/// 让译文状态响应原文事件；没有译文行时视为全新。
fn bump(store: &Store, unit_id: i64, lang: &str, event: Event) -> Result<(), StoreError> {
    let cur = store.translation(unit_id, lang)?;
    let (text, status) = match &cur {
        Some(t) => (t.text.as_deref(), t.status),
        None => (None, Status::NEW),
    };
    if let Ok(next) = status.apply(event)
        && (next != status || cur.is_none())
    {
        store.put_translation(unit_id, lang, text, next, None)?;
    }
    Ok(())
}

/// 把一个 mod 目录导入数据库。可重复执行：第二次起按 key + 原文哈希做增量。
pub fn import(
    store: &mut Store,
    profile: &Profile,
    root: &Path,
    name: Option<&str>,
) -> Result<ImportReport> {
    let root = canonical_root(root)?;
    let found = profile.discover(&root)?;
    if found.is_empty() {
        bail!(
            "在 {} 里没有找到 `{}` 配置能识别的原文文件",
            root.display(),
            profile.id
        );
    }
    import_found(store, profile, &root, name, &found)
}

/// mod 根目录的规范形式（数据库里用它识别同一个 mod）。
pub fn canonical_root(root: &Path) -> Result<PathBuf> {
    std::fs::canonicalize(root).with_context(|| format!("找不到目录 {}", root.display()))
}

/// 导入一份明确给出的原文文件清单（个人模式按游戏自己的清单列文件，不走通配符发现）。
/// `root` 须已是 [`canonical_root`] 的结果。
pub fn import_found(
    store: &mut Store,
    profile: &Profile,
    root: &Path,
    name: Option<&str>,
    found: &[Discovered],
) -> Result<ImportReport> {
    let root = root.to_path_buf();
    let root_str = root.to_string_lossy().into_owned();
    // 已设置的工作副本：译文从那里读；mod 目录里的译文文件只作基线。
    let working: HashMap<String, String> = match store.find_mod(&profile.id, &root_str)? {
        Some(id) => store
            .resources(id)?
            .into_iter()
            .filter_map(|r| r.working_path.map(|w| (r.source_path, w)))
            .collect(),
        None => HashMap::new(),
    };
    // 先在事务外解析全部文件：解析失败时数据库不受影响。
    let mut parsed = Vec::new();
    let mut working_missing = Vec::new();
    for d in found {
        let rule = &profile.rules[d.rule];
        let src = parse_file(rule.format, &rel_path(&root, &d.source_rel))?;
        let tpath = rel_path(&root, &d.target_rel);
        let upstream = if tpath.exists() {
            Some(parse_file(rule.format, &tpath)?)
        } else {
            None
        };
        let work = match working.get(&d.source_rel) {
            Some(w) if Path::new(w).exists() => Some(parse_file(rule.format, Path::new(w))?),
            Some(w) => {
                working_missing.push(w.clone());
                None
            }
            None => None,
        };
        let has_working = working.contains_key(&d.source_rel);
        parsed.push((d, rule, src, upstream, work, has_working));
    }

    let mod_name = name
        .map(str::to_owned)
        .or_else(|| root.file_name().map(|n| n.to_string_lossy().into_owned()))
        .unwrap_or_else(|| root_str.clone());

    let mut rep = store.with_tx(|s| -> Result<ImportReport> {
        s.upsert_game(&profile.id, &profile.name)?;
        let mod_id = s.upsert_mod(&profile.id, &mod_name, &root_str)?;
        let mut rep = ImportReport {
            mod_id,
            resources: parsed.len(),
            ..Default::default()
        };
        for (d, rule, src, upstream, work, has_working) in &parsed {
            // 有工作副本时译文只从工作副本读（副本暂时找不到就不导入译文，避免把基线当成译文）。
            let tgt = if *has_working {
                work.as_ref()
            } else {
                upstream.as_ref()
            };
            import_resource(s, mod_id, d, rule, src, tgt, &mut rep)?;
            rep.baseline += refresh_baseline(s, mod_id, &d.source_rel, upstream.as_ref())?;
        }
        rep.working_missing = working_missing;
        Ok(rep)
    })?;
    // 导入的现成译文立即进 TM，供其他 mod / 个人模式复用。
    rep.tm_added = tm::harvest(store, Some(rep.mod_id))?.inserted;
    Ok(rep)
}

/// 用 mod 目录里自带的译文文件刷新基线。返回有基线的条目数。
fn refresh_baseline(
    s: &Store,
    mod_id: i64,
    source_rel: &str,
    upstream: Option<&Parsed>,
) -> Result<usize> {
    let Some(r) = s
        .resources(mod_id)?
        .into_iter()
        .find(|r| r.source_path == source_rel)
    else {
        return Ok(0);
    };
    let units = s.units(r.id)?;
    let up: HashMap<&str, &str> = upstream
        .map(|p| {
            first_by_key(&p.entries)
                .into_iter()
                .map(|e| (e.key.as_str(), e.value.as_str()))
                .collect()
        })
        .unwrap_or_default();
    let mut n = 0;
    let mut known = std::collections::HashSet::new();
    for u in &units {
        known.insert(u.key.as_str());
        match up.get(u.key.as_str()).filter(|v| !v.trim().is_empty()) {
            Some(v) => {
                s.put_baseline(u.id, v)?;
                n += 1;
            }
            None => s.clear_baseline(u.id)?,
        }
    }
    let mut orphans: Vec<(String, String)> = up
        .iter()
        .filter(|(k, _)| !known.contains(**k))
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect();
    orphans.sort();
    s.replace_orphans(r.id, &orphans)?;
    Ok(n)
}

fn import_resource(
    s: &Store,
    mod_id: i64,
    d: &Discovered,
    rule: &Rule,
    src: &Parsed,
    tgt: Option<&Parsed>,
    rep: &mut ImportReport,
) -> Result<()> {
    let lang = rule.target_lang.as_str();
    let rid = s.upsert_resource(
        mod_id,
        d.rule,
        rule.format.as_str(),
        &d.source_rel,
        &d.target_rel,
        &rule.source_lang,
        lang,
    )?;
    let existing: HashMap<String, unilang_store::UnitRow> = s
        .units(rid)?
        .into_iter()
        .map(|u| (u.key.clone(), u))
        .collect();
    let mut ids: HashMap<&str, (i64, &str)> = HashMap::new();

    for (seq, e) in first_by_key(&src.entries).into_iter().enumerate() {
        let seq = seq as i64;
        let hash = source_hash(&e.value);
        let id = match existing.get(&e.key) {
            None => {
                let id = s.insert_unit(rid, seq, &e.key, &e.value, &hash)?;
                s.put_translation(id, lang, None, Status::NEW, None)?;
                record(s, id, lang, "unit_added", None, Some(&e.value))?;
                rep.added += 1;
                id
            }
            Some(u) => {
                if u.obsolete {
                    bump(s, u.id, lang, Event::SourceRestored)?;
                    record(s, u.id, lang, "source_restored", None, Some(&e.value))?;
                    rep.restored += 1;
                }
                if u.source_hash != hash {
                    bump(s, u.id, lang, Event::SourceChanged)?;
                    record(
                        s,
                        u.id,
                        lang,
                        "source_changed",
                        Some(&u.source),
                        Some(&e.value),
                    )?;
                    rep.changed += 1;
                }
                if u.obsolete || u.source_hash != hash || u.seq != seq {
                    s.update_unit(u.id, seq, &e.value, &hash, false)?;
                }
                u.id
            }
        };
        ids.insert(e.key.as_str(), (id, e.value.as_str()));
    }

    for u in existing.values() {
        if !u.obsolete && !ids.contains_key(u.key.as_str()) {
            s.update_unit(u.id, u.seq, &u.source, &u.source_hash, true)?;
            bump(s, u.id, lang, Event::SourceRemoved)?;
            record(s, u.id, lang, "source_removed", Some(&u.source), None)?;
            rep.removed += 1;
        }
    }

    let Some(tgt) = tgt else { return Ok(()) };
    for t in first_by_key(&tgt.entries) {
        let Some(&(id, source)) = ids.get(t.key.as_str()) else {
            continue;
        };
        if t.value.trim().is_empty() {
            continue;
        }
        if t.value == source && source.chars().any(|c| c.is_ascii_alphabetic()) {
            rep.same_as_source += 1;
            continue;
        }
        let cur = s.translation(id, lang)?;
        let (old, status) = match &cur {
            Some(c) => (c.text.as_deref(), c.status),
            None => (None, Status::NEW),
        };
        if old == Some(t.value.as_str()) {
            continue;
        }
        match status.apply(Event::Import) {
            Ok(next) => {
                s.put_translation(id, lang, Some(&t.value), next, Some(Origin::Import))?;
                record(s, id, lang, "import", old, Some(&t.value))?;
                rep.imported += 1;
            }
            Err(_) => rep.conflicts.push(format!("{}:{}", d.target_rel, t.key)),
        }
    }
    Ok(())
}

// ───────────────────────────── export ─────────────────────────────

#[derive(Debug, Clone)]
pub struct ExportFile {
    pub path: PathBuf,
    pub created: bool,
    pub updated: usize,
    pub inserted: usize,
    pub written: bool,
    pub note: Option<String>,
}

/// 把库里的译文写回译文文件。
///
/// `out_root` 为 `None` 时原地写回 mod 目录；否则写到 `out_root` 下的同名相对路径，
/// 并以 mod 目录里已有的译文文件为底稿（不修改 mod 目录）。
pub fn export(
    store: &Store,
    profile: &Profile,
    mod_id: i64,
    out_root: Option<&Path>,
) -> Result<Vec<ExportFile>> {
    let m = store
        .get_mod(mod_id)?
        .with_context(|| format!("没有 id 为 {mod_id} 的 mod"))?;
    if m.game_id != profile.id {
        bail!("mod {mod_id} 属于 `{}`，不是 `{}`", m.game_id, profile.id);
    }
    let mod_root = PathBuf::from(&m.root);
    let mut out = Vec::new();
    for r in store.resources(mod_id)? {
        let rule = profile
            .rules
            .get(r.rule)
            .with_context(|| format!("游戏配置 `{}` 已没有第 {} 条资源规则", profile.id, r.rule))?;
        // 有工作副本就以它为底稿、原地写回它；mod 目录里的文件不动。
        let base_path = match &r.working_path {
            Some(w) => PathBuf::from(w),
            None => rel_path(&mod_root, &r.target_path),
        };
        let dest = match out_root {
            Some(o) => rel_path(o, &r.target_path),
            None => base_path.clone(),
        };
        let exists = base_path.exists();
        let base = if exists {
            read_text(&base_path)?
        } else {
            rule.template()
                .with_context(|| format!("{} 不存在，且配置没有提供模板", r.target_path))?
                .to_owned()
        };
        let updates: Vec<(String, String)> = store
            .exportable(r.id, &r.target_lang)?
            .into_iter()
            .map(|(k, t, _)| (k, t))
            .collect();
        let res = unilang_formats::write(rule.format, &base, &updates)
            .with_context(|| format!("写入 {}", r.target_path))?;
        let must_write = res.changed() || !exists || out_root.is_some();
        if must_write && !updates.is_empty() {
            if let Some(dir) = dest.parent() {
                std::fs::create_dir_all(dir).with_context(|| format!("创建 {}", dir.display()))?;
            }
            std::fs::write(&dest, &res.text).with_context(|| format!("写入 {}", dest.display()))?;
        }
        out.push(ExportFile {
            created: !exists && !updates.is_empty(),
            note: (!exists && !updates.is_empty())
                .then(|| rule.on_create_note.clone())
                .flatten(),
            written: must_write && !updates.is_empty(),
            updated: res.updated,
            inserted: res.inserted,
            path: dest,
        });
    }
    Ok(out)
}

// ───────────────────────────── status ─────────────────────────────

#[derive(Debug, Clone)]
pub struct ModSummary {
    pub id: i64,
    pub game_id: String,
    pub name: String,
    pub root: String,
    pub counts: StateCounts,
    pub status: ModStatus,
}

/// 维护引擎记录的信号 → mod 级状态的输入。
pub fn signals(store: &Store, mod_id: i64) -> Result<unilang_core::Signals> {
    let src = store.mod_source(mod_id)?;
    let published = store.published_fingerprint(mod_id)?;
    Ok(unilang_core::Signals {
        pending_update: src.as_ref().is_some_and(|s| s.remote_newer()),
        published_current: matches!((&published, src.as_ref().and_then(|s| s.fingerprint.as_ref())), (Some(p), Some(f)) if p == f),
        remote_missing: src.as_ref().is_some_and(|s| s.remote_missing),
    })
}

pub fn status(store: &Store) -> Result<Vec<ModSummary>> {
    let mut out = Vec::new();
    for m in store.mods()? {
        let counts = store.counts(m.id)?;
        out.push(ModSummary {
            status: ModStatus::derive(&counts, signals(store, m.id)?),
            id: m.id,
            game_id: m.game_id,
            name: m.name,
            root: m.root,
            counts,
        });
    }
    Ok(out)
}

/// 便于 CLI 展示的单状态计数。
pub fn count_of(c: &StateCounts, s: State) -> u64 {
    match s {
        State::Untranslated => c.untranslated,
        State::Draft => c.draft,
        State::Translated => c.translated,
        State::Reviewed => c.reviewed,
        State::Final => c.final_,
        State::NeedsReview => c.needs_review,
        State::Obsolete => c.obsolete,
    }
}

#[cfg(test)]
mod tests;
