//! 术语库用例：作用域、分层合并、导入导出、候选提取。

use std::fmt;
use std::str::FromStr;

use anyhow::{Context, Result, bail};
use unilang_core::lang::canonical;
use unilang_store::{Store, TermRow};
use unilang_termbase::{Matcher, Term, extract_candidates, io, resolve};

/// 术语作用域，从宽到窄：全局 → 游戏 → mod。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    Global,
    Game(String),
    Mod(i64),
}

impl fmt::Display for Scope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Scope::Global => write!(f, "global"),
            Scope::Game(g) => write!(f, "game:{g}"),
            Scope::Mod(m) => write!(f, "mod:{m}"),
        }
    }
}

impl FromStr for Scope {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Scope> {
        if s == "global" {
            return Ok(Scope::Global);
        }
        if let Some(g) = s.strip_prefix("game:").filter(|g| !g.is_empty()) {
            return Ok(Scope::Game(g.to_owned()));
        }
        if let Some(m) = s.strip_prefix("mod:") {
            return Ok(Scope::Mod(
                m.parse()
                    .with_context(|| format!("`{s}` 里的 mod id 不是数字"))?,
            ));
        }
        bail!("作用域应为 global、game:<游戏id> 或 mod:<mod id>，收到 `{s}`")
    }
}

/// 语言对（规范标签）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Langs {
    pub source: String,
    pub target: String,
}

impl Langs {
    pub fn new(source: &str, target: &str) -> Langs {
        Langs {
            source: canonical(source),
            target: canonical(target),
        }
    }
}

/// 某个游戏（及可选的某个 mod）下生效的术语：全局 → 游戏 → mod 逐层覆盖。
pub fn effective(
    store: &Store,
    game_id: &str,
    mod_id: Option<i64>,
    l: &Langs,
) -> Result<Vec<Term>> {
    let mut scopes = vec![Scope::Global, Scope::Game(game_id.to_owned())];
    if let Some(m) = mod_id {
        scopes.push(Scope::Mod(m));
    }
    let mut layers = Vec::new();
    for sc in scopes {
        layers.push(
            store
                .terms(&sc.to_string(), &l.source, &l.target)?
                .into_iter()
                .map(|r| r.term)
                .collect(),
        );
    }
    Ok(resolve(&layers))
}

type MatcherKey = (String, String, Option<i64>, String, String, String);

fn matcher_cache() -> &'static std::sync::Mutex<std::collections::HashMap<MatcherKey, std::sync::Arc<Matcher>>> {
    static CACHE: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<MatcherKey, std::sync::Arc<Matcher>>>,
    > = std::sync::OnceLock::new();
    CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// 获取生效术语的 Aho-Corasick 匹配器（按库标识 + 作用域 + 术语版本号缓存 `Arc<Matcher>`，避免逐次点选和打字检查重复构建）。
pub fn matcher(
    store: &Store,
    game_id: &str,
    mod_id: Option<i64>,
    l: &Langs,
) -> Result<std::sync::Arc<Matcher>> {
    let mut scopes = vec!["global".to_owned(), format!("game:{game_id}")];
    if let Some(m) = mod_id {
        scopes.push(format!("mod:{m}"));
    }
    let scope_refs: Vec<&str> = scopes.iter().map(String::as_str).collect();
    let ver = store.term_version(&scope_refs, &l.source, &l.target)?;
    let key: MatcherKey = (
        store.cache_id().to_owned(),
        game_id.to_owned(),
        mod_id,
        l.source.clone(),
        l.target.clone(),
        ver,
    );
    if let Ok(guard) = matcher_cache().lock()
        && let Some(hit) = guard.get(&key)
    {
        return Ok(std::sync::Arc::clone(hit));
    }
    let built = std::sync::Arc::new(Matcher::new(effective(store, game_id, mod_id, l)?));
    if let Ok(mut guard) = matcher_cache().lock() {
        if guard.len() >= 64 {
            guard.clear();
        }
        guard.insert(key, std::sync::Arc::clone(&built));
    }
    Ok(built)
}

