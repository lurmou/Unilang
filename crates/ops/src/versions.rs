//! 多版本译文：一个「当前」（能改、导出用），加上任意个只读的参考版本。
//!
//! 参考版本有三种来源：
//! - `base`：mod 自带的译文（基线），每次导入时从 mod 目录刷新；
//! - `d:last`：上次「导出给作者」时的快照；
//! - `v:<id>`：导入的文件或文件夹（别人的汉化、旧稿），以及「设为当前」前自动存下的我的译文。
//!
//! 参考版本只用来对照、挑词；「设为当前」把它的内容作为人工修改写进当前译文（可整批撤销）。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use unilang_core::{State, Status};
use unilang_formats::FormatKind;
use unilang_profiles::Registry;
use unilang_store::{Store, VersionRow};

use crate::edit;
use crate::layers::{Diff, diff};

/// 一个参考版本的引用。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Ref {
    Base,
    LastDelivery,
    Version(i64),
}

impl Ref {
    pub fn parse(s: &str) -> Option<Ref> {
        match s {
            "base" => Some(Ref::Base),
            "d:last" => Some(Ref::LastDelivery),
            _ => s
                .strip_prefix("v:")
                .and_then(|n| n.parse().ok())
                .map(Ref::Version),
        }
    }

    pub fn as_string(&self) -> String {
        match self {
            Ref::Base => "base".into(),
            Ref::LastDelivery => "d:last".into(),
            Ref::Version(id) => format!("v:{id}"),
        }
    }
}

/// 一个版本的全部译文：unit_id → 文本。`Version` 必须属于 `mod_id`。
pub fn texts(store: &Store, mod_id: i64, r: &Ref) -> Result<HashMap<i64, String>> {
    Ok(match r {
        Ref::Base => store.mod_baselines(mod_id)?,
        Ref::LastDelivery => store
            .last_delivery(mod_id)?
            .map(|d| {
                d.units
                    .into_iter()
                    .filter_map(|u| u.text.map(|t| (u.unit_id, t)))
                    .collect()
            })
            .unwrap_or_default(),
        Ref::Version(id) => {
            let v = store
                .version(*id)?
                .filter(|v| v.mod_id == mod_id)
                .with_context(|| format!("这个 mod 没有版本 #{id}"))?;
            store.version_texts(v.id)?
        }
    })
}

// ───────────────────────────── 从文件读一个版本 ─────────────────────────────

#[derive(Debug, Clone, Default)]
pub struct Read {
    /// unit_id → 译文。
    pub texts: HashMap<i64, String>,
    /// 读到的条目数（去掉空的）。
    pub recognized: usize,
    /// 这个 mod 里没有的 key。
    pub unknown: usize,
    /// 读了哪些文件。
    pub files: Vec<PathBuf>,
    pub fingerprint: String,
}

/// 来源文件的大小 + 修改时间，用来判断「文件变了」。
/// 修改时间取纳秒：只取秒时，同大小文件在同一秒内改写（脚本批量
/// 生成、解压后立刻修改）指纹不变，stale 判断会漏报。
pub fn fingerprint(files: &[PathBuf]) -> String {
    let mut parts: Vec<String> = files
        .iter()
        .filter_map(|p| {
            let m = std::fs::metadata(p).ok()?;
            let t = m
                .modified()
                .ok()?
                .duration_since(std::time::UNIX_EPOCH)
                .ok()?
                .as_nanos();
            // 路径先规范化再进指纹：导入时传的是用户给的路径（可能带
            // 符号链接、`.` 或相对段），stale 判断用的是库里存的规范化
            // source_path，两边路径串不同会让刚导入就误报过期。
            let shown = std::fs::canonicalize(p).unwrap_or_else(|_| p.clone());
            Some(format!("{}:{}:{}", shown.display(), m.len(), t))
        })
        .collect();
    parts.sort();
    unilang_core::source_hash(&parts.join("|"))
}

fn list_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let mut out = Vec::new();
    let mut stack = vec![(dir.to_path_buf(), 0)];
    while let Some((d, depth)) = stack.pop() {
        for e in std::fs::read_dir(&d).with_context(|| format!("读取 {}", d.display()))? {
            let p = e?.path();
            if p.is_dir() {
                if depth < 6 {
                    stack.push((p, depth + 1));
                }
            } else if p
                .extension()
                .and_then(|x| x.to_str())
                .is_some_and(|x| ["xml", "json", "yml", "yaml", "ini", "properties"]
                    .contains(&x.to_ascii_lowercase().as_str()))
                && std::fs::metadata(&p).is_ok_and(|m| m.len() < 32 << 20)
            {
                out.push(p);
            }
        }
    }
    out.sort();
    Ok(out)
}

