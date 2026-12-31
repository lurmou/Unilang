//! TMX 1.4b 读写（OmegaT、memoQ、Trados、Weblate 都支持）。
//!
//! 读取时 `<seg>` 里的行内标记（`<bpt>`、`<ph>` 等）连同其内容一律跳过：
//! 它们携带的是原格式代码，不属于译文。

use quick_xml::Reader;
use quick_xml::events::{BytesStart, Event};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TmxUnit {
    pub source_lang: String,
    pub target_lang: String,
    pub source: String,
    pub target: String,
    /// `<prop type="...">` 键值，例如 `x-game`、`x-key`、`x-quality`。
    pub props: Vec<(String, String)>,
}

#[derive(Debug, thiserror::Error)]
pub enum TmxError {
    #[error("TMX 解析失败（字节 {pos}）：{msg}")]
    Parse { pos: u64, msg: String },
    #[error("TMX 缺少源语言（header 的 srclang）")]
    NoSourceLang,
}

fn attr(e: &BytesStart<'_>, name: &str) -> Option<String> {
    e.attributes()
        .flatten()
        .find(|a| a.key.into_inner() == name)
        .and_then(|a| {
            a.normalized_value(quick_xml::XmlVersion::Implicit1_0)
                .ok()
                .map(|v| v.into_owned())
        })
}

#[derive(Default)]
struct Tu {
    props: Vec<(String, String)>,
    tuvs: Vec<(String, String)>,
    /// `<tu srclang="...">`：覆盖 header 的 srclang（TMX 1.4 允许逐条声明）。
    srclang: Option<String>,
}

#[derive(Default)]
struct State {
    srclang: Option<String>,
    tu: Option<Tu>,
    lang: Option<String>,
    prop: Option<String>,
    buf: String,
    in_seg: bool,
    in_prop: bool,
    /// `<seg>` 内行内标记的嵌套深度；>0 时文本不收集。
    inline: usize,
}

impl State {
    fn collecting(&self) -> bool {
        (self.in_seg && self.inline == 0) || self.in_prop
    }

    fn open(&mut self, e: &BytesStart<'_>, empty: bool) {
        match e.name().into_inner() {
            "header" => self.srclang = attr(e, "srclang"),
            "tu" => {
                self.tu = Some(Tu {
                    srclang: attr(e, "srclang"),
                    ..Tu::default()
                })
            }
            "tuv" => self.lang = attr(e, "xml:lang").or_else(|| attr(e, "lang")),
            "seg" => {
                self.buf.clear();
                self.in_seg = !empty;
                if empty {
                    self.close_seg();
                }
            }
            "prop" if self.tu.is_some() && !empty => {
                self.prop = attr(e, "type");
                self.in_prop = true;
                self.buf.clear();
            }
            _ => {}
        }
    }

    fn close_seg(&mut self) {
        self.in_seg = false;
        if let (Some(tu), Some(l)) = (self.tu.as_mut(), self.lang.clone()) {
            tu.tuvs.push((l, std::mem::take(&mut self.buf)));
        }
    }

