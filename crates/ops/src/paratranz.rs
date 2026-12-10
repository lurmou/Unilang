//! ParaTranz 的 JSON 文件：`[{"key","original","translation","stage","context"}]`。
//!
//! - 导出：每个原文文件一份 JSON，路径和原文文件一致（扩展名换成 `.json`），可以直接上传；
//! - 导入：按 key 对回条目，原文对不上的跳过（说明 ParaTranz 上的是旧原文）。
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

#[derive(Debug, Clone, Default)]
pub struct ExportReport {
    pub files: Vec<(PathBuf, usize)>,
}

/// 把一个 mod 导出成 ParaTranz 文件，写到 `out` 目录下。
pub fn export(store: &Store, mod_id: i64, out: &Path) -> Result<ExportReport> {
    let mut rep = ExportReport::default();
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
        let path = file_name(&r.source_path)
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

/// 从 ParaTranz 导出的 JSON 导入译文。
pub fn import(store: &mut Store, reg: &Registry, mod_id: i64, path: &Path) -> Result<ImportReport> {
    // key → (条目 id, 原文, 现在的译文)
    let mut units = std::collections::HashMap::new();
    for r in store.resources(mod_id)? {
        for u in store.units_with_translation(r.id, &r.target_lang)? {
            let text = u.tr.and_then(|t| t.text);
            units
                .entry(u.key)
                .or_insert((u.unit_id, u.source, text, r.target_lang.clone()));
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
    for f in &files {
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
            let Some((id, source, cur, lang)) = units.get(key) else {
                rep.unknown += 1;
                continue;
            };
            if let Some(orig) = it["original"].as_str()
                && orig != source
            {
                rep.stale += 1;
                continue;
            }
            store.undo_snapshot(batch, *id, lang)?;
            let mut changed = false;
            if cur.as_deref() != Some(tr) {
                match edit::set_text(store, reg, *id, tr, "paratranz") {
                    Ok(_) => {
                        rep.updated += 1;
                        changed = true;
                    }
                    Err(e) => {
                        store.undo_discard(batch, *id)?;
                        rep.failed.push((key.to_owned(), format!("{e:#}")));
                        continue;
                    }
                }
            }
            let r = match stage {
                2 => edit::set_doubt(store, *id, true, "paratranz").map(|_| true),
                3 | 5 | 9 => match edit::review(store, *id, "paratranz") {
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
            if !changed {
                store.undo_discard(batch, *id)?;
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
}