/// key → 译文（文件里的原样）。JSON 先按 ParaTranz 数组读，不是数组的按这个 mod 用到的格式试
/// （Minecraft / 应用 JSON 的语言文件是对象式，含 JSONC 注释与尾逗号）。
fn entries_of(path: &Path, formats: &[FormatKind]) -> Vec<(String, String)> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let text = text.trim_start_matches('\u{feff}');
    if path
        .extension()
        .is_some_and(|x| x.eq_ignore_ascii_case("json"))
        && let Ok(serde_json::Value::Array(arr)) = serde_json::from_str::<serde_json::Value>(text)
    {
        let pt: Vec<(String, String)> = arr
            .iter()
            .filter_map(|it| {
                let k = it["key"].as_str()?;
                let t = it["translation"].as_str()?;
                Some((k.to_owned(), t.to_owned()))
            })
            .collect();
        if !pt.is_empty() || arr.iter().any(|it| it["key"].is_string()) {
            return pt;
        }
        // 不是 ParaTranz 数组：落到下面按 mod 的格式读。
    }
    for f in formats {
        if let Ok(p) = unilang_formats::parse(*f, text)
            && !p.entries.is_empty()
        {
            return p.entries.into_iter().map(|e| (e.key, e.value)).collect();
        }
    }
    Vec::new()
}

fn norm_lang(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace() && *c != '-' && *c != '_')
        .flat_map(char::to_lowercase)
        .collect()
}

/// 声明语言与目标语言是否同一语言：先按字面归一比（`simp_chinese`
/// 这类游戏专名 canonical 不认识，只能靠字面），再按 canonical 比——
/// 同一语言的异写法（`Chinese Simplified`/`schinese`/`zh-CN` 对
/// `Simplified Chinese`，`zh_hans`/`zh` 对 `zh_cn`）字面归一后仍不相等，
/// 只比字面会把目标语言文件当外语跳过。canonical 保留简繁与 pt-BR
/// 区分，`zh_hant` 不会误认成简体。
fn lang_matches(declared: &str, wants: &[String]) -> bool {
    let d_norm = norm_lang(declared);
    let d_canon = unilang_core::lang::canonical(declared);
    wants
        .iter()
        .any(|w| norm_lang(w) == d_norm || unilang_core::lang::canonical(w) == d_canon)
}

/// 文件自己声明的语言（只看文件开头）：XML 根元素的 `language` 属性，
/// 或 Paradox YAML 的 `l_<语言>:` 头行。
fn declared_lang(path: &Path) -> Option<String> {
    use std::io::Read as _;
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    if !["xml", "yml", "yaml"].contains(&ext.as_str()) {
        return None;
    }
    if ext == "xml" {
        // 与 profiles 发现译文文件共用同一扫描口径（长注释头、单引号
        // 属性、注释里的假根元素都同判），不在此另写一份弱正则。
        return unilang_profiles::declared_xml_language(path, None);
    }
    let mut head = vec![0u8; 1024];
    let n = std::fs::File::open(path).ok()?.read(&mut head).ok()?;
    paradox_lang(&String::from_utf8_lossy(&head[..n]))
}

/// Paradox 本地化头行 `l_simp_chinese:` 里的语言名。
fn paradox_lang(text: &str) -> Option<String> {
    let re = regex::Regex::new(r"(?m)^\u{feff}?[ \t]*l_([A-Za-z_]+)[ \t]*:").ok()?;
    Some(re.captures(text)?.get(1)?.as_str().to_owned())
}

/// 文件名主干像不像语言代码（`zh`、`zh_cn`、`zh-Hans`、`en_us`）。
/// 只用来在文件夹导入时认出「这是别的语言的文件」，不做完整的 BCP 47 校验。
fn is_locale_stem(stem: &str) -> bool {
    let parts: Vec<&str> = stem.split(['_', '-']).collect();
    let alpha = |p: &str, lo: usize, hi: usize| {
        (lo..=hi).contains(&p.len()) && p.chars().all(|c| c.is_ascii_alphabetic())
    };
    match parts.as_slice() {
        [one] => alpha(one, 2, 2),
        [lang, rest] => {
            alpha(lang, 2, 3)
                && (2..=4).contains(&rest.len())
                && rest.chars().all(|c| c.is_ascii_alphanumeric())
        }
        // BCP 47 三段式 lang-script-region（zh_hans_cn / zh_hant_tw /
        // sr_latn_rs）：不认的话外语文件会被当普通文件读进来，且
        // or_insert 先到先得，排在前面的外语条目会顶掉中文。
        // script 段须为 4 字母，避免 my_mod_file 这类普通文件名误判。
        [lang, script, region] => {
            alpha(lang, 2, 3)
                && alpha(script, 4, 4)
                && (alpha(region, 2, 2)
                    || (region.len() == 3
                        && region.chars().all(|c| c.is_ascii_digit())))
        }
        _ => false,
    }
}

