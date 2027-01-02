//! 术语库（架构文档 §7）：术语模型、分层覆盖、原文命中、译文合规检查、候选提取、CSV/TBX 交换。
//! 不碰数据库；存储在 `unilang-store`。

pub mod io;

use std::collections::{BTreeMap, HashMap};
use std::ops::Range;

use aho_corasick::{AhoCorasick, AhoCorasickBuilder};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Term {
    pub source: String,
    /// 候选术语可以没有译文。
    pub target: String,
    pub pos: Option<String>,
    pub note: Option<String>,
    /// 禁用译法：译文里出现即报错。
    pub forbidden: Vec<String>,
    pub case_sensitive: bool,
    pub approved: bool,
}

impl Term {
    pub fn new(source: impl Into<String>, target: impl Into<String>) -> Term {
        Term {
            source: source.into(),
            target: target.into(),
            pos: None,
            note: None,
            forbidden: Vec::new(),
            case_sensitive: false,
            approved: true,
        }
    }

    /// 参与匹配与检查的条件：已确认且有译文。
    pub fn active(&self) -> bool {
        self.approved && !self.target.trim().is_empty() && !self.source.trim().is_empty()
    }

    /// Term identity for layering and deduplication: case-sensitive terms
    /// keep their exact (trimmed) spelling, insensitive terms fold case.
    /// Every consumer that deduplicates terms must use this key rather
    /// than folding the source itself, or coexisting sensitive and
    /// insensitive terms with the same spelling collapse into one.
    pub fn identity_key(&self) -> (bool, String) {
        // 与 Matcher 的 trim 口径一致：首尾空白不算另一条术语，否则
        // 分层覆盖会因空白形态不同而漏掉。敏感标记必须进键：敏感术语
        // 的拼写恰好等于折叠形态（全小写 `core`）或与宽层不敏感术语
        // 同拼写（`Core`）时，只用拼写/折叠串作键会与宽层撞键——
        // 窄层敏感本应只覆盖同一形态、宽层继续管其余形态，撞键却把
        // 宽层整条顶掉，其余大小写形态再也查不到。
        if self.case_sensitive {
            (true, self.source.trim().to_owned())
        } else {
            (false, fold_case(self.source.trim()))
        }
    }
}

/// 大小写折叠口径：逐字符 Unicode 小写，另把希腊语词尾 sigma `ς`
/// 折成 `σ`（Unicode CaseFold 口径）。`str::to_lowercase` 对词尾 `Σ`
/// 给出 `ς`、对已是小写的 `ς` 保持不变，逐字符折叠则统一成 `σ`，
/// 这样 `ΟΔΟΣ` / `Οδος` / `οδος` 三种写法互相命中。分层覆盖、精确
/// 索引、原文命中与译文检查共用这一口径，不能各用一套：此前命中走
/// Aho-Corasick 的 ASCII 大小写不敏感，非 ASCII 术语（如法语
/// `Énergie`、俄语 `Энергия`）在异大小写文本里命不中，而精确查找
/// 却能命中，术语注入与合规检查静默漏报。注意这不是完整 CaseFold：
/// `ß` 不折成 `ss`，与既有精确索引的小写口径保持一致。
fn fold_char(c: char) -> std::char::ToLowercase {
    if c == 'ς' {
        'σ'.to_lowercase()
    } else {
        c.to_lowercase()
    }
}

/// 折叠文本逐字符的（折叠起点， 原文起点， 原文终点）偏移表。
type FoldSpans = Vec<(usize, usize, usize)>;

fn fold_case(s: &str) -> String {
    s.chars().flat_map(fold_char).collect()
}

/// 分层覆盖：`layers` 从宽到窄（全局 → 游戏 → mod → 文件），同一原文以更窄的层为准。
pub fn resolve(layers: &[Vec<Term>]) -> Vec<Term> {
    let mut map: BTreeMap<(bool, String), Term> = BTreeMap::new();
    for layer in layers {
        for t in layer {
            if !t.case_sensitive {
                // 不敏感术语覆盖全部大小写形态：更宽层里同名的大小写
                // 敏感术语（key 带原样大小写）也必须被它取代，否则
                // Matcher 对原样大小写文本仍命中宽层术语，窄层覆盖
                // 只对其他大小写形态生效。反之窄层敏感术语只覆盖
                // 同一形态，宽层不敏感术语继续管其余形态，两者共存。
                let lower = fold_case(t.source.trim());
                map.retain(|_, existing| fold_case(existing.source.trim()) != lower);
            }
            map.insert(t.identity_key(), t.clone());
        }
    }
    map.into_values().collect()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub term: usize,
    pub range: Range<usize>,
}