    fn close_tu(&mut self, out: &mut Vec<TmxUnit>) -> Result<(), TmxError> {
        let Some(tu) = self.tu.take() else {
            return Ok(());
        };
        // 有效源语言：tu 自己的 srclang 优先，其次 header 的；两者都没有才报错。
        let declared = tu.srclang.as_deref().or(self.srclang.as_deref());
        let Some(declared) = declared else {
            return Err(TmxError::NoSourceLang);
        };
        let declared = declared.trim();
        // 选源 tuv。语言标签先经 canonical 归一再比：header 写 en、tuv 写 en-US
        // （或反过来）是同一语言，不能因为地区后缀不同把整条静默丢掉。
        let src_idx = if declared.eq_ignore_ascii_case("*all*") {
            // srclang="*all*" 表示任意语言组合：没有逐条 srclang 时以第一个 tuv 为源。
            if tu.tuvs.is_empty() {
                return Ok(());
            }
            0
        } else {
            let want = unilang_core::lang::canonical(declared);
            // 空 seg 不占源位：排在前面的空源 tuv 不能挡住同语言后面
            // 有内容的 tuv，否则整条 tu 被静默丢弃。精确与前缀两档
            // 都只在非空候选里选，精确优先的口径不变。
            let exact = tu.tuvs.iter().position(|(l, s)| {
                !s.is_empty() && unilang_core::lang::canonical(l) == want
            });
            // 归一后仍不等时退到前缀关系（de 与 de-AT、pt 与 pt-BR）；
            // 精确命中优先，所以 pt 与 pt-BR 同时存在时不会误选。
            let prefix = tu.tuvs.iter().position(|(l, s)| {
                if s.is_empty() {
                    return false;
                }
                let c = unilang_core::lang::canonical(l);
                c.starts_with(&format!("{want}-")) || want.starts_with(&format!("{c}-"))
            });
            match exact.or(prefix) {
                Some(i) => i,
                None => return Ok(()),
            }
        };
        let (sl, s) = &tu.tuvs[src_idx];
        if s.is_empty() {
            return Ok(());
        }
        let src_canon = unilang_core::lang::canonical(sl);
        let declared_canon = (!declared.eq_ignore_ascii_case("*all*"))
            .then(|| unilang_core::lang::canonical(declared));
        for (i, (l, t)) in tu.tuvs.iter().enumerate() {
            if i == src_idx || t.is_empty() {
                continue;
            }
            // 与源同语言（归一后）的变体不是译文：en 源旁的 en-GB 不能生成 en→en 条目。
            let c = unilang_core::lang::canonical(l);
            if c == src_canon || declared_canon.as_deref() == Some(c.as_str()) {
                continue;
            }
            out.push(TmxUnit {
                source_lang: sl.clone(),
                target_lang: l.clone(),
                source: s.clone(),
                target: t.clone(),
                props: tu.props.clone(),
            });
        }
        Ok(())
    }
}

/// 读取 TMX。每个 `<tu>` 里，源语言之外的每个 `<tuv>` 各产生一条。
pub fn read(text: &str) -> Result<Vec<TmxUnit>, TmxError> {
    let mut r = Reader::from_str(text);
    r.config_mut().trim_text(false);
    let mut st = State::default();
    let mut out = Vec::new();
    loop {
        let ev = r.read_event().map_err(|e| TmxError::Parse {
            pos: r.error_position(),
            msg: e.to_string(),
        })?;
        match ev {
            Event::Start(e) => {
                if st.in_seg {
                    st.inline += 1;
                } else {
                    st.open(&e, false);
                }
            }
            Event::Empty(e) => {
                if !st.in_seg {
                    st.open(&e, true);
                }
            }
            Event::End(e) => {
                if st.in_seg && st.inline > 0 {
                    st.inline -= 1;
                    continue;
                }
                match e.name().into_inner() {
                    "seg" if st.in_seg => st.close_seg(),
                    "prop" if st.in_prop => {
                        st.in_prop = false;
                        if let (Some(tu), Some(k)) = (st.tu.as_mut(), st.prop.take()) {
                            tu.props.push((k, std::mem::take(&mut st.buf)));
                        }
                    }
                    "tu" => st.close_tu(&mut out)?,
                    _ => {}
                }
            }
            Event::Text(t) if st.collecting() => st.buf.push_str(&t.xml10_content()),
            Event::CData(c) if st.collecting() => st.buf.push_str(&c.into_inner()),
            Event::GeneralRef(g) if st.collecting() => {
                let resolved = match g.resolve_char_ref() {
                    Ok(Some(c)) => c.to_string(),
                    _ => match g.into_inner().as_ref() {
                        "amp" => "&".into(),
                        "lt" => "<".into(),
                        "gt" => ">".into(),
                        "quot" => "\"".into(),
                        "apos" => "'".into(),
                        other => format!("&{other};"),
                    },
                };
                st.buf.push_str(&resolved);
            }
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(out)
}

/// TMX 是 XML 1.0 文档，转义须覆盖全部字符形态，不只是 `&<>"`：
/// - tab/LF/CR 写成字符引用：字面 CR（及 CRLF）会被行尾规范化成 LF，
///   属性值里的字面 tab/LF/CR 会被属性规范化成空格，往返都丢原字符；
///   字符引用不受这两种规范化影响。
/// - XML 1.0 的 Char 产生式不含多数 C0 控制字符与 U+FFFE/U+FFFF，
///   它们连字符引用都不能表示（Legal Character 约束），原样写出会让
///   整个导出文件不是良构 XML、其他工具打不开；只能替换为 U+FFFD。
/// - 其余字符（含 DEL/C1，XML 1.0 合法）原样保留。
fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\t' => out.push_str("&#9;"),
            '\n' => out.push_str("&#10;"),
            '\r' => out.push_str("&#13;"),
            c if (c as u32) < 0x20 || matches!(c, '\u{fffe}' | '\u{ffff}') => {
                out.push('\u{fffd}')
            }
            c => out.push(c),
        }
    }
    out
}