/// 读一个文件或文件夹，按 key 对到这个 mod 的条目上。
///
/// 文件夹里的英文文件也会被读到：一个文件里大多数条目和英文原文一样时，整个文件跳过。
pub fn read_source(store: &Store, reg: &Registry, mod_id: i64, path: &Path) -> Result<Read> {
    let m = store
        .get_mod(mod_id)?
        .with_context(|| format!("没有 id 为 {mod_id} 的 mod"))?;
    let profile = reg.get(&m.game_id)?;
    let resources = store.resources(mod_id)?;
    let mut formats: Vec<FormatKind> = Vec::new();
    // key → (unit_id, 英文)
    let mut units: HashMap<String, (i64, String)> = HashMap::new();
    for r in &resources {
        if let Some(rule) = profile.rules.get(r.rule)
            && !formats.contains(&rule.format)
        {
            formats.push(rule.format);
        }
        for u in store.units_with_translation(r.id, &r.target_lang)? {
            units.entry(u.key).or_insert((u.unit_id, u.source));
        }
    }
    if formats.is_empty() {
        formats.push(FormatKind::XmlKeyed);
    }
    let files = if path.is_dir() {
        list_files(path)?
    } else if path.is_file() {
        vec![path.to_path_buf()]
    } else {
        bail!("找不到 {}", path.display());
    };
    // 文件夹里常有其他语言（法语、波兰语…）：文件声明了语言、又不是目标语言的跳过。
    // 声明的形态按格式分：XML 的 language 属性、Paradox 的 l_<语言>: 头行、
    // JSON 语言文件的文件名语言代码（zh_cn.json / fr.json）。单文件导入不跳——
    // 用户明确指了那个文件，名字叫什么都按它读。
    let mut wants: Vec<String> = Vec::new();
    let mut locale_wants: Vec<String> = Vec::new();
    for r in &resources {
        let Some(rule) = profile.rules.get(r.rule) else {
            continue;
        };
        if let Some(w) = &rule.target_lang_attr {
            wants.push(w.clone());
        }
        if rule.format == FormatKind::ParadoxYaml
            && let Some(w) = rule.template().and_then(paradox_lang)
        {
            wants.push(w);
        }
        if rule.format == FormatKind::Json {
            locale_wants.push(r.target_lang.clone());
            if let Some(stem) = Path::new(&rule.rename_to)
                .file_stem()
                .and_then(|x| x.to_str())
            {
                locale_wants.push(stem.to_owned());
            }
        }
    }
    let dir_mode = path.is_dir();
    let mut out = Read::default();
    for f in &files {
        if dir_mode
            && !wants.is_empty()
            && let Some(lang) = declared_lang(f)
            && !lang_matches(&lang, &wants)
        {
            continue;
        }
        if dir_mode
            && !locale_wants.is_empty()
            && f.extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("json"))
            && let Some(stem) = f.file_stem().and_then(|x| x.to_str())
            && is_locale_stem(stem)
            && !lang_matches(stem, &locale_wants)
        {
            continue;
        }
        let entries: Vec<(String, String)> = entries_of(f, &formats)
            .into_iter()
            .filter(|(_, v)| !v.trim().is_empty())
            .collect();
        if entries.is_empty() {
            continue;
        }
        let hits: Vec<(&(i64, String), &String)> = entries
            .iter()
            .filter_map(|(k, v)| units.get(k).map(|u| (u, v)))
            .collect();
        let english = hits.iter().filter(|((_, src), v)| src == *v).count();
        if !hits.is_empty() && english * 2 > hits.len() {
            continue;
        }
        out.files.push(f.clone());
        out.recognized += entries.len();
        out.unknown += entries.len() - hits.len();
        for ((id, _), v) in hits {
            out.texts.entry(*id).or_insert_with(|| v.clone());
        }
    }
    if out.files.is_empty() {
        bail!("{} 里没有能对上这个 mod 的译文", path.display());
    }
    // 指纹覆盖全部候选文件而非只读进来的那几个：stale 判断时只能
    // 按同一口径列目录重算，若只算读入文件，英文/外语文件在不在
    // 列表里会让两次指纹永远对不上。代价是被跳过的文件变化也会
    // 提示重新读取，重新读取后指纹刷新、提示消失。
    out.fingerprint = fingerprint(&files);
    Ok(out)
}

/// 当前译文：unit_id → 文本（只算未废弃、有文本的）。
fn current(store: &Store, mod_id: i64) -> Result<HashMap<i64, (String, String, Status)>> {
    let mut out = HashMap::new();
    for r in store.resources(mod_id)? {
        for u in store.units_with_translation(r.id, &r.target_lang)? {
            if let Some(t) = u.tr {
                out.insert(
                    u.unit_id,
                    (t.text.unwrap_or_default(), r.target_lang.clone(), t.status),
                );
            } else {
                out.insert(
                    u.unit_id,
                    (String::new(), r.target_lang.clone(), Status::NEW),
                );
            }
        }
    }
    Ok(out)
}

