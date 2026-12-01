//! TMX 1.4b 读写（OmegaT、memoQ、Trados、Weblate 都支持）。
//!
//! 读取时 `<seg>` 里的行内标记（`<bpt>`、`<ph>` 等）连同其内容一律跳过：
//! 它们携带的是原格式代码，不属于译文。

use quick_xml::Reader;
use quick_xml::escape::partial_escape;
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
            "tu" => self.tu = Some(Tu::default()),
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
        let src = self
            .srclang
            .as_deref()
            .ok_or(TmxError::NoSourceLang)?
            .to_ascii_lowercase();
        let Some((sl, s)) = tu.tuvs.iter().find(|(l, _)| l.to_ascii_lowercase() == src) else {
            return Ok(());
        };
        for (l, t) in &tu.tuvs {
            if l.to_ascii_lowercase() != src && !t.is_empty() {
                out.push(TmxUnit {
                    source_lang: sl.clone(),
                    target_lang: l.clone(),
                    source: s.clone(),
                    target: t.clone(),
                    props: tu.props.clone(),
                });
            }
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

fn esc(s: &str) -> String {
    partial_escape(s).replace('"', "&quot;")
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
}