/// 写 TMX 1.4b。所有条目共用一个源语言。
pub fn write(srclang: &str, units: &[TmxUnit]) -> String {
    let mut s = String::new();
    s.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<tmx version=\"1.4\">\n");
    s.push_str(&format!(
        "  <header creationtool=\"Unilang\" creationtoolversion=\"{}\" segtype=\"sentence\" o-tmf=\"unilang\" adminlang=\"en\" srclang=\"{}\" datatype=\"plaintext\"/>\n  <body>\n",
        env!("CARGO_PKG_VERSION"),
        esc(srclang)
    ));
    for u in units {
        s.push_str("    <tu>\n");
        for (k, v) in &u.props {
            s.push_str(&format!(
                "      <prop type=\"{}\">{}</prop>\n",
                esc(k),
                esc(v)
            ));
        }
        for (l, t) in [(&u.source_lang, &u.source), (&u.target_lang, &u.target)] {
            s.push_str(&format!(
                "      <tuv xml:lang=\"{}\"><seg>{}</seg></tuv>\n",
                esc(l),
                esc(t)
            ));
        }
        s.push_str("    </tu>\n");
    }
    s.push_str("  </body>\n</tmx>\n");
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_then_read_roundtrip() {
        let units = vec![TmxUnit {
            source_lang: "en".into(),
            target_lang: "zh-Hans".into(),
            source: "Power & Core <b>\"q\" &#169;".into(),
            target: "能源 & 核心".into(),
            props: vec![("x-game".into(), "barotrauma".into())],
        }];
        let text = write("en", &units);
        assert_eq!(read(&text).unwrap(), units);
    }

    #[test]
    fn reads_inline_markup_and_multiple_targets() {
        let text = r#"<?xml version="1.0"?>
<tmx version="1.4"><header srclang="en-US" creationtool="x" segtype="sentence" o-tmf="x" adminlang="en" datatype="plaintext"/>
<body>
<tu><prop type="x-key">k1</prop><tuv xml:lang="en-US"><seg>Press <bpt i="1">&lt;b&gt;</bpt>OK<ept i="1">&lt;/b&gt;</ept> now<ph x="1"/> &#169;</seg></tuv>
<tuv xml:lang="zh-CN"><seg>现在按<bpt i="1">&lt;b&gt;</bpt>确定<ept i="1">&lt;/b&gt;</ept></seg></tuv>
<tuv xml:lang="ja"><seg>今すぐ OK</seg></tuv></tu>
</body></tmx>"#;
        let u = read(text).unwrap();
        assert_eq!(u.len(), 2);
        assert_eq!(u[0].source, "Press OK now ©");
        assert_eq!(u[0].target, "现在按确定");
        assert_eq!(u[0].target_lang, "zh-CN");
        assert_eq!(u[0].props, vec![("x-key".to_owned(), "k1".to_owned())]);
        assert_eq!(u[1].target_lang, "ja");
    }
    fn tmx(header_srclang: Option<&str>, tu_attrs: &str, tuvs: &[(&str, &str)]) -> String {
        let header = match header_srclang {
            Some(l) => format!("<header srclang=\"{l}\"/>"),
            None => "<header/>".into(),
        };
        let body: String = tuvs
            .iter()
            .map(|(l, t)| format!("<tuv xml:lang=\"{l}\"><seg>{t}</seg></tuv>"))
            .collect();
        format!("<tmx version=\"1.4\">{header}<body><tu{tu_attrs}>{body}</tu></body></tmx>")
    }

    #[test]
    fn srclang_region_suffix_mismatch_still_matches() {
        // header 与 tuv 只差地区后缀时不能整条丢弃（两个方向、未知归一的 de-AT、pt-BR）。
        for (src, tuv) in [
            ("en", "en-US"),
            ("en-US", "en"),
            ("de", "de-AT"),
            ("pt", "pt-BR"),
            ("zh", "zh-CN"),
        ] {
            let u = read(&tmx(Some(src), "", &[(tuv, "源"), ("ja", "訳")])).unwrap();
            assert_eq!(u.len(), 1, "{src} vs {tuv}");
            assert_eq!(u[0].source, "源");
            assert_eq!(u[0].target_lang, "ja");
        }
    }

    #[test]
    fn same_language_variant_is_not_a_target() {
        // en 源旁的 en-GB 归一后同为 en，不能生成 en→en 条目。
        let u = read(&tmx(
            Some("en"),
            "",
            &[("en", "Hello"), ("en-GB", "Hello"), ("zh-CN", "你好")],
        ))
        .unwrap();
        assert_eq!(u.len(), 1);
        assert_eq!(u[0].target_lang, "zh-CN");
        // pt 与 pt-BR 归一后不同：精确命中 pt 时 pt-BR 仍是合法译文变体。
        let u = read(&tmx(
            Some("pt"),
            "",
            &[("pt-BR", "Olá"), ("pt", "Olá"), ("zh", "你好")],
        ))
        .unwrap();
        assert_eq!(u.len(), 2);
        assert_eq!(u[0].source_lang, "pt");
        assert_eq!(u[0].target_lang, "pt-BR");
    }

    #[test]
    fn tu_srclang_overrides_header_and_all() {
        // tu 自己的 srclang 优先于 header。
        let u = read(&tmx(
            Some("en"),
            " srclang=\"fr\"",
            &[("fr", "Bonjour"), ("en", "Hello"), ("zh", "你好")],
        ))
        .unwrap();
        assert_eq!(u.len(), 2);
        assert!(u.iter().all(|x| x.source_lang == "fr"));
        // header 是 *all* 时靠 tu 的 srclang 定源；没有则以第一个 tuv 为源。
        let u = read(&tmx(
            Some("*all*"),
            " srclang=\"en\"",
            &[("zh", "你好"), ("en", "Hello")],
        ))
        .unwrap();
        assert_eq!(u.len(), 1);
        assert_eq!(u[0].source_lang, "en");
        let u = read(&tmx(Some("*all*"), "", &[("en", "Hello"), ("zh", "你好")])).unwrap();
        assert_eq!(u.len(), 1);
        assert_eq!(u[0].source_lang, "en");
        // header 缺 srclang 但 tu 有：不报错。
        let u = read(&tmx(None, " srclang=\"en\"", &[("en", "Hello"), ("zh", "你好")])).unwrap();
        assert_eq!(u.len(), 1);
    }

    #[test]
    fn distinct_scripts_and_empty_source_are_skipped() {
        // 简繁归一后不同：srclang zh-CN 时只有 zh-TW 变体不算源，整条跳过。
        let u = read(&tmx(Some("zh-CN"), "", &[("zh-TW", "繁"), ("en", "Hello")])).unwrap();
        assert!(u.is_empty());
        // 源 seg 为空不生成条目（与空译文对称）。
        let u = read(&tmx(Some("en"), "", &[("en", ""), ("zh", "你好")])).unwrap();
        assert!(u.is_empty());
    }

    #[test]
    fn empty_first_source_tuv_does_not_block_later_source() {
        // 空的精确源在前、有效精确源在后：取有效者，不整条丢弃。
        let u = read(&tmx(
            Some("en"),
            "",
            &[("en", ""), ("en", "Reactor"), ("zh", "反应堆")],
        ))
        .unwrap();
        assert_eq!(u.len(), 1);
        assert_eq!(u[0].source, "Reactor");
        // 空的精确源在前、只有地区变体有内容：退到前缀候选。
        // 用 pt/pt-BR 测这一档：canonical 保留两者的区分（en-GB、
        // de-AT 会被归一成 en、de，走的是精确档而非前缀档）。
        let u = read(&tmx(
            Some("pt"),
            "",
            &[("pt", ""), ("pt-BR", "Reator"), ("zh", "反应堆")],
        ))
        .unwrap();
        assert_eq!(u.len(), 1);
        assert_eq!(u[0].source_lang, "pt-BR");
        assert_eq!(u[0].source, "Reator");
        // 健康对照：有效精确源仍优先于排在前面的地区变体；
        // 源候选全部为空仍整条跳过。
        let u = read(&tmx(
            Some("pt"),
            "",
            &[("pt-BR", "Reator BR"), ("pt", "Reator"), ("zh", "反应堆")],
        ))
        .unwrap();
        assert_eq!(u[0].source_lang, "pt");
        assert_eq!(u[0].source, "Reator");
        let u = read(&tmx(
            Some("en"),
            "",
            &[("en", ""), ("en-GB", ""), ("zh", "反应堆")],
        ))
        .unwrap();
        assert!(u.is_empty());
    }

    #[test]
    fn write_escapes_all_xml_char_forms() {
        // 逐形态：标记字符、tab/LF/CR（含 CRLF）必须往返为原字符，
        // 不能被行尾/属性规范化吞掉；健康形态（普通文本、DEL/C1）原样。
        assert_eq!(esc("a&<>\"b"), "a&amp;&lt;&gt;&quot;b");
        assert_eq!(esc("a\tb\nc\rd\r\ne"), "a&#9;b&#10;c&#13;d&#13;&#10;e");
        assert_eq!(esc("普通 text \u{7f}\u{85}"), "普通 text \u{7f}\u{85}");

        let units = vec![TmxUnit {
            source_lang: "en".into(),
            target_lang: "zh-Hans".into(),
            source: "line1\r\nline2\rline3\t<tag>".into(),
            target: "第一行\n第二行".into(),
            props: vec![("x-key".into(), "k\t1".into())],
        }];
        let text = write("en", &units);
        assert!(!text.contains('\r'), "字面 CR 会被规范化：{text:?}");
        assert_eq!(read(&text).unwrap(), units);
    }

    #[test]
    fn write_replaces_chars_xml10_cannot_represent() {
        // C0 控制字符（tab/LF/CR 除外）与 U+FFFE/U+FFFF 在 XML 1.0 里
        // 连字符引用都不能表示：原样写出整个文件不是良构 XML。
        // 导出时替换为 U+FFFD，文件可被其他工具打开，重读得到替换后文本。
        for bad in ['\u{0}', '\u{7}', '\u{b}', '\u{c}', '\u{1b}', '\u{fffe}', '\u{ffff}'] {
            assert_eq!(esc(&format!("a{bad}b")), "a\u{fffd}b", "U+{:04X}", bad as u32);
        }
        let units = vec![TmxUnit {
            source_lang: "en".into(),
            target_lang: "zh-Hans".into(),
            source: "a\u{1}b".into(),
            target: "译\u{fffe}文".into(),
            props: vec![],
        }];
        let text = write("en", &units);
        assert!(!text.contains('\u{1}') && !text.contains('\u{fffe}'));
        let back = read(&text).unwrap();
        assert_eq!(back[0].source, "a\u{fffd}b");
        assert_eq!(back[0].target, "译\u{fffd}文");
    }
}