fn differs(
    cur: &HashMap<i64, (String, String, Status)>,
    texts: &HashMap<i64, String>,
    loose: bool,
) -> usize {
    texts
        .iter()
        .filter(|(id, t)| {
            let mine = cur.get(id).map(|c| c.0.as_str()).filter(|s| !s.is_empty());
            mine.is_some() && diff(mine, Some(t), loose) == Some(Diff::Modified)
        })
        .count()
}

#[derive(Debug, Clone, Default)]
pub struct Preview {
    pub recognized: usize,
    pub matched: usize,
    pub unknown: usize,
    /// 和我的当前译文不同的条数。
    pub differs: usize,
    pub files: Vec<PathBuf>,
}

pub fn preview(store: &Store, reg: &Registry, mod_id: i64, path: &Path) -> Result<Preview> {
    let r = read_source(store, reg, mod_id, path)?;
    let cur = current(store, mod_id)?;
    Ok(Preview {
        recognized: r.recognized,
        matched: r.texts.len(),
        unknown: r.unknown,
        differs: differs(&cur, &r.texts, true),
        files: r.files,
    })
}

fn clean_name(name: &str) -> Result<String> {
    let n = name.trim();
    if n.is_empty() || n.chars().count() > 40 {
        bail!("名字要在 1~40 个字之间");
    }
    Ok(n.to_owned())
}