/// 原文里的术语命中器。最长优先、整词匹配，自动带上英文复数（-s / -es）；
/// 同时维护 O(1) 整条精确索引供术语直出短路使用。
pub struct Matcher {
    terms: Vec<Term>,
    ac: Option<AhoCorasick>,
    /// 全部模式（原样 + 复数形态），大小写敏感校验要认词干变化的复数。
    pats: Vec<String>,
    /// 模式下标 → 术语下标。
    owner: Vec<usize>,
    /// 原样大小写精确索引（`source.trim()` → `terms` 下标）。
    exact_map: HashMap<String, usize>,
    /// 大小写不敏感精确索引（仅收录 `!case_sensitive` 术语）。
    lower_map: HashMap<String, usize>,
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// 不用空格分词的文字（汉字、假名、泰文、老挝文、高棉文、缅文）：
/// 整句没有词间分隔，术语在句中必然与同文字字符相邻。这类字符在
/// Rust 里同为 alphanumeric，若按整词边界一律拦截，汉字/假名术语
/// 在整句原文里永远命不中（译文侧 `contains` 已是子串语义、相邻
/// 汉字算边界，原文侧须同口径）。韩文有空格分词，不在此列。
fn spaceless_script(c: char) -> bool {
    matches!(c,
        '\u{3400}'..='\u{4dbf}'
        | '\u{4e00}'..='\u{9fff}'
        | '\u{f900}'..='\u{faff}'
        | '\u{20000}'..='\u{2fa1f}'
        | '\u{3040}'..='\u{30ff}'
        | '\u{31f0}'..='\u{31ff}'
        | '\u{ff66}'..='\u{ff9d}'
        | '\u{0e00}'..='\u{0eff}'
        | '\u{1780}'..='\u{17ff}'
        | '\u{1000}'..='\u{109f}')
}

/// 命中一侧的边界是否成立：相邻字符不是词字符、是无空格文字字符，
/// 或术语该侧边缘本身是无空格文字字符（文字系统切换即边界，如
/// 「使用Bus终端」「open存储终端」）时成立；只有相邻与边缘同为
/// 有空格文字的词字符（拉丁/西里尔/希腊字母、数字、下划线）时
/// 才拦截，Busy / Bus2 / my_bus / 使用Business终端 仍不命中。
/// 无空格文字改为子串语义后复合词内含术语也会命中（「终端」命中
/// 「终端机」），与译文侧现有子串口径一致，是无空格文字的固有取舍。
fn boundary_ok(adjacent: Option<char>, edge: Option<char>) -> bool {
    match adjacent {
        None => true,
        Some(c) => {
            !is_word(c) || spaceless_script(c) || edge.is_some_and(spaceless_script)
        }
    }
}

/// 词干变化的英文复数形态（在 -s / -es 之外补充）：
/// - 辅音 + y → ies（Battery → Batteries、City → Cities）。元音 + y
///   只加 -s（Day → Days），已有 -s 模式覆盖，不生成 ies。
/// - 常见 f / fe → ves 的词（Knife → Knives、Wolf → Wolves）。这条
///   规则例外很多（Chief → Chiefs、Safe → Safes，且 saves 是常用
///   动词），不能对所有 f / fe 结尾一律生成，只认已知词表，例外词
///   继续靠 -s 模式命中。
///   多词术语只变最后一个词（Storage Battery → Storage Batteries）；
///   末词全大写时后缀也大写（BATTERY → BATTERIES），供大小写敏感
///   校验按模式原文比对。
fn stem_change_plurals(s: &str) -> Vec<String> {
    const VES_WORDS: &[&str] = &[
        "calf", "dwarf", "elf", "half", "hoof", "knife", "leaf", "life", "loaf", "scarf", "self",
        "shelf", "thief", "wharf", "wife", "wolf",
    ];
    let last_word_start = s.rfind(|c: char| !c.is_ascii_alphabetic()).map_or(0, |i| {
        i + s[i..].chars().next().map_or(0, char::len_utf8)
    });
    let last_word = &s[last_word_start..];
    let lower = last_word.to_ascii_lowercase();
    let suffix = |lower_suffix: &'static str, upper_suffix: &'static str| -> &'static str {
        if last_word.len() > 1 && last_word.chars().all(|c| c.is_ascii_uppercase()) {
            upper_suffix
        } else {
            lower_suffix
        }
    };
    let mut out = Vec::new();
    let bytes = lower.as_bytes();
    if bytes.len() >= 2 && lower.ends_with('y') {
        let prev = bytes[bytes.len() - 2] as char;
        if prev.is_ascii_alphabetic() && !"aeiou".contains(prev) {
            out.push(format!("{}{}", &s[..s.len() - 1], suffix("ies", "IES")));
        }
    }
    if VES_WORDS.contains(&lower.as_str()) {
        let stem_len = if lower.ends_with("fe") {
            s.len() - 2
        } else {
            s.len() - 1
        };
        out.push(format!("{}{}", &s[..stem_len], suffix("ves", "VES")));
    }
    out
}