pub fn list(store: &Store, scope: &Scope, l: &Langs) -> Result<Vec<TermRow>> {
    Ok(store.terms(&scope.to_string(), &l.source, &l.target)?)
}

pub fn put(store: &Store, scope: &Scope, l: &Langs, t: &Term) -> Result<i64> {
    Ok(store.term_put(&scope.to_string(), &l.source, &l.target, t)?)
}

/// 按扩展名导入 `.csv` 或 `.tbx`。返回导入条数。
pub fn import_file(
    store: &mut Store,
    scope: &Scope,
    l: &Langs,
    path: &std::path::Path,
) -> Result<usize> {
    let text = std::fs::read_to_string(path).with_context(|| format!("读取 {}", path.display()))?;
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let terms = match ext.as_str() {
        "csv" => io::read_csv(&text)?,
        "tbx" | "xml" => io::read_tbx(&text, &l.source, &l.target)?,
        _ => bail!("只支持 .csv 和 .tbx，收到 {}", path.display()),
    };
    let sc = scope.to_string();
    store.with_tx(|s| -> Result<usize> {
        for t in &terms {
            s.term_put(&sc, &l.source, &l.target, t)?;
        }
        Ok(terms.len())
    })
}

pub fn export_csv(store: &Store, scope: &Scope, l: &Langs) -> Result<(String, usize)> {
    let terms: Vec<Term> = list(store, scope, l)?.into_iter().map(|r| r.term).collect();
    Ok((io::write_csv(&terms), terms.len()))
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExtractReport {
    pub candidates: usize,
    pub inserted: usize,
}

/// 从一个 mod 的原文里提取候选术语，写进该游戏作用域（未确认、无译文）。已有术语不覆盖。
pub fn extract(store: &mut Store, mod_id: i64, min_count: usize) -> Result<ExtractReport> {
    let m = store
        .get_mod(mod_id)?
        .with_context(|| format!("没有 id 为 {mod_id} 的 mod"))?;
    let resources = store.resources(mod_id)?;
    let mut texts = Vec::new();
    let mut langs = None;
    for r in &resources {
        langs.get_or_insert_with(|| Langs::new(&r.source_lang, &r.target_lang));
        texts.extend(
            store
                .units(r.id)?
                .into_iter()
                .filter(|u| !u.obsolete)
                .map(|u| u.source),
        );
    }
    let Some(l) = langs else {
        return Ok(ExtractReport::default());
    };
    let cands = extract_candidates(texts.iter().map(String::as_str), min_count);
    let scope = Scope::Game(m.game_id.clone()).to_string();
    store.with_tx(|s| -> Result<ExtractReport> {
        let mut rep = ExtractReport {
            candidates: cands.len(),
            inserted: 0,
        };
        for (src, n) in &cands {
            let mut t = Term::new(src.clone(), "");
            t.approved = false;
            t.note = Some(format!("自动提取：{} 中出现 {n} 次", m.name));
            if s.term_insert_if_absent(&scope, &l.source, &l.target, &t)? {
                rep.inserted += 1;
            }
        }
        Ok(rep)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scope_parse_display() {
        for s in ["global", "game:barotrauma", "mod:3"] {
            assert_eq!(s.parse::<Scope>().unwrap().to_string(), s);
        }
        assert!("game:".parse::<Scope>().is_err());
        assert!("mod:x".parse::<Scope>().is_err());
        assert!("foo".parse::<Scope>().is_err());
    }

    #[test]
    fn effective_layers_override() {
        let s = Store::open_in_memory().unwrap();
        let l = Langs::new("en", "zh_cn");
        assert_eq!(l.target, "zh-Hans");
        put(&s, &Scope::Global, &l, &Term::new("Core", "核心")).unwrap();
        put(&s, &Scope::Game("g".into()), &l, &Term::new("Core", "堆芯")).unwrap();
        put(
            &s,
            &Scope::Game("other".into()),
            &l,
            &Term::new("Core", "别的"),
        )
        .unwrap();
        let t = effective(&s, "g", None, &l).unwrap();
        assert_eq!(t.len(), 1);
        assert_eq!(t[0].target, "堆芯");
    }
}
