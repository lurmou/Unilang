//! ParaTranz 的 JSON 文件：`[{"key","original","translation","stage","context"}]`。
//!
//! - 导出：每个原文文件一份 JSON，路径和原文文件一致（扩展名换成 `.json`），可以直接上传；
//!   两个原文文件换完扩展名重名时（如 `English.xml` 与 `English.ini`），后者保留全名
//!   （`English.ini.json`），不互相覆盖。
//! - 导入：key 只在单个资源文件内唯一（库里是 `(resource_id, key)` 唯一），同一 mod
//!   多个文件可以有同名 key，所以对回条目时先用 JSON 文件的相对路径认文件、再用
//!   `original` 消歧；仍分不清的记为失败跳过，不写到任意一个同名条目上。
//!   原文对不上的跳过（说明 ParaTranz 上的是旧原文）。
//!   写入走单条编辑的路径（人工修改、加锁），整次导入是一个撤销批次。
//!
//! stage：0 未翻译，1 已翻译，2 有疑问，3 已检查，5 已审核，9 锁定，-1 隐藏。

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use unilang_core::State;
use unilang_profiles::Registry;
use unilang_store::Store;

use crate::edit;

fn stage_of(state: State, doubt: bool, has_text: bool) -> i64 {
    if !has_text {
        return 0;
    }
    if doubt || state == State::NeedsReview {
        return 2;
    }
    match state {
        State::Reviewed => 3,
        State::Final => 5,
        _ => 1,
    }
}

/// 原文路径 → ParaTranz 文件路径（同一目录结构，`.json` 结尾）。
pub fn file_name(source_path: &str) -> String {
    let p = source_path.replace('\\', "/");
    let (dir, name) = p.rsplit_once('/').map_or(("", p.as_str()), |(d, n)| (d, n));
    let stem = match name.rsplit_once('.') {
        Some((s, _)) if !s.is_empty() => s,
        _ => name,
    };
    if dir.is_empty() {
        format!("{stem}.json")
    } else {
        format!("{dir}/{stem}.json")
    }
}

/// 一个原文文件在 ParaTranz 侧可能叫的两个名字：换扩展名的主名（正常导出名）
/// 与全名加 `.json`（导出重名时的消歧名）。导入认文件时两个都认。
fn pt_names(source_path: &str) -> [String; 2] {
    let p = source_path.replace('\\', "/");
    [file_name(source_path), format!("{p}.json")]
}

/// 给导出文件挑一个没被用过的相对路径：先主名，重名（大小写不敏感，
/// Windows 文件系统上 `English.json` 与 `english.json` 是同一个文件）
/// 退到全名加 `.json`，再重名加序号。
fn unique_pt_path(used: &mut std::collections::HashSet<String>, source_path: &str) -> String {
    let [main, full] = pt_names(source_path);
    for cand in [main, full] {
        if used.insert(cand.to_lowercase()) {
            return cand;
        }
    }
    let [main, _] = pt_names(source_path);
    let stem = main.strip_suffix(".json").unwrap_or(&main);
    for n in 2.. {
        let cand = format!("{stem} ({n}).json");
        if used.insert(cand.to_lowercase()) {
            return cand;
        }
    }
    unreachable!()
}

/// 导出相对路径的规范化：按 `/` 与 `\\` 切段，丢掉空段与 `.`/`..`
/// （段尾的点与空格先剥掉后 `..` 自然成空段），每段再剥掉尾随的
/// 点与空格——Windows 创建文件/目录时会剥掉段尾的 ASCII 点与空格，
/// `Texts.` 与 `Texts` 在磁盘上是同一个目录。规范化必须在挑唯一名
/// 之前做：先挑名再过滤，`Texts/./English.xml` 与 `Texts/English.xml`
/// 挑到的是两个不同的名字，过滤后却落到同一个文件上互相覆盖。
fn sanitize_rel(source_path: &str) -> String {
    let segs: Vec<&str> = source_path
        .split(['/', '\\'])
        .map(|s| s.trim_end_matches(['.', ' ']))
        .filter(|s| !s.is_empty())
        .collect();
    if segs.is_empty() {
        "unnamed".to_owned()
    } else {
        segs.join("/")
    }
}

#[derive(Debug, Clone, Default)]
pub struct ExportReport {
    pub files: Vec<(PathBuf, usize)>,
}