fn is_all_caps_acronym(s: &str) -> bool {
    !s.contains(char::is_whitespace)
        && s.chars().any(|c| c.is_ascii_uppercase())
        && s.chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

/// 判断条目是否允许走「整条术语精确直出」短路（供 `unilang-ops` 与 `v1_units_translate` 共用）。
pub fn eligible_for_glossary_exact(
    source: &str,
    field_type: Option<&str>,
    has_placeholders: bool,
) -> bool {
    if has_placeholders {
        return false;
    }
    if let Some(ft) = field_type {
        let lower = ft.to_ascii_lowercase();
        if lower.contains("dialogue")
            || lower.contains("description")
            || lower.contains("lore")
            || lower.contains("book")
        {
            return false;
        }
    }
    let trimmed = source.trim();
    if trimmed.chars().count() < 3 || trimmed.contains('\n') || trimmed.contains('\r') {
        return false;
    }
    !matches!(
        trimmed.chars().last(),
        Some('.' | '!' | '?' | '。' | '！' | '？')
    )
}

impl Matcher {
    pub fn new(terms: Vec<Term>) -> Matcher {
        let terms: Vec<Term> = terms.into_iter().filter(Term::active).collect();
        let mut pats = Vec::new();
        let mut owner = Vec::new();
        let mut exact_map = HashMap::with_capacity(terms.len());
        let mut lower_map = HashMap::with_capacity(terms.len());
        for (i, t) in terms.iter().enumerate() {
            let s = t.source.trim();
            // 同拼写的敏感与不敏感术语共存时（分层覆盖的合法形态），
            // 原样大小写必须命中敏感条目，不能被后插入的不敏感条目
            // 覆盖——exact 与 find/relevant 对同一文本须给出同一术语。
            // 同敏感度的重复条目仍后者胜（与此前一致）。
            let prev: Option<usize> = exact_map.get(s).copied();
            if !(prev.is_some_and(|p| terms[p].case_sensitive) && !t.case_sensitive) {
                exact_map.insert(s.to_owned(), i);
            }
            if !t.case_sensitive {
                lower_map.insert(fold_case(s), i);
            }
            pats.push(s.to_owned());
            owner.push(i);
            if s.chars().last().is_some_and(|c| c.is_ascii_alphabetic()) {
                for suffix in ["s", "es"] {
                    pats.push(format!("{s}{suffix}"));
                    owner.push(i);
                }
                for plural in stem_change_plurals(s) {
                    pats.push(plural);
                    owner.push(i);
                }
            }
        }
        let ac = (!pats.is_empty()).then(|| {
            // 模式先按 fold_case 折叠、find 时文本同样折叠，大小写不敏感
            // 覆盖非 ASCII 字母；Aho-Corasick 自带的 ascii_case_insensitive
            // 只认 A-Z，法语/俄语/希腊语术语异大小写会漏命中。大小写敏感
            // 术语在 find 里按原文逐字复核，不受折叠影响。
            // Standard 语义才能枚举重叠匹配：最长匹配被整词/大小写过滤掉时，
            // 还要能回退到它内部或同起点的较短合法术语（见 find）。
            let folded: Vec<String> = pats.iter().map(|p| fold_case(p)).collect();
            AhoCorasickBuilder::new()
                .build(&folded)
                .expect("术语模式构建失败")
        });
        Matcher {
            terms,
            ac,
            pats,
            owner,
            exact_map,
            lower_map,
        }
    }

    /// O(1) 整条精确查找：原样大小写优先，再回退到大小写不敏感；
    /// 尊重 `case_sensitive`，不做复数/冠词剥离，且跳过长度 < 3 或全大写缩写。
    pub fn exact(&self, source: &str) -> Option<&Term> {
        let trimmed = source.trim();
        if trimmed.chars().count() < 3 || is_all_caps_acronym(trimmed) {
            return None;
        }
        if let Some(&idx) = self.exact_map.get(trimmed) {
            return Some(&self.terms[idx]);
        }
        let lower = fold_case(trimmed);
        self.lower_map.get(&lower).map(|&idx| &self.terms[idx])
    }

    pub fn terms(&self) -> &[Term] {
        &self.terms
    }

    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }

    pub fn find(&self, text: &str) -> Vec<Hit> {
        let Some(ac) = &self.ac else {
            return Vec::new();
        };
        // 先收集全部重叠匹配并逐个过滤，再按最左-最长贪心选不重叠子集。
        // 若先用 leftmost-longest 取不重叠匹配再过滤，被过滤掉的最长匹配
        // 已经消费了它覆盖的文本，内部/同起点的较短合法术语会被静默吞掉
        // （如大小写敏感的 "Storage Bus" 未命中时，"Bus" 也查不到）。
        // 文本按 fold_case 折叠后搜索，命中区间再映射回原文偏移。
        // 折叠可能改变字节长度（`İ` 折成 `i` + 组合点），逐字符记录
        // （折叠起点， 原文起点， 原文终点）；命中起止必须落在字符
        // 边界上，落在展开内部的命中（如术语 `i` 命中 `İ` 的前半）
        // 不是真命中，跳过。纯 ASCII 文本折叠等长，偏移即恒等。
        let (norm, spans): (String, Option<FoldSpans>) = if text.is_ascii() {
            (text.to_ascii_lowercase(), None)
        } else {
            let mut norm = String::with_capacity(text.len());
            let mut spans = Vec::new();
            for (orig_start, c) in text.char_indices() {
                spans.push((norm.len(), orig_start, orig_start + c.len_utf8()));
                norm.extend(fold_char(c));
            }
            (norm, Some(spans))
        };
        let orig_range = |s: usize, e: usize| -> Option<(usize, usize)> {
            let Some(spans) = &spans else {
                return Some((s, e));
            };
            let si = spans.partition_point(|&(ns, _, _)| ns < s);
            if spans.get(si).map(|x| x.0) != Some(s) {
                return None;
            }
            let ei = spans.partition_point(|&(ns, _, _)| ns < e);
            if ei == 0 || spans.get(ei).map_or(norm.len(), |x| x.0) != e {
                return None;
            }
            Some((spans[si].1, spans[ei - 1].2))
        };
        let mut cand: Vec<(usize, usize, usize, usize)> = Vec::new();
        for m in ac.find_overlapping_iter(&norm) {
            let Some((s, e)) = orig_range(m.start(), m.end()) else {
                continue;
            };
            let before_ok = boundary_ok(
                text[..s].chars().next_back(),
                text[s..e].chars().next(),
            );
            let after_ok = boundary_ok(
                text[e..].chars().next(),
                text[s..e].chars().next_back(),
            );
            if !before_ok || !after_ok {
                continue;
            }
            let ti = self.owner[m.pattern().as_usize()];
            let t = &self.terms[ti];
            // 大小写敏感：命中须与术语原文同大小写。-s / -es 复数以原文
            // 开头；词干变化复数（Batteries / Knives）不以原文开头，
            // 改与生成模式原文逐字比对。
            if t.case_sensitive
                && !text[s..e].starts_with(t.source.trim())
                && text[s..e] != self.pats[m.pattern().as_usize()]
            {
                continue;
            }
            cand.push((s, e, ti, m.pattern().as_usize()));
        }
        // 同起点同终点时敏感术语优先于不敏感术语（同拼写共存时原样
        // 大小写归敏感条目），不靠 terms 的传入顺序决定胜负。
        cand.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then(b.1.cmp(&a.1))
                .then(self.terms[b.2].case_sensitive.cmp(&self.terms[a.2].case_sensitive))
                .then(a.3.cmp(&b.3))
        });
        let mut out = Vec::new();
        let mut covered_until = 0;
        for (s, e, ti, _) in cand {
            if s >= covered_until {
                covered_until = e;
                out.push(Hit {
                    term: ti,
                    range: s..e,
                });
            }
        }
        out
    }

    /// 原文命中的术语（去重，按首次出现顺序）。用于给 LLM 注入相关术语。
    pub fn relevant(&self, text: &str) -> Vec<&Term> {
        let mut seen = std::collections::HashSet::new();
        self.find(text)
            .into_iter()
            .filter(|h| seen.insert(h.term))
            .map(|h| &self.terms[h.term])
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Violation {
    /// 原文出现术语，译文没用规定译法。
    Missing { source: String, expected: String },
    /// 译文用了禁用译法。
    Forbidden {
        source: String,
        used: String,
        expected: String,
    },
}

fn contains(hay: &str, needle: &str) -> bool {
    // 译文侧与原文侧 `find` 同一整词口径：大小写折叠后逐处查找，
    // 两侧边界走 `boundary_ok`（相邻无空格文字或针边缘为无空格
    // 文字即边界，相邻其他字母数字/下划线拦截）。此前 ASCII 针只
    // 拦 ASCII 相邻字符、非 ASCII 针纯子串：规定译法 "Bus" 会被
    // "Busé"/"ΩBus" 冒充，法语 "Énergie" 会被 "Énergies" 冒充，
    // 禁用译法同理误报。针首/尾是非词字符（如 "C++"、".NET"）时
    // 该侧不要求边界，保持原有子串语义；汉字针边缘为无空格文字，
    // 子串语义不变（"核心" 仍命中 "反应堆核心"）。
    let hay = fold_case(hay);
    let needle = fold_case(needle);
    if needle.is_empty() {
        return true;
    }
    let first = needle.chars().next();
    let last = needle.chars().next_back();
    let mut from = 0;
    while let Some(off) = hay[from..].find(&needle) {
        let start = from + off;
        let end = start + needle.len();
        let before_ok = !first.is_some_and(is_word)
            || boundary_ok(hay[..start].chars().next_back(), first);
        let after_ok =
            !last.is_some_and(is_word) || boundary_ok(hay[end..].chars().next(), last);
        if before_ok && after_ok {
            return true;
        }
        // 按首字符字节长推进：+1 会落在多字节字符内部，下轮切片 panic。
        from = start + hay[start..].chars().next().map_or(1, |c| c.len_utf8());
    }
    false
}

fn contains_outside_canonical(hay: &str, needle: &str, canonical: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    if canonical.is_empty() || !contains(canonical, needle) {
        return contains(hay, needle);
    }
    // Strip occurrences of the canonical target first so a forbidden substring
    // contained inside the canonical translation itself never triggers a false
    // positive (while standalone wrong occurrences elsewhere still do).
    // 擦除必须与 contains 同一 fold_case 口径：此前非 ASCII 规定译法
    // 走精确大小写 replace，译文写异大小写形态（energy核心、
    // ÉNERGIE CORE）时 contains 判定规定译法在场、擦除却擦不掉，
    // 禁用词在规定译法内部被误报 Forbidden。折叠后擦除再交给
    // contains（其内部再折叠为恒等），ASCII/非 ASCII 一条路径。
    // 擦除不查词边界是既有语义（规定译法作更长词子串时也擦），
    // 本次不改变。
    let scrubbed = fold_case(hay).replace(&fold_case(canonical), " ");
    contains(&scrubbed, needle)
}

/// 检查一条译文是否遵守术语。
pub fn check(m: &Matcher, source: &str, target: &str) -> Vec<Violation> {
    let mut out = Vec::new();
    for t in m.relevant(source) {
        for f in &t.forbidden {
            if !f.is_empty() && contains_outside_canonical(target, f, &t.target) {
                out.push(Violation::Forbidden {
                    source: t.source.clone(),
                    used: f.clone(),
                    expected: t.target.clone(),
                });
            }
        }
        if !contains(target, &t.target) {
            out.push(Violation::Missing {
                source: t.source.clone(),
                expected: t.target.clone(),
            });
        }
    }
    out
}

const STOP: &[&str] = &[
    "The", "A", "An", "This", "That", "These", "Those", "It", "If", "When", "You", "Your", "We",
    "Our", "In", "On", "At", "To", "For", "Of", "With", "And", "Or", "Not", "No", "Yes", "Is",
    "Are", "Be", "Can", "Will", "All", "Any", "Each", "Use", "Press", "Click", "Select", "Open",
    "Close",
];

/// 候选术语提取：统计连续的首字母大写词（1–3 个词），出现 ≥ `min_count` 次的作为候选。
/// 句首单词不计（句首本来就大写）。结果按次数降序。
pub fn extract_candidates<'a>(
    texts: impl IntoIterator<Item = &'a str>,
    min_count: usize,
) -> Vec<(String, usize)> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for text in texts {
        for sentence in text.split(['.', '!', '?', '\n', ':', ';']) {
            let words: Vec<&str> = sentence
                .split(|c: char| !(c.is_alphanumeric() || c == '-' || c == '\''))
                .filter(|w| !w.is_empty())
                .collect();
            let cap =
                |w: &str| w.chars().next().is_some_and(|c| c.is_uppercase()) && !STOP.contains(&w);
            let mut i = 0;
            while i < words.len() {
                if i > 0 && cap(words[i]) || (i == 0 && cap(words[i]) && words.len() == 1) {
                    let mut j = i;
                    while j < words.len() && j - i < 3 && cap(words[j]) {
                        j += 1;
                    }
                    for end in i + 1..=j {
                        *counts.entry(words[i..end].join(" ")).or_insert(0) += 1;
                    }
                    i = j.max(i + 1);
                } else {
                    i += 1;
                }
            }
        }
    }
    let mut v: Vec<_> = counts
        .into_iter()
        .filter(|(_, n)| *n >= min_count)
        .collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    fn m(terms: Vec<Term>) -> Matcher {
        Matcher::new(terms)
    }

    #[test]
    fn longest_whole_word_with_plurals() {
        let mt = m(vec![
            Term::new("Storage Bus", "存储总线"),
            Term::new("Bus", "总线"),
            Term::new("Drive", "驱动器"),
        ]);
        let hits: Vec<_> = mt
            .find("Connect storage buses and Drives, not a Busy drivex")
            .into_iter()
            .map(|h| mt.terms()[h.term].source.clone())
            .collect();
        assert_eq!(hits, vec!["Storage Bus", "Drive"]);
    }

    #[test]
    fn stem_change_plurals_match() {
        // 辅音 + y → ies、已知 f / fe → ves：此前只有 -s / -es 模式，
        // Batteries / Knives 等正确复数零命中，术语注入与合规检查漏报。
        let mt = m(vec![
            Term::new("Battery", "电池"),
            Term::new("Storage Battery", "蓄电池"),
            Term::new("Knife", "小刀"),
            Term::new("Wolf", "狼"),
            Term::new("Leaf", "叶子"),
        ]);
        let hits: Vec<_> = mt
            .find("Batteries, Storage Batteries, Knives, Wolves and Leaves")
            .into_iter()
            .map(|h| mt.terms()[h.term].source.clone())
            .collect();
        assert_eq!(
            hits,
            vec!["Battery", "Storage Battery", "Knife", "Wolf", "Leaf"]
        );
        // 健康对照：元音 + y 只加 -s、例外词只加 -s、saves 不是 Safe 的
        // 复数（动词 saves 不能误报保险箱术语），原有复数不变。
        let mt = m(vec![
            Term::new("Day", "天"),
            Term::new("Chief", "首领"),
            Term::new("Safe", "保险箱"),
            Term::new("Bus", "总线"),
        ]);
        let hits: Vec<_> = mt
            .find("Days, Chiefs, Buses; he saves the game")
            .into_iter()
            .map(|h| mt.terms()[h.term].source.clone())
            .collect();
        assert_eq!(hits, vec!["Day", "Chief", "Bus"]);
        // 大小写敏感术语的词干变化复数按模式原文认：同大小写命中，
        // 全小写不命中。
        let mut t = Term::new("Battery", "电池");
        t.case_sensitive = true;
        let mt = m(vec![t]);
        assert_eq!(mt.find("Batteries included").len(), 1);
        assert!(mt.find("batteries included").is_empty());
    }

    #[test]
    fn case_sensitive_term() {
        let mut t = Term::new("XE", "XE");
        t.case_sensitive = true;
        let mt = m(vec![t]);
        assert_eq!(mt.find("XE and xe").len(), 1);
    }

    #[test]
    fn check_missing_and_forbidden() {
        let mut t = Term::new("Power Core", "能源核心");
        t.forbidden = vec!["动力核心".into()];
        let mt = m(vec![t, Term::new("Terminal", "终端")]);
        assert!(check(&mt, "Power Core terminal", "能源核心终端").is_empty());
        let v = check(&mt, "Power Cores", "动力核心");
        assert_eq!(v.len(), 2);
        assert!(matches!(v[0], Violation::Forbidden { .. }));
        assert!(matches!(v[1], Violation::Missing { .. }));
    }

    #[test]
    fn check_ascii_terms_need_word_boundary() {
        // 规定译法是 ASCII 时，词内子串不算用对：Business 里的 Bus、
        // Bus2 / my_bus 里的 Bus 都不能冒充。
        let mt = m(vec![Term::new("Bus", "Bus")]);
        for bad in [
            "Business 终端",
            "Bus2 型号",
            "my_bus 标识",
            // 相邻非 ASCII 字母同样是词内子串：原文侧 find 早已
            // 拦截 Busé，译文侧此前只认 ASCII 相邻字符而放行。
            "Busé 终端",
            "éBus 终端",
            "ΩBus",
            "BusΩ",
            "яBus",
        ] {
            let v = check(&mt, "Bus", bad);
            assert_eq!(v.len(), 1, "{bad}");
            assert!(matches!(v[0], Violation::Missing { .. }), "{bad}");
        }
        // 健康对照：独立出现、汉字相邻、大小写不同、坏形态后另有真命中，
        // 都算用对。
        for good in ["Bus 终端", "使用Bus终端", "bus 终端", "Business Bus"] {
            assert!(check(&mt, "Bus", good).is_empty(), "{good}");
        }
        // 禁用译法同理：score 里的 core 不误报，独立 core 才报。
        let mut t = Term::new("Core", "核心");
        t.forbidden = vec!["core".into()];
        let mt = m(vec![t]);
        assert!(check(&mt, "Core", "score 100 核心").is_empty());
        let v = check(&mt, "Core", "core 核心");
        assert_eq!(v.len(), 1);
        assert!(matches!(v[0], Violation::Forbidden { .. }));
        // 针首/尾是非词字符时该侧不要求边界，健康形态不变。
        let mt = m(vec![Term::new("Language", "C++"), Term::new("Runtime", ".NET")]);
        assert!(check(&mt, "Language Runtime", "C++ 与 x.NET").is_empty());
    }

    #[test]
    fn find_spaceless_script_terms_in_sentence() {
        // 修复前：is_word 把汉字/假名/泰文都算词字符，整词边界过滤
        // 使无空格文字术语在整句里永远命不中，术语注入与合规检查
        // 静默漏报；译文侧 contains 却已认「使用Bus终端」，两侧不对称。
        let mt = m(vec![Term::new("存储终端", "storage terminal")]);
        for src in [
            "存储终端已打开",
            "请打开存储终端",
            "打开存储终端查看库存",
            // 健康形态不变：标点相邻、孤立出现原本就命中。
            "「存储终端」",
            "存储终端。",
            "存储终端",
            // 文字系统切换即边界。
            "open存储终端",
            "存储终端2",
        ] {
            assert_eq!(mt.find(src).len(), 1, "{src}");
        }
        // 合规检查随之恢复：原文句中出现术语、译文没用规定译法要报。
        let v = check(&mt, "打开存储终端查看库存", "open the terminal");
        assert_eq!(v.len(), 1);
        assert!(matches!(v[0], Violation::Missing { .. }));
        assert!(check(&mt, "打开存储终端查看库存", "storage terminal").is_empty());

        // 英文术语嵌在汉字句中同样命中（与译文侧同口径）。
        let mt = m(vec![Term::new("Bus", "总线")]);
        for src in ["使用Bus终端", "Bus终端", "使用Bus", "Connect Bus now"] {
            assert_eq!(mt.find(src).len(), 1, "{src}");
        }
        // 健康对照：有空格文字的词内子串仍拦截，放宽不能连带放过
        // 相邻的拉丁字母/数字/下划线那一侧。
        for src in ["Busy", "Bus2", "my_bus", "使用Business终端", "Busé"] {
            assert!(mt.find(src).is_empty(), "{src}");
        }

        // 假名后接助词、泰文/老挝文/高棉文/缅文整句同理。
        for (term, src) in [
            ("ストレージ", "ストレージを開く"),
            ("เทอร์มินัล", "เปิดเทอร์มินัล"),
            ("ສະຖານີ", "ເປີດສະຖານີ"),
            ("ស្ថានីយ", "បើកស្ថានីយ"),
            ("ဂိတ်", "ဂိတ်ကိုဖွင့်"),
        ] {
            let mt = m(vec![Term::new(term, "terminal")]);
            assert_eq!(mt.find(src).len(), 1, "{term} in {src}");
        }

        // 子串语义的固有取舍：复合词内含术语也命中，与译文侧一致。
        let mt = m(vec![Term::new("终端", "terminal")]);
        assert_eq!(mt.find("终端机已启动").len(), 1);
    }

    #[test]
    fn inactive_terms_are_ignored() {
        let mut cand = Term::new("Reactor", "");
        cand.approved = false;
        assert!(m(vec![cand]).is_empty());
    }

    #[test]
    fn resolve_narrow_layer_wins() {
        let global = vec![Term::new("Core", "核心"), Term::new("Bus", "总线")];
        let game = vec![Term::new("core", "堆芯")];
        let r = resolve(&[global, game]);
        assert_eq!(r.len(), 2);
        assert!(r.iter().any(|t| t.target == "堆芯"));
    }

    #[test]
    fn resolve_case_sensitivity_override_forms() {
        let cs = |src: &str, tgt: &str| {
            let mut t = Term::new(src, tgt);
            t.case_sensitive = true;
            t
        };
        // 窄层不敏感覆盖宽层敏感：全部大小写形态（含复数）都用窄层译法。
        let r = resolve(&[vec![cs("Core", "全局敏感")], vec![Term::new("core", "窄层")]]);
        assert_eq!(r.len(), 1);
        let mt = m(r);
        assert_eq!(mt.exact("Core").map(|t| t.target.as_str()), Some("窄层"));
        assert_eq!(mt.exact("core").map(|t| t.target.as_str()), Some("窄层"));
        assert_eq!(mt.relevant("Core cores")[0].target, "窄层");
        // 健康对照：窄层敏感只覆盖同一形态，宽层不敏感继续管其余形态。
        let r = resolve(&[vec![Term::new("core", "全局")], vec![cs("Core", "窄层敏感")]]);
        assert_eq!(r.len(), 2);
        let mt = m(r);
        assert_eq!(mt.exact("Core").map(|t| t.target.as_str()), Some("窄层敏感"));
        assert_eq!(mt.exact("core").map(|t| t.target.as_str()), Some("全局"));
        assert_eq!(mt.relevant("Core")[0].target, "窄层敏感");
        assert_eq!(mt.relevant("core")[0].target, "全局");
        // 健康对照：两层敏感但形态不同，各管各的。
        let r = resolve(&[vec![cs("Core", "全局敏感")], vec![cs("CoRe", "窄层敏感")]]);
        assert_eq!(r.len(), 2);
        let mt = m(r);
        assert_eq!(mt.exact("Core").map(|t| t.target.as_str()), Some("全局敏感"));
        assert_eq!(mt.exact("CoRe").map(|t| t.target.as_str()), Some("窄层敏感"));
        // 敏感拼写与宽层同拼写（Core/Core）：exact 原样大小写须命中
        // 窄层敏感，不能被不敏感条目覆盖 exact 索引；其余形态归宽层。
        // 复数同理：Cores 归敏感、cores/CORES 归宽层。
        let r = resolve(&[vec![Term::new("Core", "全局")], vec![cs("Core", "窄层敏感")]]);
        assert_eq!(r.len(), 2);
        let mt = m(r);
        assert_eq!(mt.exact("Core").map(|t| t.target.as_str()), Some("窄层敏感"));
        assert_eq!(mt.exact("core").map(|t| t.target.as_str()), Some("全局"));
        assert_eq!(mt.exact("cOre").map(|t| t.target.as_str()), Some("全局"));
        assert_eq!(mt.relevant("Core")[0].target, "窄层敏感");
        assert_eq!(mt.relevant("Cores")[0].target, "窄层敏感");
        assert_eq!(mt.relevant("cores")[0].target, "全局");
        assert_eq!(mt.relevant("CORES")[0].target, "全局");
        // 敏感拼写恰好是折叠形态（全小写 core）：不能与宽层撞键把
        // 宽层顶掉，其余大小写形态仍归宽层（两种宽层拼写都覆盖）。
        for wide in ["core", "Core"] {
            let r = resolve(&[vec![Term::new(wide, "全局")], vec![cs("core", "窄层敏感")]]);
            assert_eq!(r.len(), 2, "{wide}");
            let mt = m(r);
            assert_eq!(mt.exact("core").map(|t| t.target.as_str()), Some("窄层敏感"));
            assert_eq!(mt.exact("Core").map(|t| t.target.as_str()), Some("全局"));
            assert_eq!(mt.exact("cOre").map(|t| t.target.as_str()), Some("全局"));
            assert_eq!(mt.relevant("core")[0].target, "窄层敏感");
            assert_eq!(mt.relevant("Core")[0].target, "全局");
        }
        // 窄层不敏感覆盖宽层敏感（全小写拼写）仍是整条覆盖。
        let r = resolve(&[vec![cs("core", "全局敏感")], vec![Term::new("Core", "窄层")]]);
        assert_eq!(r.len(), 1);
        let mt = m(r);
        assert_eq!(mt.exact("core").map(|t| t.target.as_str()), Some("窄层"));
        assert_eq!(mt.exact("cOre").map(|t| t.target.as_str()), Some("窄层"));
        // Matcher 直接传入且顺序相反时同样敏感优先（不靠传入顺序）。
        let mt = m(vec![Term::new("Core", "全局"), cs("Core", "窄层敏感")]);
        assert_eq!(mt.exact("Core").map(|t| t.target.as_str()), Some("窄层敏感"));
        assert_eq!(mt.relevant("Core")[0].target, "窄层敏感");
        assert_eq!(mt.relevant("core")[0].target, "全局");
        // 首尾空白不算另一条术语（与存储层/Matcher 的 trim 口径一致）。
        let r = resolve(&[vec![cs(" Core ", "全局敏感")], vec![Term::new(" core ", "窄层")]]);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].target, "窄层");
    }

    #[test]
    fn extracts_repeated_proper_nouns() {
        let texts = [
            "Connect the Logistics Terminal to a Storage Bus.",
            "The Logistics Terminal shows items. Open the Logistics Terminal",
            "Insert a Storage Bus here",
        ];
        let c = extract_candidates(texts, 2);
        let names: Vec<_> = c.iter().map(|(s, _)| s.as_str()).collect();
        assert!(names.contains(&"Logistics Terminal"), "{names:?}");
        assert!(names.contains(&"Storage Bus"), "{names:?}");
        assert!(!names.contains(&"The"));
    }

    #[test]
    fn exact_lookup_respects_case_plurals_and_acronyms() {
        let mut cs = Term::new("Mark", "马克");
        cs.case_sensitive = true;
        let mt = m(vec![
            Term::new("Katana", "武士刀"),
            Term::new("Holy Nation", "圣国"),
            Term::new("HUD", "界面"),
            Term::new("HP", "生命值"),
            cs,
        ]);

        // Exact case hit & case-insensitive fallback
        assert_eq!(
            mt.exact("Katana").map(|t| t.target.as_str()),
            Some("武士刀")
        );
        assert_eq!(
            mt.exact("katana").map(|t| t.target.as_str()),
            Some("武士刀")
        );
        assert_eq!(
            mt.exact("  Holy Nation  ").map(|t| t.target.as_str()),
            Some("圣国")
        );

        // Respects case_sensitive
        assert_eq!(mt.exact("Mark").map(|t| t.target.as_str()), Some("马克"));
        assert!(mt.exact("mark").is_none());

        // No plural or article stripping
        assert!(mt.exact("Katanas").is_none());
        assert!(mt.exact("The Holy Nation").is_none());

        // Rejects short (<3 chars) and all-caps acronyms
        assert!(mt.exact("HP").is_none());
        assert!(mt.exact("HUD").is_none());
        assert!(mt.exact("AI").is_none());
    }

    #[test]
    fn glossary_exact_eligibility_filters_dialogue_punctuation_and_placeholders() {
        assert!(eligible_for_glossary_exact(
            "Katana",
            Some("weapon.name"),
            false
        ));
        assert!(eligible_for_glossary_exact("Holy Nation", None, false));
        assert!(!eligible_for_glossary_exact(
            "Katana",
            Some("dialogue.line"),
            false
        ));
        assert!(!eligible_for_glossary_exact(
            "Katana",
            Some("item.description"),
            false
        ));
        assert!(!eligible_for_glossary_exact(
            "Katana",
            Some("lore.entry"),
            false
        ));
        assert!(!eligible_for_glossary_exact(
            "Katana",
            Some("book.page"),
            false
        ));
        assert!(!eligible_for_glossary_exact("OK", None, false));
        assert!(!eligible_for_glossary_exact("Hello.", None, false));
        assert!(!eligible_for_glossary_exact("Wait!", None, false));
        assert!(!eligible_for_glossary_exact("/YOURNAME/", None, true));
    }

    #[test]
    fn find_matches_leading_apostrophe_and_possessive() {
        let mut t = Term::new("cat", "开特");
        t.forbidden = vec!["猫".into(), "猫咪".into()];
        let mt = m(vec![t]);

        let rel1 = mt.relevant("2000 'cats per day. No refunds.");
        assert_eq!(rel1.len(), 1);
        assert_eq!(rel1[0].target, "开特");

        let rel2 = mt.relevant("That cat's worth 500 'cats.");
        assert_eq!(rel2.len(), 1);
        assert_eq!(rel2[0].target, "开特");

        let v = check(&mt, "2000 'cats per day.", "每天 2000 猫咪。");
        assert!(
            v.iter()
                .any(|x| matches!(x, Violation::Forbidden { used, .. } if used == "猫咪"))
        );
    }

    #[test]
    fn filtered_longest_match_falls_back_to_shorter_term() {
        let names = |mt: &Matcher, text: &str| -> Vec<String> {
            mt.find(text)
                .into_iter()
                .map(|h| mt.terms()[h.term].source.clone())
                .collect()
        };
        // 最长匹配因后接词字符被过滤，同起点较短术语仍应命中。
        let mt = m(vec![Term::new("Drive X", "驱动 X"), Term::new("Drive", "驱动器")]);
        assert_eq!(names(&mt, "Drive Xy"), vec!["Drive"]);
        // 最长匹配因前接词字符被过滤，内部较短术语仍应命中。
        let mt = m(vec![Term::new("X Drive", "X 驱动"), Term::new("Drive", "驱动器")]);
        assert_eq!(names(&mt, "aX Drive"), vec!["Drive"]);
        // 大小写敏感的最长匹配未命中时，内部不敏感术语仍应命中；
        // 大小写正确时仍取最长（健康对照）。
        let mut cs = Term::new("Storage Bus", "存储总线");
        cs.case_sensitive = true;
        let mt = m(vec![cs, Term::new("Bus", "总线")]);
        assert_eq!(names(&mt, "storage bus"), vec!["Bus"]);
        assert_eq!(names(&mt, "Storage Bus"), vec!["Storage Bus"]);
        // 同起点较短术语回退。
        let mut cs = Term::new("Storage Bus", "存储总线");
        cs.case_sensitive = true;
        let mt = m(vec![cs, Term::new("Storage", "存储")]);
        assert_eq!(names(&mt, "storage bus"), vec!["Storage"]);
        // 健康对照：两个重叠匹配都合法时仍最左-最长，内部术语不重复报。
        let mt = m(vec![
            Term::new("Storage Bus", "存储总线"),
            Term::new("Bus Route", "总线线路"),
        ]);
        assert_eq!(names(&mt, "Storage Bus Route"), vec!["Storage Bus"]);
    }

    #[test]
    fn non_ascii_terms_match_across_case() {
        // 修复前：命中走 Aho-Corasick 的 ASCII 大小写不敏感，法语/俄语/
        // 希腊语术语只在非 ASCII 字母同大小写时命中；精确查找却走
        // Unicode 小写能命中，两条路径口径不一致，术语注入与合规
        // 检查对异大小写文本静默漏报。
        let mt = m(vec![
            Term::new("Énergie", "能量"),
            Term::new("Энергия", "能源"),
            Term::new("ΟΔΟΣ", "道路"),
        ]);
        let text = "l'énergie, ЭНЕРГИЯ, οδος και Οδος";
        let hits = mt.find(text);
        let got: Vec<(&str, &str)> = hits
            .iter()
            .map(|h| (mt.terms()[h.term].source.as_str(), &text[h.range.clone()]))
            .collect();
        assert_eq!(
            got,
            vec![
                ("Énergie", "énergie"),
                ("Энергия", "ЭНЕРГИЯ"),
                ("ΟΔΟΣ", "οδος"),
                ("ΟΔΟΣ", "Οδος"),
            ]
        );
        // 健康对照：同大小写、ASCII 异大小写、复数形态不变。
        let mt = m(vec![Term::new("Énergie", "能量"), Term::new("Bus", "总线")]);
        assert_eq!(mt.find("Énergie, énergies, BUS").len(), 3);
        // 大小写敏感的非 ASCII 术语仍只认原样大小写。
        let mut t = Term::new("Énergie", "能量");
        t.case_sensitive = true;
        let mt = m(vec![t]);
        assert_eq!(mt.find("Énergie 与 énergie").len(), 1);
        // 折叠展开内部不算命中：术语 `i` 不能命中 `İ` 的前半；
        // 健康对照：独立的 i 照常命中。
        let mt = m(vec![Term::new("i", "i")]);
        assert!(mt.find("İ").is_empty());
        assert_eq!(mt.find("a i b").len(), 1);
    }

    #[test]
    fn check_non_ascii_target_case_insensitive() {
        // 规定译法是非 ASCII 时异大小写算用对，禁用译法异大小写要报；
        // 修复前 contains 对非 ASCII 针大小写敏感，前者误报缺失、
        // 后者漏报禁用。
        let mut t = Term::new("Energy", "Énergie");
        t.forbidden = vec!["Électricité".into()];
        let mt = m(vec![t]);
        assert!(check(&mt, "Energy", "énergie").is_empty());
        let v = check(&mt, "Energy", "électricité");
        assert_eq!(v.len(), 2);
        assert!(matches!(v[0], Violation::Forbidden { .. }));
        // 健康对照：汉字规定译法子串语义不变。
        let mt = m(vec![Term::new("Core", "核心")]);
        assert!(check(&mt, "Core", "反应堆核心").is_empty());
        // 非 ASCII 针同样要整词边界：Énergies/xÉnergie 里的
        // Énergie 只是更长词的一部分，不能冒充规定译法；独立
        // 出现、汉字相邻、坏形态后另有真命中仍算用对。
        let mt = m(vec![Term::new("Energy", "Énergie")]);
        for bad in ["Énergies", "xÉnergie"] {
            let v = check(&mt, "Energy", bad);
            assert_eq!(v.len(), 1, "{bad}");
            assert!(matches!(v[0], Violation::Missing { .. }), "{bad}");
        }
        for good in ["Énergie", "使用Énergie终端", "Énergies Énergie"] {
            assert!(check(&mt, "Energy", good).is_empty(), "{good}");
        }
    }

    #[test]
    fn forbidden_substring_inside_canonical_target_is_not_flagged() {
        let mut beep = Term::new("Beep", "哔噗");
        beep.forbidden = vec!["哔".into()];
        let mt = m(vec![beep]);

        // Canonical target contains "哔" as a substring — must NOT trigger Violation::Forbidden.
        assert!(check(&mt, "Beep is the strongest warrior in Mongrel.", "哔噗是蒙格勒中最强的战士。").is_empty());

        // Standalone wrong translation "哔" MUST still trigger Violation::Forbidden.
        let v = check(&mt, "Beep is the strongest warrior.", "哔是最强的战士。");
        assert!(
            v.iter()
                .any(|x| matches!(x, Violation::Forbidden { used, .. } if used == "哔")),
            "{v:?}"
        );

        // Mixing canonical target with a separate standalone wrong "哔" MUST still flag it.
        let mixed = check(&mt, "Beep yelled.", "哔噗喊了一声哔。");
        assert!(
            mixed
                .iter()
                .any(|x| matches!(x, Violation::Forbidden { used, .. } if used == "哔")),
            "{mixed:?}"
        );

        // 非 ASCII 规定译法异大小写形态：contains 按折叠判定在场，
        // 擦除也须按折叠，否则禁用词在规定译法内部误报 Forbidden。
        // 健康对照：精确大小写、独立禁用词、混排独立禁用词。
        for (canonical, forbidden, good, bad) in [
            ("Energy核心", "Energy", "energy核心", "energy核心 energy"),
            ("Énergie Core", "énergie", "ÉNERGIE CORE", "ÉNERGIE CORE énergie"),
            ("ΟΔΟΣ核心", "οδος", "οδος核心", "οδος核心 οδος"),
        ] {
            let mut t = Term::new("Src", canonical);
            t.forbidden = vec![forbidden.into()];
            let mt = m(vec![t]);
            assert!(check(&mt, "Src", good).is_empty(), "{canonical} / {good}");
            assert!(check(&mt, "Src", canonical).is_empty(), "{canonical}");
            let v = check(&mt, "Src", bad);
            assert!(
                v.iter()
                    .any(|x| matches!(x, Violation::Forbidden { .. })),
                "{canonical} / {bad}: {v:?}"
            );
            let v = check(&mt, "Src", forbidden);
            assert!(
                v.iter()
                    .any(|x| matches!(x, Violation::Forbidden { .. })),
                "{canonical} / standalone {forbidden}: {v:?}"
            );
        }
    }
}
