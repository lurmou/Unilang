//! 质量检查（架构文档 §8 的规则部分）。纯函数：输入原文条目与译文条目，输出问题列表。

use std::collections::{BTreeMap, HashMap};

use regex::Regex;
use unilang_formats::Entry;
use unilang_termbase::{Matcher, Violation};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Severity {
    Info,
    Warning,
    Error,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Info => "info",
            Severity::Warning => "warning",
            Severity::Error => "error",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// 原文有、译文没有。
    MissingKey,
    /// 译文有、原文没有。
    OrphanKey,
    DuplicateKey,
    PlaceholderMismatch,
    EmptyTranslation,
    /// 译文与原文完全相同（可能是没翻）。
    SameAsSource,
    /// 原文出现术语，译文没用规定译法。
    TermMissing,
    /// 译文用了禁用译法。
    TermForbidden,
    /// 译文里有真换行，原文没有（游戏里应写成 `\n`）。
    RealNewline,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::MissingKey => "missing-key",
            Kind::OrphanKey => "orphan-key",
            Kind::DuplicateKey => "duplicate-key",
            Kind::PlaceholderMismatch => "placeholder",
            Kind::EmptyTranslation => "empty",
            Kind::SameAsSource => "same-as-source",
            Kind::TermMissing => "term-missing",
            Kind::TermForbidden => "term-forbidden",
            Kind::RealNewline => "real-newline",
        }
    }

    fn default_severity(self) -> Severity {
        match self {
            Kind::DuplicateKey | Kind::PlaceholderMismatch | Kind::TermForbidden => Severity::Error,
            Kind::MissingKey | Kind::OrphanKey | Kind::EmptyTranslation | Kind::TermMissing => {
                Severity::Warning
            }
            Kind::RealNewline => Severity::Warning,
            Kind::SameAsSource => Severity::Info,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    pub kind: Kind,
    pub severity: Severity,
    pub key: String,
    /// 译文文件中的行号；`MissingKey` 用原文行号。
    pub line: usize,
    pub detail: String,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Options {
    /// 把警告升级为错误（例如要求中英 key 完全一致的项目）。
    pub strict: bool,
}

fn placeholders(text: &str, pats: &[Regex]) -> BTreeMap<String, usize> {
    let mut m = BTreeMap::new();
    for re in pats {
        for hit in re.find_iter(text) {
            *m.entry(hit.as_str().to_owned()).or_insert(0) += 1;
        }
    }
    m
}

fn fmt_diff(src: &BTreeMap<String, usize>, tgt: &BTreeMap<String, usize>) -> String {
    let mut parts = Vec::new();
    for (k, &n) in src {
        let t = tgt.get(k).copied().unwrap_or(0);
        if t < n {
            parts.push(format!("缺 {k}×{}", n - t));
        }
    }
    for (k, &n) in tgt {
        let s = src.get(k).copied().unwrap_or(0);
        if n > s {
            parts.push(format!("多 {k}×{}", n - s));
        }
    }
    parts.join("，")
}

pub fn check(
    source: &[Entry],
    target: &[Entry],
    target_duplicates: &[String],
    placeholder_patterns: &[Regex],
    terms: Option<&Matcher>,
    opts: Options,
) -> Vec<Finding> {
    let mut out = Vec::new();
    let mut push = |kind: Kind, key: &str, line: usize, detail: String| {
        let mut severity = kind.default_severity();
        if opts.strict && severity == Severity::Warning {
            severity = Severity::Error;
        }
        out.push(Finding {
            kind,
            severity,
            key: key.to_owned(),
            line,
            detail,
        });
    };

    let mut src: HashMap<&str, &Entry> = HashMap::new();
    for e in source {
        src.entry(e.key.as_str()).or_insert(e);
    }
    let mut tgt: HashMap<&str, &Entry> = HashMap::new();
    for e in target {
        tgt.entry(e.key.as_str()).or_insert(e);
    }

    for e in source {
        if src
            .get(e.key.as_str())
            .is_some_and(|first| std::ptr::eq(*first, e))
            && !tgt.contains_key(e.key.as_str())
        {
            push(
                Kind::MissingKey,
                &e.key,
                e.line,
                "译文文件缺少这个 key".into(),
            );
        }
    }
    for k in target_duplicates {
        let line = tgt.get(k.as_str()).map_or(0, |e| e.line);
        push(Kind::DuplicateKey, k, line, "译文文件中重复出现".into());
    }
    for t in target {
        if !tgt
            .get(t.key.as_str())
            .is_some_and(|first| std::ptr::eq(*first, t))
        {
            continue;
        }
        let Some(s) = src.get(t.key.as_str()) else {
            push(
                Kind::OrphanKey,
                &t.key,
                t.line,
                "原文中已没有这个 key".into(),
            );
            continue;
        };
        if t.value.trim().is_empty() {
            if !s.value.trim().is_empty() {
                push(Kind::EmptyTranslation, &t.key, t.line, "译文为空".into());
            }
            continue;
        }
        let ps = placeholders(&s.value, placeholder_patterns);
        let pt = placeholders(&t.value, placeholder_patterns);
        if ps != pt {
            push(
                Kind::PlaceholderMismatch,
                &t.key,
                t.line,
                fmt_diff(&ps, &pt),
            );
        }
        if t.value.contains('\n') && !s.value.contains('\n') {
            push(
                Kind::RealNewline,
                &t.key,
                t.line,
                "译文里有真换行；原文没有，游戏里应写成 \\n".into(),
            );
        }
        if t.value == s.value && s.value.chars().any(|c| c.is_ascii_alphabetic()) {
            push(Kind::SameAsSource, &t.key, t.line, "译文与原文相同".into());
            continue;
        }
        if let Some(m) = terms {
            for v in unilang_termbase::check(m, &s.value, &t.value) {
                match v {
                    Violation::Missing { source, expected } => push(
                        Kind::TermMissing,
                        &t.key,
                        t.line,
                        format!("「{source}」应译为「{expected}」"),
                    ),
                    Violation::Forbidden {
                        source,
                        used,
                        expected,
                    } => push(
                        Kind::TermForbidden,
                        &t.key,
                        t.line,
                        format!("「{source}」不能译为「{used}」，应为「{expected}」"),
                    ),
                }
            }
        }
    }
    out.sort_by(|a, b| b.severity.cmp(&a.severity).then(a.line.cmp(&b.line)));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(key: &str, value: &str, line: usize) -> Entry {
        Entry {
            key: key.into(),
            value: value.into(),
            line,
        }
    }

    #[test]
    fn finds_each_kind() {
        let pats = vec![Regex::new(r"\{[a-z]+\}").unwrap()];
        let src = vec![
            e("a", "Hello {name}", 1),
            e("b", "Bye", 2),
            e("c", "Keep", 3),
            e("d", "x", 4),
        ];
        let tgt = vec![
            e("a", "你好", 1),
            e("c", "Keep", 2),
            e("d", "", 3),
            e("z", "孤儿", 4),
        ];
        let f = check(&src, &tgt, &["c".into()], &pats, None, Options::default());
        let kinds: Vec<_> = f.iter().map(|f| (f.kind, f.key.as_str())).collect();
        assert!(kinds.contains(&(Kind::PlaceholderMismatch, "a")));
        assert!(kinds.contains(&(Kind::MissingKey, "b")));
        assert!(kinds.contains(&(Kind::SameAsSource, "c")));
        assert!(kinds.contains(&(Kind::DuplicateKey, "c")));
        assert!(kinds.contains(&(Kind::EmptyTranslation, "d")));
        assert!(kinds.contains(&(Kind::OrphanKey, "z")));
        assert_eq!(f[0].severity, Severity::Error);
        let detail = &f
            .iter()
            .find(|f| f.kind == Kind::PlaceholderMismatch)
            .unwrap()
            .detail;
        assert_eq!(detail, "缺 {name}×1");
    }

    #[test]
    fn strict_promotes_warnings() {
        let src = vec![e("a", "x", 1)];
        let f = check(&src, &[], &[], &[], None, Options { strict: true });
        assert_eq!(f[0].severity, Severity::Error);
    }

    #[test]
    fn term_violations() {
        let mut t = unilang_termbase::Term::new("Power Core", "能源核心");
        t.forbidden = vec!["动力核心".into()];
        let m = Matcher::new(vec![t]);
        let src = vec![e("a", "Power Core online", 1), e("b", "Power Core", 2)];
        let tgt = vec![e("a", "动力核心在线", 1), e("b", "能源核心", 2)];
        let f = check(&src, &tgt, &[], &[], Some(&m), Options::default());
        let kinds: Vec<_> = f.iter().map(|f| (f.kind, f.key.as_str())).collect();
        assert_eq!(
            kinds,
            vec![(Kind::TermForbidden, "a"), (Kind::TermMissing, "a")]
        );
    }

    #[test]
    fn placeholders_reordered_are_fine() {
        let pats = vec![Regex::new(r"%(\d+\$)?[sd]").unwrap()];
        let src = vec![e("a", "%1$s has %2$d", 1)];
        let tgt = vec![e("a", "%2$d 个属于 %1$s", 1)];
        assert!(check(&src, &tgt, &[], &pats, None, Options::default()).is_empty());
    }
}
