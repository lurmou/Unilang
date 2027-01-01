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
    /// 原文含换行（真换行或 `\n`），译文换行数量不一致。
    NewlineCount,
    /// 译文出现连续退化复读（如模型死循环输出重复字词）。
    Repetition,
    /// 译文中残留整段未翻译的原文英文短语。
    ForeignResidual,
    /// 译文包含原文没有的零宽字符或非法控制字符。
    InvisibleChar,
    /// 原文含首尾空格（常见于游戏 UI 拼接），译文丢失了该空白。
    EdgeWhitespace,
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
            Kind::NewlineCount => "newline-count",
            Kind::Repetition => "repetition",
            Kind::ForeignResidual => "foreign-residual",
            Kind::InvisibleChar => "invisible-char",
            Kind::EdgeWhitespace => "edge-whitespace",
        }
    }

    fn default_severity(self) -> Severity {
        match self {
            Kind::DuplicateKey | Kind::PlaceholderMismatch | Kind::TermForbidden => Severity::Error,
            Kind::MissingKey | Kind::OrphanKey | Kind::EmptyTranslation | Kind::TermMissing => {
                Severity::Warning
            }
            Kind::RealNewline
            | Kind::NewlineCount
            | Kind::Repetition
            | Kind::ForeignResidual
            | Kind::InvisibleChar
            | Kind::EdgeWhitespace => Severity::Warning,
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
    // 多个模式可命中同一占位符的内外层（如 app-json 的 `{{name}}` 同时被
    // `\{\{[^}]+\}\}` 与 `\{[A-Za-z0-9_]+\}` 命中内层 `{name}`）。
    // 与遮罩层同一口径：先出现者优先、同起点取更长者，重叠命中只算一次，
    // 否则一个占位符会被计成两个，detail 也会报出原文里不存在的内层形态。
    let mut hits: Vec<(usize, usize, &str)> = pats
        .iter()
        .flat_map(|re| re.find_iter(text))
        .filter(|h| h.end() > h.start())
        .map(|h| (h.start(), h.end(), h.as_str()))
        .collect();
    hits.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
    let mut m = BTreeMap::new();
    let mut covered_until = 0;
    for (start, end, hit) in hits {
        if start < covered_until {
            continue;
        }
        covered_until = end;
        *m.entry(hit.to_owned()).or_insert(0) += 1;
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

fn is_invisible_or_ctrl(c: char) -> bool {
    // U+2060 WORD JOINER 与已收的 U+FEFF 同属零宽格式符（FEFF 的
    // 现代替代），漏收会让它成为唯一能混进译文的零宽字符。控制符
    // 用 char::is_control 的 Cc 全集（00-1F + 7F-9F）：此前只认
    // <0x20，DEL 与 C1 区（NEL、CSI 等）全漏，check 不报、autofix
    // 不剔。双向控制符（202A-202E、2066-2069、200E/200F）不在此列：
    // RTL 译文有合法用途，收紧须单独决策。
    matches!(
        c,
        '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{2060}' | '\u{FEFF}' | '\u{00AD}'
    ) || (c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
}

/// 译文相对原文多出的不可见字符（按字符取多重集差，码点升序）。
///
/// 不能用「原文含任一不可见字符就整条放过」：原文带 ZWJ（emoji 序列）或
/// ZWSP 时，译文新增的控制字符（如 BEL、NUL）或其他零宽字符会被一并
/// 放过。原文同字符同数量是健康形态（原样保留），译文更少也不报。
fn excess_invisible(source: &str, target: &str) -> Vec<(char, usize)> {
    let mut counts: BTreeMap<char, isize> = BTreeMap::new();
    for c in target.chars().filter(|&c| is_invisible_or_ctrl(c)) {
        *counts.entry(c).or_insert(0) += 1;
    }
    for c in source.chars().filter(|&c| is_invisible_or_ctrl(c)) {
        *counts.entry(c).or_insert(0) -= 1;
    }
    counts
        .into_iter()
        .filter(|&(_, n)| n > 0)
        .map(|(c, n)| (c, n as usize))
        .collect()
}

/// 安全自动修整译文中的无害格式问题：
/// 1) 剔除原文没有的零宽/控制字符；
/// 2) 原文无真换行时，把译文中的真换行写成字面 `\n`；
/// 3) 补齐原文自带的首尾单个空格（常用于游戏 UI 拼接）。
///
/// 有实际改动且修整后非空时返回 `Some(fixed)`。
pub fn autofix(source: &str, target: &str) -> Option<String> {
    // 与 excess_invisible 同一多重集口径：原文自带的不可见字符按原文
    // 数量保留（ZWJ 拼 emoji、ZWSP 断行），只剔除超出原文数量的部分。
    // 此前原文只要含任一不可见字符就整条不清理，check 报出的新增
    // BEL/NUL/多余 ZWSP 用 autofix 修不掉。
    let mut allowance: BTreeMap<char, usize> = BTreeMap::new();
    for c in source.chars().filter(|&c| is_invisible_or_ctrl(c)) {
        *allowance.entry(c).or_insert(0) += 1;
    }
    let mut s: String = target
        .chars()
        .filter(|&c| {
            if !is_invisible_or_ctrl(c) {
                return true;
            }
            match allowance.get_mut(&c) {
                Some(n) if *n > 0 => {
                    *n -= 1;
                    true
                }
                _ => false,
            }
        })
        .collect();
    if !source.contains('\n') && s.contains('\n') {
        s = s.replace("\r\n", "\\n").replace('\n', "\\n");
    }
    if source.starts_with(' ') && !s.starts_with(' ') {
        s.insert(0, ' ');
    }
    if source.ends_with(' ') && !s.ends_with(' ') {
        s.push(' ');
    }
    if s != target && !s.trim().is_empty() {
        Some(s)
    } else {
        None
    }
}

fn is_han(c: char) -> bool {
    matches!(c as u32, 0x4E00..=0x9FFF | 0x3400..=0x4DBF)
}

fn pangu_plain(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    let mut prev: Option<char> = None;
    for c in s.chars() {
        if let Some(p) = prev {
            let need_space = (is_han(p) && c.is_ascii_alphanumeric())
                || (p.is_ascii_alphanumeric() && is_han(c));
            if need_space {
                out.push(' ');
            }
        }
        out.push(c);
        prev = Some(c);
    }
    out
}

/// 中英文混排自动排版（盘古之白）：在汉字与英文字母/数字之间补单个半角空格，严格跳过占位符与富文本标签。
pub fn format_cjk_spacing(target: &str, placeholder_patterns: &[Regex]) -> Option<String> {
    let mut spans: Vec<(usize, usize)> = Vec::new();
    for re in placeholder_patterns {
        for m in re.find_iter(target) {
            spans.push((m.start(), m.end()));
        }
    }
    if let Ok(re_tag) = Regex::new(r"<[^>]+>|\[[^\]]+\]|\{[^}]+\}|\\[nrt]") {
        for m in re_tag.find_iter(target) {
            spans.push((m.start(), m.end()));
        }
    }
    spans.sort_by_key(|&(a, b)| (a, std::cmp::Reverse(b)));
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (a, b) in spans {
        if let Some(last) = merged.last_mut()
            && a <= last.1
        {
            last.1 = last.1.max(b);
            continue;
        }
        merged.push((a, b));
    }
    let mut out = String::with_capacity(target.len() + 8);
    let mut pos = 0;
    for (a, b) in merged {
        if a > pos {
            out.push_str(&pangu_plain(&target[pos..a]));
        }
        out.push_str(&target[a..b]);
        pos = b;
    }
    if pos < target.len() {
        out.push_str(&pangu_plain(&target[pos..]));
    }
    (out != target).then_some(out)
}

fn has_cjk(s: &str) -> bool {
    s.chars().any(|c| {
        matches!(
            c as u32,
            0x4E00..=0x9FFF | 0x3400..=0x4DBF | 0x3040..=0x30FF | 0xAC00..=0xD7AF
        )
    })
}

/// 检测连续退化复读：单字连复 >= 6 次，或 2..=12 字含字母/汉字片段连复 >= 4 次。
fn find_repetition(text: &str) -> Option<String> {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() < 6 {
        return None;
    }
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_alphanumeric() {
            let mut j = i + 1;
            while j < chars.len() && chars[j] == c {
                j += 1;
            }
            if j - i >= 6 {
                return Some(chars[i..i + 6].iter().collect());
            }
            i = j;
        } else {
            i += 1;
        }
    }
    let n = chars.len();
    for pat_len in 2..=12 {
        if pat_len * 4 > n {
            break;
        }
        let mut start = 0;
        while start + pat_len * 4 <= n {
            let pat = &chars[start..start + pat_len];
            if pat.iter().any(|c| c.is_alphabetic()) {
                let mut reps = 1;
                while start + (reps + 1) * pat_len <= n
                    && &chars[start + reps * pat_len..start + (reps + 1) * pat_len] == pat
                {
                    reps += 1;
                }
                if reps >= 4 {
                    let sample: String = pat.iter().collect();
                    return Some(format!("{sample}×{reps}"));
                }
            }
            start += 1;
        }
    }
    None
}

/// 检测中/日/韩译文中残留的整段原文英文（连续 >= 4 个英文单词且原样出现在原文中）。
///
/// 按词序列匹配最长的连续公共片段，而不是把整个英文 run 拼成字符串去
/// 原文里找子串：残留短语前混有专名等非原文英文词时，整 run 永远拼不中；
/// 原文词间是换行、双空格或标点时，单空格拼接同样拼不中。词的取舍与
/// 断行规则（单字母、数字、全大写缩写、占位符）与此前一致。
fn find_foreign_residual(source: &str, target: &str, pats: &[Regex]) -> Option<String> {
    if !has_cjk(target) {
        return None;
    }
    let mut cleaned = target.to_owned();
    for re in pats {
        // 占位符是断行符：换成哨兵而不是空格，否则它与周围空格拼成的
        // 纯空白间隔会被下面的分词当作普通标点间隔、不再断行。
        cleaned = re.replace_all(&cleaned, "\u{1}").into_owned();
    }
    let is_word_char = |c: char| c.is_ascii_alphanumeric() || c == '\'' || c == '-';
    let src_words: Vec<String> = source
        .split(|c: char| !is_word_char(c))
        .filter(|w| !w.is_empty())
        .map(|w| w.to_lowercase())
        .collect();
    if src_words.len() < 4 {
        return None;
    }
    // 原文 4-gram 索引：候选片段的起点只可能是 4-gram 命中的位置。
    let mut grams: HashMap<(&str, &str, &str, &str), Vec<usize>> = HashMap::new();
    for (i, w) in src_words.windows(4).enumerate() {
        grams
            .entry((w[0].as_str(), w[1].as_str(), w[2].as_str(), w[3].as_str()))
            .or_default()
            .push(i);
    }
    // 按词的字节区间分词，再看相邻词之间的间隔决定是否断行。不能用
    // split 逐分隔符切：连续分隔符（`, `、双空格、`: `）产生的空串
    // 会把 run 冲掉，残留短语连原文标点一起抄过来反而检不出。间隔
    // 里只有标点/空白时不断行；间隔含字母（中文、假名、西里尔字母
    // 等已译文本）或占位符哨兵时断行，被中文隔开的碎片不拼成一条。
    // 单字母、数字、全大写缩写词本身仍是断行符，与此前一致。
    let mut runs: Vec<Vec<&str>> = Vec::new();
    let mut run: Vec<&str> = Vec::new();
    let mut last_end: Option<usize> = None;
    let mut tokens: Vec<(usize, usize)> = Vec::new();
    let mut token_start: Option<usize> = None;
    for (i, c) in cleaned.char_indices() {
        if is_word_char(c) {
            if token_start.is_none() {
                token_start = Some(i);
            }
        } else if let Some(s) = token_start.take() {
            tokens.push((s, i));
        }
    }
    if let Some(s) = token_start {
        tokens.push((s, cleaned.len()));
    }
    for (start, end) in tokens {
        let raw = &cleaned[start..end];
        let letters = raw.chars().filter(|c| c.is_ascii_alphabetic()).count();
        let all_upper = letters > 0
            && raw
                .chars()
                .filter(|c| c.is_ascii_alphabetic())
                .all(|c| c.is_ascii_uppercase());
        if letters >= 2 && !all_upper {
            if !run.is_empty()
                && let Some(prev) = last_end
                && cleaned[prev..start]
                    .chars()
                    .any(|c| c.is_alphabetic() || c == '\u{1}')
            {
                runs.push(std::mem::take(&mut run));
            }
            run.push(raw);
        } else if !run.is_empty() {
            runs.push(std::mem::take(&mut run));
        }
        last_end = Some(end);
    }
    if !run.is_empty() {
        runs.push(run);
    }
    for run in runs {
        if run.len() < 4 {
            continue;
        }
        let lower: Vec<String> = run.iter().map(|w| w.to_lowercase()).collect();
        let (mut best_start, mut best_len) = (0, 0);
        for start in 0..=run.len() - 4 {
            let key = (
                lower[start].as_str(),
                lower[start + 1].as_str(),
                lower[start + 2].as_str(),
                lower[start + 3].as_str(),
            );
            let Some(positions) = grams.get(&key) else {
                continue;
            };
            for &pos in positions {
                let mut len = 4;
                while start + len < run.len()
                    && pos + len < src_words.len()
                    && lower[start + len] == src_words[pos + len]
                {
                    len += 1;
                }
                if len > best_len {
                    (best_start, best_len) = (start, len);
                }
            }
        }
        if best_len >= 4 {
            return Some(run[best_start..best_start + best_len].join(" "));
        }
    }
    None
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
        let s_nl = s.value.matches('\n').count() + s.value.matches("\\n").count();
        let t_nl = t.value.matches('\n').count() + t.value.matches("\\n").count();
        if s_nl > 0 && s_nl != t_nl {
            push(
                Kind::NewlineCount,
                &t.key,
                t.line,
                format!("换行数量与原文不一致（原文 {s_nl} 处，译文 {t_nl} 处）"),
            );
        }
        if t.value == s.value && s.value.chars().any(|c| c.is_ascii_alphabetic()) {
            push(Kind::SameAsSource, &t.key, t.line, "译文与原文相同".into());
            continue;
        }
        let excess = excess_invisible(&s.value, &t.value);
        if !excess.is_empty() {
            let listed = excess
                .iter()
                .map(|(c, n)| {
                    if *n > 1 {
                        format!("U+{:04X}×{n}", *c as u32)
                    } else {
                        format!("U+{:04X}", *c as u32)
                    }
                })
                .collect::<Vec<_>>()
                .join("、");
            push(
                Kind::InvisibleChar,
                &t.key,
                t.line,
                format!("译文含原文没有的零宽字符或控制字符：{listed}"),
            );
        }
        if let Some(rep) = find_repetition(&t.value)
            && find_repetition(&s.value).is_none()
        {
            push(
                Kind::Repetition,
                &t.key,
                t.line,
                format!("疑似模型退化复读：「{rep}」"),
            );
        }
        if let Some(phrase) = find_foreign_residual(&s.value, &t.value, placeholder_patterns) {
            push(
                Kind::ForeignResidual,
                &t.key,
                t.line,
                format!("疑似残留未翻外文：「{phrase}」"),
            );
        }
        let miss_lead = s.value.starts_with(' ') && !t.value.starts_with(' ');
        let miss_trail = s.value.ends_with(' ') && !t.value.ends_with(' ');
        if miss_lead || miss_trail {
            let which = match (miss_lead, miss_trail) {
                (true, true) => "首尾空格",
                (true, false) => "开头空格",
                (false, true) => "结尾空格",
                (false, false) => unreachable!(),
            };
            push(
                Kind::EdgeWhitespace,
                &t.key,
                t.line,
                format!("原文带{which}（可能用于界面拼接），译文缺失"),
            );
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
            is_override: false,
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

    #[test]
    fn nested_placeholder_patterns_count_once() {
        // app-json 的两条模式：`{{name}}` 的内层 `{name}` 不是第二个占位符。
        let pats = vec![
            Regex::new(r"\{\{[^}]+\}\}").unwrap(),
            Regex::new(r"\{[A-Za-z0-9_]+\}").unwrap(),
        ];
        assert_eq!(
            placeholders("Hello {{name}}", &pats),
            BTreeMap::from([("{{name}}".to_owned(), 1)])
        );
        // 相邻的单层与双层各算一个；重复出现按次数计。
        assert_eq!(
            placeholders("{a} {{b}} {{b}}", &pats),
            BTreeMap::from([
                ("{a}".to_owned(), 1),
                ("{{b}}".to_owned(), 2),
            ])
        );
        // 译文把双层写成单层仍是真不匹配，detail 只报真实形态。
        let src = vec![e("a", "Hello {{name}}", 1)];
        let tgt = vec![e("a", "你好 {name}", 1)];
        let f = check(&src, &tgt, &[], &pats, None, Options::default());
        assert_eq!(f.len(), 1);
        assert_eq!(f[0].kind, Kind::PlaceholderMismatch);
        assert!(f[0].detail.contains("{{name}}"), "{}", f[0].detail);
        // 健康对照：原样保留双层不报错。
        let tgt = vec![e("a", "你好 {{name}}", 1)];
        assert!(check(&src, &tgt, &[], &pats, None, Options::default()).is_empty());
    }

    #[test]
    fn catches_repetition_residual_invisible_and_edge_space() {
        let pats = vec![Regex::new(r"\{[a-z]+\}").unwrap()];
        let src = vec![
            e("rep", "Run away now!", 1),
            e(
                "res",
                "Warning: the reactor core is overheating right now.",
                2,
            ),
            e("inv", "Oxygen tank", 3),
            e("spc", "Damage: ", 4),
            e("ok", "Enable HUD Mk-IV {name}", 5),
        ];
        let tgt = vec![
            e("rep", "快跑快跑快跑快跑！", 1),
            e("res", "警告：the reactor core is overheating 现在。", 2),
            e("inv", "氧气\u{200B}罐", 3),
            e("spc", "伤害：", 4),
            e("ok", "启用 HUD Mk-IV {name}", 5),
        ];
        let f = check(&src, &tgt, &[], &pats, None, Options::default());
        let kinds: Vec<_> = f.iter().map(|f| (f.kind, f.key.as_str())).collect();
        assert!(kinds.contains(&(Kind::Repetition, "rep")));
        assert!(kinds.contains(&(Kind::ForeignResidual, "res")));
        assert!(kinds.contains(&(Kind::InvisibleChar, "inv")));
        assert!(kinds.contains(&(Kind::EdgeWhitespace, "spc")));
        assert!(!kinds.iter().any(|(_, k)| *k == "ok"));
    }

    #[test]
    fn foreign_residual_matches_subrun_and_source_word_boundaries() {
        let src = "Warning: the reactor core is overheating right now.";
        // 健康对照：残留短语在 run 开头，报出完整短语而非仅前四词。
        assert_eq!(
            find_foreign_residual(src, "警告：the reactor core is overheating 现在。", &[])
                .as_deref(),
            Some("the reactor core is overheating")
        );
        // 残留短语前混有非原文英文词（专名），仍须检出其后的原文片段。
        assert_eq!(
            find_foreign_residual(
                src,
                "警告 Alpha Bravo the reactor core is overheating 现在。",
                &[]
            )
            .as_deref(),
            Some("the reactor core is overheating")
        );
        // 原文词间是换行/双空格或标点，词序列相同即检出。
        assert_eq!(
            find_foreign_residual(
                "Warning: the reactor core\nis  overheating right now.",
                "警告：the reactor core is overheating 现在。",
                &[]
            )
            .as_deref(),
            Some("the reactor core is overheating")
        );
        assert_eq!(
            find_foreign_residual(
                "Status: reactor core, is overheating badly today.",
                "状态：reactor core is overheating badly 今天。",
                &[]
            )
            .as_deref(),
            Some("reactor core is overheating badly")
        );
        // 全大写缩写仍是断行符，其后的残留短语照常检出。
        assert_eq!(
            find_foreign_residual(src, "警告 HUD the reactor core is overheating 现在。", &[])
                .as_deref(),
            Some("the reactor core is overheating")
        );
        // 健康对照：只有三个原文词、或四个词并非原文片段，不报。
        assert_eq!(
            find_foreign_residual(src, "警告 Alpha the reactor core 现在。", &[]),
            None
        );
        assert_eq!(
            find_foreign_residual(src, "警告 Alpha Bravo Charlie Delta 现在。", &[]),
            None
        );
        assert_eq!(find_foreign_residual(src, "警告：反应堆核心现在过热。", &[]), None);
    }

    #[test]
    fn foreign_residual_survives_punctuation_gaps_but_not_translated_gaps() {
        // 残留短语连原文标点一起抄过来时，词间是连续分隔符（逗号+空格、
        // 双空格、冒号+空格、句号+换行）：此前 split 产生的空串把 run
        // 冲成两段、各不足四词，整段残留漏检。
        let src = "Warning: the reactor core, is overheating badly today.";
        for tgt in [
            "警告：the reactor core, is overheating badly 今天。",
            "警告：the  reactor core is overheating badly 今天。",
            "警告：the reactor: core is overheating badly 今天。",
            "警告：the reactor core.\nis overheating badly 今天。",
        ] {
            assert_eq!(
                find_foreign_residual(src, tgt, &[]).as_deref(),
                Some("the reactor core is overheating badly"),
                "{tgt}"
            );
        }
        // 健康对照：无标点、单个分隔符的既有形态结果不变。
        for tgt in [
            "警告：the reactor core is overheating badly 今天。",
            "警告：the reactor core,is overheating badly 今天。",
        ] {
            assert_eq!(
                find_foreign_residual(src, tgt, &[]).as_deref(),
                Some("the reactor core is overheating badly"),
                "{tgt}"
            );
        }
        // 被已译文本隔开的碎片不拼成一条：两段各两词、拼起来正好是
        // 原文四词序列，也不能报。西里尔字母间隔同理。
        assert_eq!(
            find_foreign_residual(src, "警告 the reactor 警告 core is 今天。", &[]),
            None
        );
        assert_eq!(
            find_foreign_residual(src, "警告 the reactor ядро core is 今天。", &[]),
            None
        );
        // 占位符仍是断行符：占位符两侧的碎片不合并。
        let pats = vec![Regex::new(r"\{[a-z]+\}").unwrap()];
        assert_eq!(
            find_foreign_residual(src, "警告 the reactor {name} core is 今天。", &pats),
            None
        );
        // 健康对照：三词短语与全大写断行不变。
        assert_eq!(
            find_foreign_residual(src, "警告 Alpha the reactor core 现在。", &[]),
            None
        );
        assert_eq!(
            find_foreign_residual(
                "Warning: the reactor core is overheating right now.",
                "警告 HUD the reactor core is overheating 现在。",
                &[]
            )
            .as_deref(),
            Some("the reactor core is overheating")
        );
    }

    #[test]
    fn invisible_char_compares_multiset_not_any() {
        // 原文含任一不可见字符不再整条放过：新增的其他字符、或同字符
        // 超出原文数量，都要报；同字符同数量与译文更少是健康形态。
        let src = vec![
            e("same-zwj", "crew \u{1F468}\u{200D}\u{1F469}", 1),
            e("fewer", "a\u{200B}\u{200B}b", 2),
            e("none", "Oxygen", 3),
            e("extra-bel", "a\u{200B}b", 4),
            e("bel-only", "a\u{200B}b", 5),
            e("extra-zwsp", "a\u{200D}b", 6),
            e("more-same", "a\u{200B}b", 7),
            e("nul", "hy\u{00AD}phen", 8),
            e("wj", "Oxygen", 9),
            e("del-c1", "Oxygen", 10),
            e("wj-same", "a\u{2060}b", 11),
            e("wj-more", "a\u{2060}b", 12),
        ];
        let tgt = vec![
            e("same-zwj", "船员 \u{1F468}\u{200D}\u{1F469}", 1),
            e("fewer", "甲\u{200B}乙", 2),
            e("none", "氧气", 3),
            e("extra-bel", "甲\u{200B}乙\u{0007}", 4),
            e("bel-only", "甲\u{0007}乙", 5),
            e("extra-zwsp", "甲\u{200D}乙\u{200B}\u{200B}\u{200B}", 6),
            e("more-same", "甲\u{200B}乙\u{200B}丙\u{200B}", 7),
            e("nul", "连\u{0000}字", 8),
            e("wj", "氧\u{2060}气", 9),
            e("del-c1", "氧\u{007F}气\u{0085}体\u{009B}", 10),
            e("wj-same", "甲\u{2060}乙", 11),
            e("wj-more", "甲\u{2060}乙\u{2060}丙", 12),
        ];
        let f = check(&src, &tgt, &[], &[], None, Options::default());
        let keys: Vec<_> = f
            .iter()
            .filter(|x| x.kind == Kind::InvisibleChar)
            .map(|x| x.key.as_str())
            .collect();
        assert_eq!(
            keys,
            vec![
                "extra-bel", "bel-only", "extra-zwsp", "more-same", "nul", "wj", "del-c1",
                "wj-more",
            ]
        );
        let detail = |key: &str| {
            f.iter()
                .find(|x| x.kind == Kind::InvisibleChar && x.key == key)
                .unwrap()
                .detail
                .clone()
        };
        assert!(detail("extra-bel").contains("U+0007"), "{}", detail("extra-bel"));
        assert!(
            detail("extra-zwsp").contains("U+200B×3"),
            "{}",
            detail("extra-zwsp")
        );
        assert!(
            detail("more-same").contains("U+200B×2"),
            "{}",
            detail("more-same")
        );
        // 健康对照：tab/真换行不在不可见集内，不因数量差误报。
        assert!(excess_invisible("a b", "甲\t乙\n丙").is_empty());
    }

    #[test]
    fn autofix_cleans_invisible_real_newline_and_edge_space() {
        assert_eq!(
            autofix("Damage: ", "伤\u{200B}害：\n下一行").as_deref(),
            Some("伤害：\\n下一行 ")
        );
        assert_eq!(autofix("Hello", "你好"), None);
    }

    #[test]
    fn autofix_removes_only_excess_invisible() {
        // 原文含不可见字符时只剔除超出部分，与 check 的多重集口径一致：
        // 新增的其他字符、同字符超量都要修掉，原文数量内的原样保留。
        for (src, tgt, want) in [
            ("a\u{200B}b", "甲\u{200B}乙\u{0007}", "甲\u{200B}乙"),
            (
                "crew \u{1F468}\u{200D}\u{1F469}",
                "船员 \u{1F468}\u{200D}\u{1F469}\u{0007}",
                "船员 \u{1F468}\u{200D}\u{1F469}",
            ),
            ("a\u{200B}b", "甲\u{200B}乙\u{200B}丙\u{200B}", "甲\u{200B}乙丙"),
            ("hy\u{00AD}phen", "连\u{0000}字", "连字"),
            ("Oxygen", "氧\u{200B}气", "氧气"),
            ("Oxygen", "氧\u{2060}气\u{007F}\u{0085}\u{009B}", "氧气"),
            ("a\u{2060}b", "甲\u{2060}乙\u{2060}丙", "甲\u{2060}乙丙"),
        ] {
            assert_eq!(autofix(src, tgt).as_deref(), Some(want), "{src:?} / {tgt:?}");
        }
        // 健康对照：同字符同数量、译文更少都不动。
        assert_eq!(autofix("a\u{200B}b", "甲\u{200B}乙"), None);
        assert_eq!(autofix("a\u{200B}\u{200B}b", "甲\u{200B}乙"), None);
        assert_eq!(autofix("a\u{2060}b", "甲\u{2060}乙"), None);
    }

    #[test]
    fn format_cjk_spacing_preserves_placeholders_and_tags() {
        let pats = vec![Regex::new(r"\{[a-z0-9_]+\}").unwrap()];
        assert_eq!(
            format_cjk_spacing("造成50点<color=#ff5555>Oxygen</color>伤害{0}秒", &pats).as_deref(),
            Some("造成 50 点<color=#ff5555>Oxygen</color>伤害{0}秒")
        );
        assert_eq!(format_cjk_spacing("造成 50 点伤害", &pats), None);
    }
}