/// 导入一个版本，返回版本 id。
pub fn import(
    store: &mut Store,
    reg: &Registry,
    mod_id: i64,
    path: &Path,
    name: &str,
) -> Result<i64> {
    let name = clean_name(name)?;
    let r = read_source(store, reg, mod_id, path)?;
    let full = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let s = full.to_string_lossy();
    let shown = s.strip_prefix(r"\\?\").unwrap_or(&s).to_owned();
    let texts: Vec<(i64, String)> = r.texts.into_iter().collect();
    store.with_tx(|s| -> Result<i64> {
        let id = s.add_version(mod_id, &name, "import", Some(&shown), Some(&r.fingerprint))?;
        s.set_version_texts(id, &texts, Some(&r.fingerprint))?;
        Ok(id)
    })
}

/// 从原来的文件重新读取。
pub fn reload(store: &mut Store, reg: &Registry, id: i64) -> Result<usize> {
    let v = store
        .version(id)?
        .with_context(|| format!("没有版本 #{id}"))?;
    let path = v
        .source_path
        .context("这个版本不是从文件导入的，不能重新读取")?;
    let r = read_source(store, reg, v.mod_id, Path::new(&path))?;
    let texts: Vec<(i64, String)> = r.texts.into_iter().collect();
    let n = texts.len();
    store.with_tx(|s| -> Result<()> {
        s.set_version_texts(id, &texts, Some(&r.fingerprint))?;
        Ok(())
    })?;
    Ok(n)
}

/// 来源文件变了没有（导入的版本才有意义）。
fn stale(v: &VersionRow) -> bool {
    let (Some(path), Some(fp)) = (&v.source_path, &v.fingerprint) else {
        return false;
    };
    let p = Path::new(path);
    let files = if p.is_dir() {
        // 文件夹：只看当初读过的那类文件，列表变化也算变了。
        list_files(p).unwrap_or_default()
    } else {
        vec![p.to_path_buf()]
    };
    if files.is_empty() {
        return true;
    }
    fingerprint(&files) != *fp
}

#[derive(Debug, Clone)]
pub struct Summary {
    pub r: Ref,
    pub name: String,
    /// upstream / delivery / import / snapshot
    pub kind: &'static str,
    pub count: usize,
    pub differs: usize,
    pub source_path: Option<String>,
    pub at: Option<i64>,
    pub stale: bool,
}

/// 一个 mod 的全部参考版本。没有内容的 mod 自带 / 交稿不列出。
pub fn list(store: &Store, mod_id: i64, loose: bool) -> Result<Vec<Summary>> {
    let cur = current(store, mod_id)?;
    let mut out = Vec::new();
    let base = store.mod_baselines(mod_id)?;
    if !base.is_empty() {
        out.push(Summary {
            r: Ref::Base,
            name: "mod 自带".into(),
            kind: "upstream",
            count: base.len(),
            differs: differs(&cur, &base, loose),
            source_path: None,
            at: None,
            stale: false,
        });
    }
    if let Some(d) = store.last_delivery(mod_id)? {
        let t: HashMap<i64, String> = d
            .units
            .into_iter()
            .filter_map(|u| u.text.map(|t| (u.unit_id, t)))
            .collect();
        out.push(Summary {
            r: Ref::LastDelivery,
            name: "上次交稿".into(),
            kind: "delivery",
            count: t.len(),
            differs: differs(&cur, &t, loose),
            source_path: None,
            at: Some(d.at),
            stale: false,
        });
    }
    for v in store.versions(mod_id)? {
        let t = store.version_texts(v.id)?;
        out.push(Summary {
            r: Ref::Version(v.id),
            kind: if v.kind == "snapshot" {
                "snapshot"
            } else {
                "import"
            },
            count: t.len(),
            differs: differs(&cur, &t, loose),
            stale: stale(&v),
            name: v.name,
            source_path: v.source_path,
            at: Some(v.created_at),
        });
    }
    Ok(out)
}

pub fn rename(store: &Store, mod_id: i64, id: i64, name: &str) -> Result<()> {
    let name = clean_name(name)?;
    owned(store, mod_id, id)?;
    store.rename_version(id, &name)?;
    Ok(())
}

pub fn delete(store: &Store, mod_id: i64, id: i64) -> Result<()> {
    owned(store, mod_id, id)?;
    store.delete_version(id)?;
    Ok(())
}

fn owned(store: &Store, mod_id: i64, id: i64) -> Result<VersionRow> {
    store
        .version(id)?
        .filter(|v| v.mod_id == mod_id)
        .with_context(|| format!("这个 mod 没有版本 #{id}"))
}

// ───────────────────────────── 设为当前 ─────────────────────────────

#[derive(Debug, Clone, Default)]
pub struct Activated {
    /// 换之前存下的「我的」版本。
    pub snapshot: i64,
    pub changed: usize,
    pub cleared: usize,
    pub skipped: Vec<(i64, String)>,
    pub batch: Option<i64>,
}

/// 把一个参考版本设为当前：先把我的当前译文存成一个版本，再把它的内容作为人工修改写进来。
///
/// `clear_missing`：它没有的条目，清空我的译文；否则保留。整次是一个撤销批次。
pub fn activate(
    store: &mut Store,
    reg: &Registry,
    mod_id: i64,
    r: &Ref,
    clear_missing: bool,
) -> Result<Activated> {
    let src = texts(store, mod_id, r)?;
    if src.is_empty() {
        bail!("这个版本是空的");
    }
    let name = match r {
        Ref::Base => "mod 自带".to_owned(),
        Ref::LastDelivery => "上次交稿".to_owned(),
        Ref::Version(id) => store.version(*id)?.map(|v| v.name).unwrap_or_default(),
    };
    let cur = current(store, mod_id)?;
    let mine: Vec<(i64, String)> = cur
        .iter()
        .filter(|(_, c)| !c.0.is_empty())
        .map(|(id, c)| (*id, c.0.clone()))
        .collect();
    let label: String = format!("我的（换成「{name}」之前）")
        .chars()
        .take(40)
        .collect();
    let snapshot = store.with_tx(|s| -> Result<i64> {
        let id = s.add_version(mod_id, &label, "snapshot", None, None)?;
        s.set_version_texts(id, &mine, None)?;
        Ok(id)
    })?;
    let batch = store.undo_begin(mod_id, &format!("设为当前：{name}"))?;
    let mut rep = Activated {
        snapshot,
        ..Default::default()
    };
    let mut ids: Vec<&i64> = cur.keys().collect();
    ids.sort();
    for &id in ids {
        let (mine, lang, status) = &cur[&id];
        if status.state == State::Obsolete {
            continue;
        }
        match src.get(&id) {
            Some(t) if t != mine => {
                store.undo_snapshot(batch, id, lang)?;
                match edit::set_text(store, reg, id, t, "version") {
                    Ok(_) => rep.changed += 1,
                    Err(e) => {
                        store.undo_discard(batch, id)?;
                        rep.skipped.push((id, format!("{e:#}")));
                    }
                }
            }
            None if clear_missing && !mine.is_empty() => {
                store.undo_snapshot(batch, id, lang)?;
                store.put_translation(id, lang, None, Status::NEW, None)?;
                rep.cleared += 1;
            }
            _ => {}
        }
    }
    rep.batch = (rep.changed + rep.cleared > 0).then_some(batch);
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
            "<infotexts language=\"Simplified Chinese\"><a>潜水服</a><b>旧潜水服</b></infotexts>",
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
    fn refs_parse() {
        assert_eq!(Ref::parse("base"), Some(Ref::Base));
        assert_eq!(Ref::parse("d:last"), Some(Ref::LastDelivery));
        assert_eq!(Ref::parse("v:7"), Some(Ref::Version(7)));
        assert_eq!(Ref::parse("v:x"), None);
        assert_eq!(Ref::Version(7).as_string(), "v:7");
    }

    #[test]
    fn import_folder_skips_english_then_activate_and_undo() {
        let (d, mut s, reg, m) = setup();
        // 别人的汉化：一个文件夹，里面有英文（应跳过）和中文。
        let other = d.path().join("Other");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(
            other.join("English.xml"),
            "<infotexts language=\"English\"><a>Suit</a><b>Old suit</b><c>Bed</c></infotexts>",
        )
        .unwrap();
        std::fs::write(
            other.join("zh.xml"),
            "<infotexts language=\"Simplified Chinese\"><a>潜水衣</a><c>床</c><x>多余</x></infotexts>",
        )
        .unwrap();
        std::fs::write(
            other.join("French.xml"),
            "<infotexts language=\"French\"><a>Scaphandre</a><b>Vieux</b></infotexts>",
        )
        .unwrap();
        let p = preview(&s, &reg, m, &other).unwrap();
        assert_eq!(
            (p.recognized, p.matched, p.unknown, p.differs),
            (3, 2, 1, 1),
            "{p:?}"
        );
        assert_eq!(p.files.len(), 1, "英文文件被跳过");

        let v = import(&mut s, &reg, m, &other, "小王版").unwrap();
        let l = list(&s, m, true).unwrap();
        let w = l.iter().find(|x| x.r == Ref::Version(v)).unwrap();
        assert_eq!((w.count, w.differs, w.kind), (2, 1, "import"));
        assert!(l.iter().any(|x| x.r == Ref::Base && x.count == 2));

        let a = activate(&mut s, &reg, m, &Ref::Version(v), false).unwrap();
        assert_eq!((a.changed, a.cleared), (2, 0), "a 改成潜水衣，c 从无到有");
        let snap = texts(&s, m, &Ref::Version(a.snapshot)).unwrap();
        assert_eq!(snap.len(), 2, "存下了我原来的 a、b");
        let after = current(&s, m).unwrap();
        assert!(after.values().any(|c| c.0 == "旧潜水服"), "b 保留");
        assert_eq!(s.undo_apply(a.batch.unwrap(), "t").unwrap(), 2);
        assert!(current(&s, m).unwrap().values().any(|c| c.0 == "潜水服"));

        let a2 = activate(&mut s, &reg, m, &Ref::Version(v), true).unwrap();
        assert_eq!(a2.cleared, 1, "b 在小王版里没有，清空");

        rename(&s, m, v, "小王 v2").unwrap();
        assert!(rename(&s, m + 1, v, "x").is_err(), "别的 mod 不能改");
        std::fs::write(
            other.join("zh.xml"),
            "<infotexts><a>潜水衣2</a></infotexts>",
        )
        .unwrap();
        assert_eq!(reload(&mut s, &reg, v).unwrap(), 1);
        delete(&s, m, v).unwrap();
        assert!(texts(&s, m, &Ref::Version(v)).is_err());
    }

    #[test]
    fn imported_version_stale_when_source_changes() {
        // 文件夹导入此前 stale 恒为 false：来源文件夹里译文改了、
        // 新增了文件，界面都不提示重新读取，用户拿旧参考版本对照。
        let (d, mut s, reg, m) = setup();
        let other = d.path().join("Other");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(
            other.join("English.xml"),
            "<infotexts language=\"English\"><a>Suit</a></infotexts>",
        )
        .unwrap();
        std::fs::write(
            other.join("zh.xml"),
            "<infotexts language=\"Simplified Chinese\"><a>潜水衣</a></infotexts>",
        )
        .unwrap();
        let v = import(&mut s, &reg, m, &other, "小王版").unwrap();
        let stale_of = |s: &Store| {
            list(s, m, true)
                .unwrap()
                .into_iter()
                .find(|x| x.r == Ref::Version(v))
                .unwrap()
                .stale
        };
        assert!(!stale_of(&s), "刚导入不应提示过期");
        std::fs::write(
            other.join("zh.xml"),
            "<infotexts language=\"Simplified Chinese\"><a>潜水衣改版</a></infotexts>",
        )
        .unwrap();
        assert!(stale_of(&s), "文件夹里的译文改了要提示");
        reload(&mut s, &reg, v).unwrap();
        assert!(!stale_of(&s), "重新读取后提示消失");
        std::fs::write(
            other.join("extra.xml"),
            "<infotexts language=\"Simplified Chinese\"><c>床铺</c></infotexts>",
        )
        .unwrap();
        assert!(stale_of(&s), "文件夹新增文件要提示");
        std::fs::remove_file(other.join("extra.xml")).unwrap();
        assert!(!stale_of(&s), "新增文件删掉后回到导入时状态");
        std::fs::remove_file(other.join("zh.xml")).unwrap();
        assert!(stale_of(&s), "译文文件被删要提示");

        // 健康对照：单文件导入的过期判断不变。
        let f = d.path().join("one.xml");
        std::fs::write(&f, "<infotexts><b>老潜水服</b></infotexts>").unwrap();
        let v2 = import(&mut s, &reg, m, &f, "单文件版").unwrap();
        let stale2 = |s: &Store| {
            list(s, m, true)
                .unwrap()
                .into_iter()
                .find(|x| x.r == Ref::Version(v2))
                .unwrap()
                .stale
        };
        assert!(!stale2(&s));
        std::fs::write(&f, "<infotexts><b>老潜水服改版</b></infotexts>").unwrap();
        assert!(stale2(&s));

        // 经符号链接路径导入：刚导入不能误报过期。
        #[cfg(unix)]
        {
            let alias = d.path().join("alias.xml");
            std::os::unix::fs::symlink(&f, &alias).unwrap();
            let v3 = import(&mut s, &reg, m, &alias, "链接版").unwrap();
            let w = list(&s, m, true)
                .unwrap()
                .into_iter()
                .find(|x| x.r == Ref::Version(v3))
                .unwrap();
            assert!(!w.stale, "符号链接路径导入不应误报过期");
        }
    }

    #[test]
    fn single_file_and_paratranz_json() {
        let (d, s, reg, m) = setup();
        let f = d.path().join("one.xml");
        std::fs::write(&f, "<infotexts><b>老潜水服</b></infotexts>").unwrap();
        assert_eq!(preview(&s, &reg, m, &f).unwrap().matched, 1);
        let j = d.path().join("pt.json");
        std::fs::write(
            &j,
            r#"[{"key":"c","original":"Bed","translation":"床铺","stage":1}]"#,
        )
        .unwrap();
        assert_eq!(preview(&s, &reg, m, &j).unwrap().matched, 1);
        assert!(preview(&s, &reg, m, &d.path().join("nope")).is_err());
    }

    #[test]
    fn minecraft_json_object_folder_and_jsonc() {
        let d = tempfile::tempdir().unwrap();
        let lang = d.path().join("M/assets/m/lang");
        std::fs::create_dir_all(&lang).unwrap();
        std::fs::write(
            lang.join("en_us.json"),
            r#"{"a":"Suit","b":"Old suit","c":"Bed"}"#,
        )
        .unwrap();
        std::fs::write(lang.join("zh_cn.json"), r#"{"a":"潜水服"}"#).unwrap();
        let reg = Registry::builtin().unwrap();
        let mut s = Store::open_in_memory().unwrap();
        let m = crate::import(
            &mut s,
            reg.get("minecraft").unwrap(),
            &d.path().join("M"),
            None,
        )
        .unwrap()
        .mod_id;

        // 别人的汉化文件夹：英文、法语、中文都在，只有中文该被读。
        let other = d.path().join("Other/lang");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(
            other.join("en_us.json"),
            r#"{"a":"Suit","b":"Old suit","c":"Bed"}"#,
        )
        .unwrap();
        std::fs::write(
            other.join("fr_fr.json"),
            r#"{"a":"Scaphandre","c":"Lit"}"#,
        )
        .unwrap();
        std::fs::write(other.join("zh_cn.json"), r#"{"a":"潜水衣","c":"床"}"#).unwrap();
        let p = preview(&s, &reg, m, &d.path().join("Other")).unwrap();
        assert_eq!((p.recognized, p.matched, p.unknown), (2, 2, 0), "{p:?}");
        assert_eq!(p.files.len(), 1, "只读中文文件");
        let v = import(&mut s, &reg, m, &d.path().join("Other"), "小王版").unwrap();
        let t = texts(&s, m, &Ref::Version(v)).unwrap();
        assert!(t.values().any(|x| x == "潜水衣"), "读到的是中文不是法语：{t:?}");

        // 单文件：对象式 JSON、JSONC（注释+尾逗号）、名字不像语言代码都照读。
        let one = d.path().join("cn.json");
        std::fs::write(&one, "{\n // 注释\n \"a\": \"潜水衣2\", \"c\": \"床2\",\n}").unwrap();
        assert_eq!(preview(&s, &reg, m, &one).unwrap().matched, 2);
    }


    #[test]
    fn lang_matches_same_language_other_spellings() {
        // 同一语言异写法：字面归一不相等，须靠 canonical 认出。
        let baro = vec!["Simplified Chinese".to_owned()];
        for d in [
            "Simplified Chinese",
            "Chinese Simplified",
            "schinese",
            "zh-CN",
            "zh_hans",
        ] {
            assert!(lang_matches(d, &baro), "{d}");
        }
        for d in ["Traditional Chinese", "zh-TW", "French", "English"] {
            assert!(!lang_matches(d, &baro), "{d}");
        }
        // Minecraft 目标 zh_cn：zh / zh_hans / zh_hans_cn 都是简体。
        let mc = vec!["zh_cn".to_owned()];
        for d in ["zh_cn", "zh-cn", "zh", "zh_hans", "zh_hans_cn"] {
            assert!(lang_matches(d, &mc), "{d}");
        }
        for d in ["zh_tw", "zh_hant", "zh_hant_tw", "fr_fr", "en_us"] {
            assert!(!lang_matches(d, &mc), "{d}");
        }
        // 游戏专名字面口径保留：simp_chinese canonical 不认识，靠 norm。
        assert!(lang_matches("simp_chinese", &["simp_chinese".to_owned()]));
        assert!(!lang_matches("french", &["simp_chinese".to_owned()]));
        // 三段式 locale 文件名认得出，普通文件名不误判。
        for stem in ["zh_hans_cn", "zh_hant_tw", "sr_latn_rs", "zh_cn", "fr"] {
            assert!(is_locale_stem(stem), "{stem}");
        }
        for stem in ["my_mod_file", "gui", "items", "zh_hans_cn_extra"] {
            assert!(!is_locale_stem(stem), "{stem}");
        }
    }

    #[test]
    fn folder_import_reads_other_spelling_and_skips_traditional() {
        // Barotrauma：声明写成 Chinese Simplified 的中文文件此前被当外语跳过。
        let (d, s, reg, m) = setup();
        let other = d.path().join("Other2");
        std::fs::create_dir_all(&other).unwrap();
        std::fs::write(
            other.join("a.xml"),
            "<infotexts language=\"Chinese Simplified\"><a>潜水衣</a></infotexts>",
        )
        .unwrap();
        std::fs::write(
            other.join("b.xml"),
            "<infotexts language=\"Traditional Chinese\"><a>潛水衣</a></infotexts>",
        )
        .unwrap();
        let p = preview(&s, &reg, m, &other).unwrap();
        assert_eq!((p.recognized, p.matched, p.files.len()), (1, 1, 1), "{p:?}");

        // Minecraft：只有 zh_hans.json 的汉化此前整夹被跳过；
        // zh_hant_tw.json 此前不算 locale 被读进来顶掉条目。
        let d2 = tempfile::tempdir().unwrap();
        let lang = d2.path().join("M/assets/m/lang");
        std::fs::create_dir_all(&lang).unwrap();
        std::fs::write(lang.join("en_us.json"), r#"{"a":"Suit","c":"Bed"}"#).unwrap();
        std::fs::write(lang.join("zh_cn.json"), r#"{"a":"潜水服"}"#).unwrap();
        let mut s2 = Store::open_in_memory().unwrap();
        let m2 = crate::import(
            &mut s2,
            reg.get("minecraft").unwrap(),
            &d2.path().join("M"),
            None,
        )
        .unwrap()
        .mod_id;
        let other2 = d2.path().join("Other/lang");
        std::fs::create_dir_all(&other2).unwrap();
        std::fs::write(other2.join("zh_hans.json"), r#"{"a":"潜水衣","c":"床"}"#).unwrap();
        std::fs::write(other2.join("zh_hant_tw.json"), r#"{"a":"潛水衣","c":"牀"}"#).unwrap();
        std::fs::write(other2.join("sr_latn_rs.json"), r#"{"a":"Odelo","c":"Krevet"}"#).unwrap();
        let p2 = preview(&s2, &reg, m2, &d2.path().join("Other")).unwrap();
        assert_eq!((p2.recognized, p2.matched, p2.files.len()), (2, 2, 1), "{p2:?}");
        let v = import(&mut s2, &reg, m2, &d2.path().join("Other"), "小王版").unwrap();
        let t = texts(&s2, m2, &Ref::Version(v)).unwrap();
        assert!(t.values().any(|x| x == "潜水衣"), "读到简体不是繁体/塞语：{t:?}");
    }

    #[test]
    fn stellaris_paradox_folder_skips_other_languages() {
        let d = tempfile::tempdir().unwrap();
        let loc = d.path().join("M/localisation");
        std::fs::create_dir_all(loc.join("english")).unwrap();
        std::fs::create_dir_all(loc.join("simp_chinese")).unwrap();
        std::fs::write(
            loc.join("english/x_l_english.yml"),
            "\u{feff}l_english:\n a:0 \"Suit\"\n b:0 \"Bed\"\n",
        )
        .unwrap();
        std::fs::write(
            loc.join("simp_chinese/x_l_simp_chinese.yml"),
            "\u{feff}l_simp_chinese:\n a:0 \"潜水服\"\n",
        )
        .unwrap();
        let reg = Registry::builtin().unwrap();
        let mut s = Store::open_in_memory().unwrap();
        let m = crate::import(
            &mut s,
            reg.get("stellaris").unwrap(),
            &d.path().join("M"),
            None,
        )
        .unwrap()
        .mod_id;

        let other = d.path().join("Other/localisation");
        for (dir, head, a, b) in [
            ("english", "l_english", "Suit", "Bed"),
            ("french", "l_french", "Scaphandre", "Lit"),
            ("simp_chinese", "l_simp_chinese", "潜水衣", "床"),
        ] {
            std::fs::create_dir_all(other.join(dir)).unwrap();
            std::fs::write(
                other.join(format!("{dir}/x_{head}.yml")),
                format!("\u{feff}{head}:\n a:0 \"{a}\"\n b:0 \"{b}\"\n"),
            )
            .unwrap();
        }
        let p = preview(&s, &reg, m, &d.path().join("Other")).unwrap();
        assert_eq!((p.recognized, p.matched, p.unknown), (2, 2, 0), "{p:?}");
        assert_eq!(p.files.len(), 1, "只读简体中文文件");
        let v = import(&mut s, &reg, m, &d.path().join("Other"), "小王版").unwrap();
        let t = texts(&s, m, &Ref::Version(v)).unwrap();
        assert!(t.values().any(|x| x == "潜水衣"), "读到的是中文不是法语：{t:?}");
    }
}