/// 把一个 mod 导出成 ParaTranz 文件，写到 `out` 目录下。
pub fn export(store: &Store, mod_id: i64, out: &Path) -> Result<ExportReport> {
    let mut rep = ExportReport::default();
    let mut used = std::collections::HashSet::new();
    for r in store.resources(mod_id)? {
        let mut items = Vec::new();
        for u in store.units_with_translation(r.id, &r.target_lang)? {
            let (text, state, doubt) = match &u.tr {
                Some(t) => (t.text.clone(), t.status.state, t.status.doubt),
                None => (None, State::Untranslated, false),
            };
            let has = text.as_deref().is_some_and(|t| !t.trim().is_empty());
            items.push(json!({
                "key": u.key,
                "original": u.source,
                "translation": if has { text.unwrap_or_default() } else { String::new() },
                "stage": stage_of(state, doubt, has),
                "context": "",
            }));
        }
        if items.is_empty() {
            continue;
        }
        // source_path 来自 mod 结构，先规范化再挑唯一名（见 sanitize_rel）：
        // `..` 之类片段不能让导出写到 out 外面，异写法也不能互相覆盖。
        let path = unique_pt_path(&mut used, &sanitize_rel(&r.source_path))
            .split('/')
            .fold(out.to_path_buf(), |a, s| a.join(s));
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("创建 {}", dir.display()))?;
        }
        let n = items.len();
        let text = serde_json::to_string_pretty(&Value::Array(items)).context("序列化")?;
        std::fs::write(&path, text).with_context(|| format!("写入 {}", path.display()))?;
        rep.files.push((path, n));
    }
    Ok(rep)
}

#[derive(Debug, Clone, Default)]
pub struct ImportReport {
    pub files: usize,
    pub updated: usize,
    pub reviewed: usize,
    pub unchanged: usize,
    /// 这个 mod 里没有的 key。
    pub unknown: usize,
    /// 原文和库里的不一样（ParaTranz 上是旧原文），没导入。
    pub stale: usize,
    /// (key, 原因)
    pub failed: Vec<(String, String)>,
    pub batch: Option<i64>,
}

/// 列出要导入的文件：给的是文件就只读它，是目录就读里面所有 `.json`。
fn collect(path: &Path) -> Result<Vec<PathBuf>> {
    if path.is_file() {
        return Ok(vec![path.to_path_buf()]);
    }
    if !path.is_dir() {
        bail!("找不到 {}", path.display());
    }
    let mut out = Vec::new();
    let mut stack = vec![path.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).with_context(|| format!("读取 {}", d.display()))? {
            let p = e?.path();
            if p.is_dir() {
                stack.push(p);
            } else if p
                .extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("json"))
            {
                out.push(p);
            }
        }
    }
    out.sort();
    Ok(out)
}

/// 导入时一个候选条目：同 key 可以有多个（不同资源文件），靠文件路径与原文消歧。
struct Cand {
    id: i64,
    source: String,
    cur: Option<String>,
    lang: String,
    pt_names: [String; 2],
}

