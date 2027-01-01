//! 占位符遮罩：送翻前把占位符 / 标签换成引擎不会改动的记号，翻译回来后校验并还原。
//!
//! 两种记号：
//! - `Brackets`：`⟦0⟧`。给不支持标签处理的引擎（腾讯、百度）和 LLM。
//! - `XmlTag`：`<x id="0"/>`。给支持 XML/HTML 标签处理的引擎（DeepL、微软、Google），
//!   此时其余文本里的 `& < >` 也要转义，回来后再反转义。

use std::collections::BTreeMap;

use regex::Regex;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MaskStyle {
    Brackets,
    XmlTag,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Masked {
    pub text: String,
    /// 第 n 个记号对应的原文片段。
    pub spans: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MaskError {
    #[error("译文丢了占位符 {0:?}")]
    Missing(Vec<String>),
    #[error("译文重复了占位符 {0:?}")]
    Duplicate(Vec<String>),
    #[error("译文多出了未知记号 {0}")]
    Unknown(usize),
}

pub struct Masker {
    patterns: Vec<Regex>,
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// 反转义常见 HTML 实体（实现下沉 core，与 Steam 简介清理共用单遍口径）。
pub use unilang_core::entities::html_unescape;

impl Masker {
    pub fn new(patterns: Vec<Regex>) -> Masker {
        Masker { patterns }
    }

    /// 通用游戏 Mod 占位符遮罩器（用于试翻校验：`{0}`、`<color=...>`、`</color>`、`%s`/`%d`、`\\n` 等）。
    pub fn default_mod_placeholders() -> Masker {
        let patterns = [
            r"<[^>]+>",
            r"\{[^{}\r\n]+\}",
            r"%[0-9$+\-#0.*]*[sdifuxXeEgGc%]",
            r"\\[nrt]",
        ]
        .into_iter()
        .map(|p| Regex::new(p).expect("内置占位符正则合法"))
        .collect();
        Masker { patterns }
    }

    /// 基于游戏 Profile 内置占位符正则，叠加用户自定义的额外保护正则（忽略无效正则）。
    pub fn with_extra(base: &[Regex], extra: &[String]) -> Masker {
        let mut patterns = base.to_vec();
        for raw in extra {
            if !raw.trim().is_empty()
                && let Ok(re) = Regex::new(raw.trim())
            {
                patterns.push(re);
            }
        }
        Masker { patterns }
    }

    /// 找出全部受保护片段（多个正则命中重叠时取先出现、再取更长的）。
    ///
    /// 两种记号形态的字面量（原文自带的 `⟦0⟧`、未被占位符规则命中的
    /// `<x id="0"/>`）都须纳入保护，与本次遮罩风格无关：
    /// - 本风格字面量不保护会与真记号同形，引擎忠实返回时还原误判
    ///   Duplicate（同号）或 Unknown（无对应占位符），整条译文被拒绝；
    /// - 另一风格字面量不保护则两种风格的 `spans` 编号不一致。机翻候选
    ///   会经 `to_brackets` 转成 Brackets 记号交给大模型精修，而大模型
    ///   侧原文按 Brackets 遮罩：XmlTag 候选里的字面 `⟦0⟧` 与转换出的
    ///   `⟦0⟧` 撞号、或字面 `<x id="0"/>` 转换出的编号在大模型侧无对应
    ///   片段，忠实沿用候选的精修结果会被还原拒绝。
    ///
    /// 两种都纳入后 `spans` 与风格无关、编号逐一对应，字面量拿到自己的
    /// 编号，还原时逐字恢复。
    fn protected(&self, text: &str) -> Vec<(usize, usize)> {
        let mut hits: Vec<(usize, usize)> = self
            .patterns
            .iter()
            .chain([
                token_regex(MaskStyle::Brackets),
                token_regex(MaskStyle::XmlTag),
            ])
            .flat_map(|re| re.find_iter(text).map(|m| (m.start(), m.end())))
            .filter(|(s, e)| e > s)
            .collect();
        hits.sort_by(|a, b| a.0.cmp(&b.0).then(b.1.cmp(&a.1)));
        let mut out: Vec<(usize, usize)> = Vec::new();
        for h in hits {
            if out.last().is_none_or(|l| h.0 >= l.1) {
                out.push(h);
            }
        }
        out
    }

    pub fn mask(&self, text: &str, style: MaskStyle) -> Masked {
        let mut out = String::with_capacity(text.len() + 16);
        let mut spans = Vec::new();
        let mut last = 0;
        let plain = |s: &str| match style {
            MaskStyle::Brackets => s.to_owned(),
            MaskStyle::XmlTag => xml_escape(s),
        };
        for (s, e) in self.protected(text) {
            out.push_str(&plain(&text[last..s]));
            let n = spans.len();
            match style {
                MaskStyle::Brackets => out.push_str(&format!("⟦{n}⟧")),
                MaskStyle::XmlTag => out.push_str(&format!("<x id=\"{n}\"/>")),
            }
            spans.push(text[s..e].to_owned());
            last = e;
        }
        out.push_str(&plain(&text[last..]));
        Masked { text: out, spans }
    }

    /// 还原：每个记号必须恰好用回一次（顺序可以变）。
    pub fn unmask(
        translated: &str,
        masked: &Masked,
        style: MaskStyle,
    ) -> Result<String, MaskError> {
        let re = token_regex(style);
        let mut used: BTreeMap<usize, usize> = BTreeMap::new();
        let mut out = String::with_capacity(translated.len());
        let mut last = 0;
        for c in re.captures_iter(translated) {
            let m = c.get(0).expect("整体匹配一定存在");
            let n: usize = c
                .get(1)
                .and_then(|g| g.as_str().parse().ok())
                .ok_or(MaskError::Unknown(usize::MAX))?;
            let span = masked.spans.get(n).ok_or(MaskError::Unknown(n))?;
            let between = &translated[last..m.start()];
            out.push_str(&match style {
                MaskStyle::Brackets => between.to_owned(),
                MaskStyle::XmlTag => html_unescape(between),
            });
            out.push_str(span);
            *used.entry(n).or_insert(0) += 1;
            last = m.end();
        }
        let tail = &translated[last..];
        out.push_str(&match style {
            MaskStyle::Brackets => tail.to_owned(),
            MaskStyle::XmlTag => html_unescape(tail),
        });
        let missing: Vec<String> = (0..masked.spans.len())
            .filter(|i| used.get(i).copied().unwrap_or(0) == 0)
            .map(|i| masked.spans[i].clone())
            .collect();
        if !missing.is_empty() {
            return Err(MaskError::Missing(missing));
        }
        let duplicate: Vec<String> = (0..masked.spans.len())
            .filter(|i| used.get(i).copied().unwrap_or(0) > 1)
            .map(|i| masked.spans[i].clone())
            .collect();
        if !duplicate.is_empty() {
            return Err(MaskError::Duplicate(duplicate));
        }
        Ok(out)
    }
}

/// 把某种记号风格的引擎输出统一改写成 `⟦n⟧` 风格（XmlTag 时顺带反转义其余文本）。
/// 用于把机翻候选交给大模型精修：编号保持与原文遮罩一致。
pub fn to_brackets(raw: &str, style: MaskStyle) -> String {
    let re = token_regex(style);
    let mut out = String::with_capacity(raw.len());
    let mut last = 0;
    let fix = |s: &str| match style {
        MaskStyle::Brackets => s.to_owned(),
        MaskStyle::XmlTag => html_unescape(s),
    };
    for c in re.captures_iter(raw) {
        let m = c.get(0).expect("整体匹配一定存在");
        let n = c.get(1).map_or("", |g| g.as_str());
        out.push_str(&fix(&raw[last..m.start()]));
        out.push_str(&format!("⟦{n}⟧"));
        last = m.end();
    }
    out.push_str(&fix(&raw[last..]));
    out
}

/// 还原只识别本风格的记号，容忍引擎插入的空格与 `<x id="0"></x>` 写法。
///
/// 原文自带的两种记号形态字面量在遮罩时都已被保护成记号（见
/// `Masker::protected`），不会以字面形态出现在引擎输出里；译文里若仍
/// 出现另一风格的字面形态，只能是引擎自行生成，按普通文本保留、不消费，
/// 否则会被误判 Duplicate/Unknown 整条拒绝。
fn token_regex(style: MaskStyle) -> &'static Regex {
    use std::sync::OnceLock;
    static BRACKETS: OnceLock<Regex> = OnceLock::new();
    static XML_TAG: OnceLock<Regex> = OnceLock::new();
    match style {
        MaskStyle::Brackets => BRACKETS.get_or_init(|| {
            Regex::new(r"⟦\s*(\d+)\s*⟧").expect("记号正则有效")
        }),
        MaskStyle::XmlTag => XML_TAG.get_or_init(|| {
            Regex::new(r#"<x\s+id\s*=\s*["'](\d+)["']\s*/?>(?:\s*</x>)?"#)
                .expect("记号正则有效")
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn masker() -> Masker {
        Masker::new(vec![
            Regex::new(r"\[[a-z]+\]").unwrap(),
            Regex::new(r"%(\d+\$)?[sd]").unwrap(),
            Regex::new(r"‖color:[^‖]+‖").unwrap(),
        ])
    }

    #[test]
    fn brackets_roundtrip_with_reorder() {
        let m = masker();
        let src = "Give [name] %1$s & %2$d‖color:red‖!";
        let masked = m.mask(src, MaskStyle::Brackets);
        assert_eq!(masked.text, "Give ⟦0⟧ ⟦1⟧ & ⟦2⟧⟦3⟧!");
        let out =
            Masker::unmask("把 ⟦2⟧ 个 ⟦ 1 ⟧ 给 ⟦0⟧⟦3⟧！", &masked, MaskStyle::Brackets).unwrap();
        assert_eq!(out, "把 %2$d 个 %1$s 给 [name]‖color:red‖！");
    }

    #[test]
    fn xml_style_escapes_and_unescapes() {
        let m = masker();
        let masked = m.mask("Power & Core <b> [name]", MaskStyle::XmlTag);
        assert_eq!(masked.text, "Power &amp; Core &lt;b&gt; <x id=\"0\"/>");
        let out = Masker::unmask(
            "能源 &amp; 核心 &lt;b&gt; <x id=\"0\"></x> &#39;",
            &masked,
            MaskStyle::XmlTag,
        )
        .unwrap();
        assert_eq!(out, "能源 & 核心 <b> [name] '");
    }

    #[test]
    fn detects_missing_and_unknown() {
        let m = masker();
        let masked = m.mask("[a] and [b]", MaskStyle::Brackets);
        assert_eq!(
            Masker::unmask("只有 ⟦0⟧", &masked, MaskStyle::Brackets),
            Err(MaskError::Missing(vec!["[b]".into()]))
        );
        assert_eq!(
            Masker::unmask("⟦0⟧⟦1⟧⟦5⟧", &masked, MaskStyle::Brackets),
            Err(MaskError::Unknown(5))
        );
        assert_eq!(
            Masker::unmask("⟦0⟧ 和 ⟦0⟧ 与 ⟦1⟧", &masked, MaskStyle::Brackets),
            Err(MaskError::Duplicate(vec!["[a]".into()]))
        );
    }

    #[test]
    fn overlapping_patterns_take_longest_first() {
        let m = Masker::new(vec![
            Regex::new(r"%s").unwrap(),
            Regex::new(r"%s%").unwrap(),
        ]);
        assert_eq!(m.mask("a%s%b", MaskStyle::Brackets).spans, vec!["%s%"]);
    }

    #[test]
    fn other_style_literal_is_protected_and_spans_align_across_styles() {
        // 另一风格字面量同样纳入保护：两种风格的 spans 逐一对应，
        // XmlTag 候选经 to_brackets 转换后与大模型侧 Brackets 遮罩同号。
        let m = masker().mask("字面 ⟦0⟧ 与 [name]", MaskStyle::XmlTag);
        assert_eq!(m.text, "字面 <x id=\"0\"/> 与 <x id=\"1\"/>");
        assert_eq!(m.spans, vec!["⟦0⟧", "[name]"]);
        assert_eq!(
            Masker::unmask(&m.text, &m, MaskStyle::XmlTag).unwrap(),
            "字面 ⟦0⟧ 与 [name]"
        );
        let m = masker().mask("字面 <x id=\"0\"/> 与 [name]", MaskStyle::Brackets);
        assert_eq!(m.text, "字面 ⟦0⟧ 与 ⟦1⟧");
        assert_eq!(m.spans, vec!["<x id=\"0\"/>", "[name]"]);
        assert_eq!(
            Masker::unmask(&m.text, &m, MaskStyle::Brackets).unwrap(),
            "字面 <x id=\"0\"/> 与 [name]"
        );
        // 逐形态：spans 与风格无关，忠实返回的 XmlTag 候选转换后
        // 恰好是大模型侧的 Brackets 遮罩文本，还原逐字恢复原文。
        for src in [
            "字面 ⟦0⟧ 与 [name]",
            "字面 ⟦5⟧ 与 [name]",
            "字面 ⟦ 7 ⟧ 与 [name]",
            "只有 ⟦3⟧",
            "字面 <x id=\"0\"/> 与 [name]",
            "只有 <x id=\"2\"/>",
            "⟦0⟧ 和 ⟦0⟧ 与 [name]",
            "Give [name] %1$s",
        ] {
            let xml = masker().mask(src, MaskStyle::XmlTag);
            let brackets = masker().mask(src, MaskStyle::Brackets);
            assert_eq!(xml.spans, brackets.spans, "{src}");
            let candidate = to_brackets(&xml.text, MaskStyle::XmlTag);
            assert_eq!(candidate, brackets.text, "{src}");
            assert_eq!(
                Masker::unmask(&candidate, &brackets, MaskStyle::Brackets).unwrap(),
                src
            );
        }
        // 没有占位符时，引擎自行生成的另一风格字面量仍按普通文本保留，
        // 不能触发 Unknown（遮罩过的原文不会以字面形态回来）。
        let empty = Masked {
            text: String::new(),
            spans: vec![],
        };
        assert_eq!(
            Masker::unmask("字面 ⟦0⟧", &empty, MaskStyle::XmlTag).unwrap(),
            "字面 ⟦0⟧"
        );
        assert_eq!(
            Masker::unmask("字面 <x id=\"0\"></x>", &empty, MaskStyle::Brackets).unwrap(),
            "字面 <x id=\"0\"></x>"
        );
        // 本风格的未知记号仍报错（健康对照：校验没有被放宽）。
        assert_eq!(
            Masker::unmask("<x id=\"5\"/>", &empty, MaskStyle::XmlTag),
            Err(MaskError::Unknown(5))
        );
        // to_brackets 本身只转换记号、不重编号面文本；编号对齐靠遮罩时
        // 把字面量保护成记号（上），不是靠转换时猜测。
        assert_eq!(
            to_brackets("字面 <x id=\"0\"/> 与 ⟦0⟧", MaskStyle::Brackets),
            "字面 <x id=\"0\"/> 与 ⟦0⟧"
        );
        assert_eq!(
            to_brackets("字面 ⟦0⟧ 与 <x id=\"1\"/>", MaskStyle::XmlTag),
            "字面 ⟦0⟧ 与 ⟦1⟧"
        );
    }

    #[test]
    fn same_style_literal_is_protected_not_a_token_collision() {
        // Brackets：原文自带 ⟦0⟧ 与真记号同号，忠实返回不得误判 Duplicate；
        // 字面量拿到自己的编号，还原逐字恢复。
        let m = masker().mask("字面 ⟦0⟧ 与 [name]", MaskStyle::Brackets);
        assert_eq!(m.text, "字面 ⟦0⟧ 与 ⟦1⟧");
        assert_eq!(m.spans, vec!["⟦0⟧", "[name]"]);
        assert_eq!(
            Masker::unmask(&m.text, &m, MaskStyle::Brackets).unwrap(),
            "字面 ⟦0⟧ 与 [name]"
        );
        // 无占位符时字面 ⟦5⟧ 不得触发 Unknown；带空格形态逐字保留。
        let m = masker().mask("字面 ⟦5⟧ 与 ⟦ 7 ⟧", MaskStyle::Brackets);
        assert_eq!(
            Masker::unmask(&m.text, &m, MaskStyle::Brackets).unwrap(),
            "字面 ⟦5⟧ 与 ⟦ 7 ⟧"
        );
        // XmlTag：占位符规则未命中的 <x id="0"/> 字面量同理（masker 无标签规则）。
        let m = masker().mask("字面 <x id=\"0\"/> 与 [name]", MaskStyle::XmlTag);
        assert_eq!(m.text, "字面 <x id=\"0\"/> 与 <x id=\"1\"/>");
        assert_eq!(
            Masker::unmask(&m.text, &m, MaskStyle::XmlTag).unwrap(),
            "字面 <x id=\"0\"/> 与 [name]"
        );
        // 字面记号被占位符整体包含时只算外层一个片段，不重复编号。
        let m = Masker::new(vec![Regex::new(r"\{[^}]+\}").unwrap()])
            .mask("{⟦0⟧} 与 {name}", MaskStyle::Brackets);
        assert_eq!(m.spans, vec!["{⟦0⟧}", "{name}"]);
        assert_eq!(
            Masker::unmask(&m.text, &m, MaskStyle::Brackets).unwrap(),
            "{⟦0⟧} 与 {name}"
        );
        // 健康对照：无字面记号时遮罩结果与此前逐字一致。
        let m = masker().mask("Give [name] %1$s", MaskStyle::Brackets);
        assert_eq!(m.text, "Give ⟦0⟧ ⟦1⟧");
        assert_eq!(m.spans, vec!["[name]", "%1$s"]);
    }

    #[test]
    fn html_unescape_edge_cases() {
        assert_eq!(
            html_unescape("a & b &foo; &#x4e2d;&#25991;"),
            "a & b &foo; 中文"
        );
    }

    #[test]
    fn with_extra_merges_profile_and_custom_patterns() {
        let base = vec![Regex::new(r"/[A-Z0-9_]+/").unwrap()];
        let masker = Masker::with_extra(&base, &["@[a-z]+@".into(), "[invalid".into()]);
        let src = "Hey /YOURNAME/, welcome to @city@!";
        let masked = masker.mask(src, MaskStyle::Brackets);
        assert_eq!(masked.spans, vec!["/YOURNAME/", "@city@"]);
        let fake_zh = masked
            .text
            .replace("Hey", "喂")
            .replace("welcome to", "欢迎来到");
        let restored = Masker::unmask(&fake_zh, &masked, MaskStyle::Brackets).unwrap();
        assert!(restored.contains("/YOURNAME/"));
        assert!(restored.contains("@city@"));
    }
}