/// 从 ParaTranz 导出的 JSON 导入译文。
pub fn import(store: &mut Store, reg: &Registry, mod_id: i64, path: &Path) -> Result<ImportReport> {
    // key → 候选条目（每个资源文件一条）
    let mut units: std::collections::HashMap<String, Vec<Cand>> = std::collections::HashMap::new();
    for r in store.resources(mod_id)? {
        for u in store.units_with_translation(r.id, &r.target_lang)? {
            units.entry(u.key).or_default().push(Cand {
                id: u.unit_id,
                source: u.source,
                cur: u.tr.and_then(|t| t.text),
                lang: r.target_lang.clone(),
                pt_names: pt_names(&r.source_path),
            });
        }
    }
    let files = collect(path)?;
    if files.is_empty() {
        bail!("{} 里没有 .json 文件", path.display());
    }
    let mut rep = ImportReport {
        files: files.len(),
        ..Default::default()
    };
    let batch = store.undo_begin(mod_id, "从 ParaTranz 导入")?;
    // 本次导入已经改过的条目：重复条目不能把它们的 undo 快照删掉。
    let mut touched = std::collections::HashSet::new();
    for f in &files {
        // JSON 文件相对导入目录的路径，用来认它对应哪个资源文件；
        // 单文件导入只有文件名，认不出目录时靠原文消歧。
        let rel = if path.is_dir() {
            f.strip_prefix(path).unwrap_or(f)
        } else {
            Path::new(f.file_name().unwrap_or_default())
        }
        .to_string_lossy()
        .replace('\\', "/")
        .to_lowercase();
        let text = std::fs::read_to_string(f).with_context(|| format!("读取 {}", f.display()))?;
        let v: Value = serde_json::from_str(text.trim_start_matches('\u{feff}'))
            .with_context(|| format!("{} 不是有效的 JSON", f.display()))?;
        let arr = v
            .as_array()
            .with_context(|| format!("{} 不是 ParaTranz 格式（应为数组）", f.display()))?;
        for it in arr {
            let (Some(key), Some(tr)) = (it["key"].as_str(), it["translation"].as_str()) else {
                continue;
            };
            let stage = it["stage"].as_i64().unwrap_or(1);
            if tr.trim().is_empty() || stage <= 0 {
                continue;
            }
            let Some(cands) = units.get_mut(key) else {
                rep.unknown += 1;
                continue;
            };
            let orig = it["original"].as_str();
            // 先按文件路径缩小范围（路径对不上任何候选时不缩小，兼容改名/平铺导入），
            // 再按原文过滤；剩多个就是真分不清，记失败而不是写到任意一个。
            let by_path: Vec<usize> = (0..cands.len())
                .filter(|&i| {
                    cands[i]
                        .pt_names
                        .iter()
                        .any(|n| n.to_lowercase() == rel)
                })
                .collect();
            let pool: Vec<usize> = if by_path.is_empty() {
                (0..cands.len()).collect()
            } else {
                by_path
            };
            let matched: Vec<usize> = match orig {
                Some(o) => pool
                    .into_iter()
                    .filter(|&i| cands[i].source == o)
                    .collect(),
                None => pool,
            };
            let idx = match matched.len() {
                1 => matched[0],
                0 => {
                    rep.stale += 1;
                    continue;
                }
                _ => {
                    rep.failed.push((
                        key.to_owned(),
                        format!(
                            "多个资源文件有相同 key{}，无法确定译文属于哪个文件；请保留导出时的目录结构再导入",
                            if orig.is_some() { "且原文相同" } else { "" }
                        ),
                    ));
                    continue;
                }
            };
            let (id, lang) = (cands[idx].id, cands[idx].lang.clone());
            store.undo_snapshot(batch, id, &lang)?;
            let mut changed = false;
            if cands[idx].cur.as_deref() != Some(tr) {
                match edit::set_text(store, reg, id, tr, "paratranz") {
                    Ok(_) => {
                        rep.updated += 1;
                        changed = true;
                        // 同一条目在本次导入里再出现时按新译文比较，不重复写/重复计数。
                        cands[idx].cur = Some(tr.to_owned());
                    }
                    Err(e) => {
                        if !touched.contains(&id) {
                            store.undo_discard(batch, id)?;
                        }
                        rep.failed.push((key.to_owned(), format!("{e:#}")));
                        continue;
                    }
                }
            }
            let r = match stage {
                2 => edit::set_doubt(store, id, true, "paratranz").map(|_| true),
                3 | 5 | 9 => match edit::review(store, id, "paratranz") {
                    Ok(_) => {
                        rep.reviewed += 1;
                        Ok(true)
                    }
                    // 已经是校对 / 定稿：不算错。
                    Err(_) => Ok(false),
                },
                _ => Ok(false),
            };
            match r {
                Ok(c) => changed |= c,
                Err(e) => rep.failed.push((key.to_owned(), format!("{e:#}"))),
            }
            if changed {
                touched.insert(id);
            } else {
                if !touched.contains(&id) {
                    store.undo_discard(batch, id)?;
                }
                rep.unchanged += 1;
            }
        }
    }
    rep.batch = (rep.updated + rep.reviewed > 0).then_some(batch);
    Ok(rep)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn setup() -> (tempfile::TempDir, Store, Registry, i64) {
        let d = tempfile::tempdir().unwrap();
        let m = d.path().join("M/Texts");
        std::fs::create_dir_all(&m).unwrap();
        std::fs::write(
            m.join("English.xml"),
            "<infotexts language=\"English\"><a>Suit</a><b>Old suit</b><c>Bed</c></infotexts>",
        )
        .unwrap();
        std::fs::write(
            m.join("ChineseSimplified.xml"),
            "<infotexts language=\"Simplified Chinese\"><a>潜水服</a></infotexts>",
        )
        .unwrap();
        let reg = Registry::builtin().unwrap();
        let mut s = Store::open_in_memory().unwrap();
        let id = crate::import(
            &mut s,
            reg.get("barotrauma").unwrap(),
            &d.path().join("M"),
            None,
        )
        .unwrap()
        .mod_id;
        (d, s, reg, id)
    }

    #[test]
    fn file_names() {
        assert_eq!(file_name("Texts/English.xml"), "Texts/English.json");
        assert_eq!(file_name("Texts\\a.b\\English"), "Texts/a.b/English.json");
    }

    #[test]
    fn export_then_import_round_trip() {
        let (d, mut s, reg, m) = setup();
        let out = d.path().join("pt");
        let rep = export(&s, m, &out).unwrap();
        assert_eq!(rep.files.len(), 1);
        let v: Value =
            serde_json::from_str(&std::fs::read_to_string(&rep.files[0].0).unwrap()).unwrap();
        assert_eq!(v[0]["key"], "a");
        assert_eq!(v[0]["translation"], "潜水服");
        assert_eq!(v[0]["stage"], 1);
        assert_eq!(v[1]["stage"], 0);

        // 在 ParaTranz 上：b 翻了并审核，c 的原文是旧的，x 不存在，a 没动。
        let edited = json!([
            { "key": "a", "original": "Suit", "translation": "潜水服", "stage": 1 },
            { "key": "b", "original": "Old suit", "translation": "旧潜水服", "stage": 5 },
            { "key": "c", "original": "Old bed", "translation": "旧床", "stage": 1 },
            { "key": "x", "original": "X", "translation": "叉", "stage": 1 },
        ]);
        std::fs::write(&rep.files[0].0, edited.to_string()).unwrap();
        let r = import(&mut s, &reg, m, &out).unwrap();
        assert_eq!(
            (r.updated, r.reviewed, r.unchanged, r.stale, r.unknown),
            (1, 1, 1, 1, 1),
            "{r:?}"
        );
        assert_eq!(s.counts(m).unwrap().reviewed, 1);
        assert_eq!(s.undo_apply(r.batch.unwrap(), "t").unwrap(), 1);
        assert_eq!(s.counts(m).unwrap().untranslated, 2);
    }

    /// 两个资源文件都有 key `name`，原文分别为 a_src / b_src。
    fn setup_two_files(a_src: &str, b_src: &str) -> (tempfile::TempDir, Store, Registry, i64) {
        let d = tempfile::tempdir().unwrap();
        for (dir, src) in [("A", a_src), ("B", b_src)] {
            let p = d.path().join(format!("M/Texts/{dir}"));
            std::fs::create_dir_all(&p).unwrap();
            std::fs::write(
                p.join("English.xml"),
                format!("<infotexts language=\"English\"><name>{src}</name></infotexts>"),
            )
            .unwrap();
        }
        let reg = Registry::builtin().unwrap();
        let mut s = Store::open_in_memory().unwrap();
        let id = crate::import(
            &mut s,
            reg.get("barotrauma").unwrap(),
            &d.path().join("M"),
            None,
        )
        .unwrap()
        .mod_id;
        assert_eq!(s.resources(id).unwrap().len(), 2);
        (d, s, reg, id)
    }

    fn text_of(s: &Store, m: i64, source_path: &str, key: &str) -> Option<String> {
        let r = s
            .resources(m)
            .unwrap()
            .into_iter()
            .find(|r| r.source_path.replace('\\', "/").ends_with(source_path))
            .unwrap();
        s.units_with_translation(r.id, &r.target_lang)
            .unwrap()
            .into_iter()
            .find(|u| u.key == key)
            .unwrap()
            .tr
            .and_then(|t| t.text)
    }

    #[test]
    fn import_same_key_different_originals() {
        // 按目录结构导入：靠文件路径认文件，第二个文件的译文不再被误判 stale。
        let (d, mut s, reg, m) = setup_two_files("Suit", "Helmet");
        let out = d.path().join("pt");
        let rep = export(&s, m, &out).unwrap();
        assert_eq!(rep.files.len(), 2);
        let mut files: Vec<PathBuf> = rep.files.iter().map(|(p, _)| p.clone()).collect();
        files.sort();
        for (f, orig, tr) in [
            (&files[0], "Suit", "潜水服"),
            (&files[1], "Helmet", "头盔"),
        ] {
            let v = json!([{ "key": "name", "original": orig, "translation": tr, "stage": 1 }]);
            std::fs::write(f, v.to_string()).unwrap();
        }
        let r = import(&mut s, &reg, m, &out).unwrap();
        assert_eq!((r.updated, r.stale, r.failed.len()), (2, 0, 0), "{r:?}");
        assert_eq!(
            text_of(&s, m, "Texts/A/English.xml", "name").as_deref(),
            Some("潜水服")
        );
        assert_eq!(
            text_of(&s, m, "Texts/B/English.xml", "name").as_deref(),
            Some("头盔")
        );

        // 平铺单文件导入：路径认不出，靠 original 消歧，同样各回各家。
        let (d, mut s, reg, m) = setup_two_files("Suit", "Helmet");
        let f = d.path().join("flat.json");
        let v = json!([
            { "key": "name", "original": "Helmet", "translation": "头盔", "stage": 1 },
            { "key": "name", "original": "Suit", "translation": "潜水服", "stage": 1 },
        ]);
        std::fs::write(&f, v.to_string()).unwrap();
        let r = import(&mut s, &reg, m, &f).unwrap();
        assert_eq!((r.updated, r.stale, r.failed.len()), (2, 0, 0), "{r:?}");
        assert_eq!(
            text_of(&s, m, "Texts/A/English.xml", "name").as_deref(),
            Some("潜水服")
        );
        assert_eq!(
            text_of(&s, m, "Texts/B/English.xml", "name").as_deref(),
            Some("头盔")
        );
    }

    #[test]
    fn import_same_key_same_original_needs_path() {
        // key 与原文都相同、又没有目录结构：分不清就记失败，不写到任意一个。
        let (d, mut s, reg, m) = setup_two_files("Suit", "Suit");
        let f = d.path().join("flat.json");
        let v = json!([{ "key": "name", "original": "Suit", "translation": "潜水服", "stage": 1 }]);
        std::fs::write(&f, v.to_string()).unwrap();
        let r = import(&mut s, &reg, m, &f).unwrap();
        assert_eq!((r.updated, r.failed.len()), (0, 1), "{r:?}");
        assert_eq!(text_of(&s, m, "Texts/A/English.xml", "name"), None);
        assert_eq!(text_of(&s, m, "Texts/B/English.xml", "name"), None);

        // 保留目录结构则两个文件各写各的（译文还可以不同）。
        let out = d.path().join("pt");
        let rep = export(&s, m, &out).unwrap();
        let mut files: Vec<PathBuf> = rep.files.iter().map(|(p, _)| p.clone()).collect();
        files.sort();
        for (f, tr) in [(&files[0], "潜水服"), (&files[1], "潜水衣")] {
            let v =
                json!([{ "key": "name", "original": "Suit", "translation": tr, "stage": 1 }]);
            std::fs::write(f, v.to_string()).unwrap();
        }
        let r = import(&mut s, &reg, m, &out).unwrap();
        assert_eq!((r.updated, r.failed.len()), (2, 0), "{r:?}");
        assert_eq!(
            text_of(&s, m, "Texts/A/English.xml", "name").as_deref(),
            Some("潜水服")
        );
        assert_eq!(
            text_of(&s, m, "Texts/B/English.xml", "name").as_deref(),
            Some("潜水衣")
        );
    }

    #[test]
    fn import_duplicate_entries_count_once_and_keep_undo() {
        let (d, mut s, reg, m) = setup();
        let f = d.path().join("dup.json");
        let v = json!([
            { "key": "b", "original": "Old suit", "translation": "旧潜水服", "stage": 1 },
            { "key": "b", "original": "Old suit", "translation": "旧潜水服", "stage": 1 },
        ]);
        std::fs::write(&f, v.to_string()).unwrap();
        let r = import(&mut s, &reg, m, &f).unwrap();
        assert_eq!((r.updated, r.unchanged), (1, 1), "{r:?}");
        assert_eq!(s.undo_apply(r.batch.unwrap(), "t").unwrap(), 1);
        assert_eq!(s.counts(m).unwrap().untranslated, 2);

        // 先 review 改了状态、随后重复条目同文：undo 快照不能被重复条目删掉。
        let (d, mut s, reg, m) = setup();
        let f = d.path().join("dup2.json");
        let v = json!([
            { "key": "a", "original": "Suit", "translation": "潜水服", "stage": 3 },
            { "key": "a", "original": "Suit", "translation": "潜水服", "stage": 1 },
        ]);
        std::fs::write(&f, v.to_string()).unwrap();
        let r = import(&mut s, &reg, m, &f).unwrap();
        assert_eq!(r.reviewed, 1, "{r:?}");
        assert_eq!(s.counts(m).unwrap().reviewed, 1);
        assert_eq!(s.undo_apply(r.batch.unwrap(), "t").unwrap(), 1);
        assert_eq!(s.counts(m).unwrap().reviewed, 0);
    }

    #[test]
    fn export_same_stem_different_ext_does_not_overwrite() {
        let d = tempfile::tempdir().unwrap();
        let s = Store::open_in_memory().unwrap();
        s.upsert_game("g", "G").unwrap();
        let m = s.upsert_mod("g", "M", "root").unwrap();
        for (path, key, src) in [
            ("Texts/English.xml", "a", "Suit"),
            ("Texts/English.ini", "b", "Helmet"),
            ("Texts/english.XML", "c", "Bed"),
        ] {
            let r = s
                .upsert_resource(m, 0, "xml", path, path, "en", "zh-Hans")
                .unwrap();
            s.insert_unit(r, 0, key, src, "h").unwrap();
        }
        let out = d.path().join("pt");
        let rep = export(&s, m, &out).unwrap();
        assert_eq!(rep.files.len(), 3);
        let mut names: Vec<String> = rep
            .files
            .iter()
            .map(|(p, _)| {
                p.strip_prefix(&out)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "Texts/English.json",
                "Texts/English.xml.json",
                "Texts/english (2).json"
            ]
        );
        // 三份内容都在，没有被覆盖掉的。
        let mut keys = Vec::new();
        for (p, _) in &rep.files {
            let v: Value =
                serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap();
            keys.push(v[0]["key"].as_str().unwrap().to_owned());
        }
        keys.sort();
        assert_eq!(keys, ["a", "b", "c"]);
    }

    #[test]
    fn export_odd_path_spellings_do_not_overwrite() {
        // 修复前：唯一名在未规范化的 source_path 上挑，`./`、`//` 等异写法
        // 挑到不同名字、过滤后却落到同一文件，后写覆盖先写；
        // `Texts.` 在 Windows 上与 `Texts` 是同一目录，同样覆盖。
        let d = tempfile::tempdir().unwrap();
        let s = Store::open_in_memory().unwrap();
        s.upsert_game("g", "G").unwrap();
        let m = s.upsert_mod("g", "M", "root").unwrap();
        for (path, key, src) in [
            ("Texts/English.xml", "a", "Suit"),
            ("Texts/./English.xml", "b", "Helmet"),
            ("Texts//English.xml", "c", "Bed"),
            ("Texts./English.xml", "d", "Door"),
            ("Texts/sub/../English.xml", "e", "Lamp"),
            // 健康对照：正常路径的导出名不变。
            ("Texts/French.xml", "f", "Chaise"),
        ] {
            let r = s
                .upsert_resource(m, 0, "xml", path, path, "en", "zh-Hans")
                .unwrap();
            s.insert_unit(r, 0, key, src, "h").unwrap();
        }
        let out = d.path().join("pt");
        let rep = export(&s, m, &out).unwrap();
        assert_eq!(rep.files.len(), 6);
        let mut names: Vec<String> = rep
            .files
            .iter()
            .map(|(p, _)| {
                p.strip_prefix(&out)
                    .unwrap()
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "Texts/English (2).json",
                "Texts/English (3).json",
                "Texts/English.json",
                "Texts/English.xml.json",
                "Texts/French.json",
                "Texts/sub/English.json",
            ]
        );
        // 六份内容都在，没有被覆盖掉的。
        let mut keys = Vec::new();
        for (p, _) in &rep.files {
            let v: Value =
                serde_json::from_str(&std::fs::read_to_string(p).unwrap()).unwrap();
            keys.push(v[0]["key"].as_str().unwrap().to_owned());
        }
        keys.sort();
        assert_eq!(keys, ["a", "b", "c", "d", "e", "f"]);
    }
}
