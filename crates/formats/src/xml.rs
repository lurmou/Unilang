use std::collections::{HashMap, HashSet};
use std::ops::Range;

use quick_xml::Reader;
use quick_xml::events::Event;

use crate::text::{bom_len, indent_before, line_of, line_start, newline};
use crate::{Entry, FormatError, Parsed, Skipped, Splice, WriteOutcome, apply_splices};

pub(crate) struct XmlDoc {
    pub parsed: Parsed,
    /// 与 `parsed.entries` 一一对应。
    spans: Vec<XSpan>,
    /// 根结束标签 `</root>` 中 `<` 的位置。
    root_end: Option<usize>,
    /// 根元素本身是自闭合标签时的名字与整段区间（插入时展开成开/闭标签）。
    root_empty: Option<(String, Range<usize>)>,
}

struct XSpan {
    tag_start: usize,
    /// 普通元素：内部文本区间；自闭合元素：整个标签区间。
    range: Range<usize>,
    self_closing: bool,
}

/// 透明容器：它们的子元素按条目处理，容器本身不是条目。
/// Barotrauma 用 `<Override>` 包住要覆盖本体的文本。
fn is_container(name: &str) -> bool {
    name.eq_ignore_ascii_case("override")
}

struct Open {
    key: String,
    is_override: bool,
    /// 打开这个条目时元素栈的深度（含自身）。
    depth: usize,
    tag_start: usize,
    inner_start: usize,
    nested: bool,
    comment: bool,
}

pub(crate) fn parse(text: &str) -> Result<XmlDoc, FormatError> {
    let off = bom_len(text);
    let body = &text[off..];
    let mut reader = Reader::from_str(body);
    {
        let cfg = reader.config_mut();
        cfg.trim_text(false);
        cfg.check_end_names = true;
        cfg.expand_empty_elements = false;
    }

    let mut parsed = Parsed::default();
    let mut spans = Vec::new();
    let mut root_end = None;
    let mut root_empty = None;
    // 元素栈：(是否透明容器或根, 元素名)。名字用于 EOF 未闭合时定位残缺处。
    let mut stack: Vec<(bool, String)> = Vec::new();
    let mut open: Option<Open> = None;
    // 根元素本身是 <Override> 时，其子条目在游戏里同样是覆盖条目。
    let mut root_is_override = false;
    let mut seen = HashSet::new();
    // 当前位置能否开始一个条目：在根里、且根到这里之间全是透明容器。
    let entry_level = |stack: &[(bool, String)]| !stack.is_empty() && stack.iter().all(|c| c.0);

    let syntax = |pos: usize, msg: String| FormatError::Syntax {
        line: line_of(text, pos + off),
        msg,
    };

    loop {
        let before = reader.buffer_position() as usize;
        let ev = reader
            .read_event()
            .map_err(|e| syntax(reader.error_position() as usize, e.to_string()))?;
        let after = reader.buffer_position() as usize;
        match ev {
            Event::Start(e) => {
                let name = e.name().into_inner();
                if let Some(o) = open.as_mut() {
                    o.nested = true;
                    stack.push((false, name.to_owned()));
                } else if stack.is_empty() || (entry_level(&stack) && is_container(name)) {
                    // 根元素，或根下的透明容器。
                    if stack.is_empty() {
                        root_is_override = is_container(name);
                    }
                    stack.push((true, name.to_owned()));
                } else if entry_level(&stack) {
                    stack.push((false, name.to_owned()));
                    open = Some(Open {
                        key: name.to_owned(),
                        // 栈里除根外还有透明容器（或根本身是 Override）即覆盖条目。
                        is_override: root_is_override || stack.len() > 2,
                        depth: stack.len(),
                        tag_start: before,
                        inner_start: after,
                        nested: false,
                        comment: false,
                    });
                } else {
                    stack.push((false, name.to_owned()));
                }
            }
            Event::End(_) => {
                let closing_entry = open.as_ref().is_some_and(|o| o.depth == stack.len());
                stack.pop();
                if stack.is_empty() {
                    root_end = Some(before + off);
                }
                if closing_entry && let Some(o) = open.take() {
                    {
                        let line = line_of(text, o.tag_start + off);
                        if o.nested || o.comment {
                            parsed.skipped.push(Skipped {
                                key: o.key,
                                line,
                                reason: if o.nested {
                                    "含子元素"
                                } else {
                                    "含注释"
                                },
                            });
                        } else {
                            let raw = &body[o.inner_start..before];
                            let value = decode(raw).map_err(|m| syntax(o.inner_start, m))?;
                            push(
                                &mut parsed,
                                &mut spans,
                                &mut seen,
                                Entry {
                                    key: o.key,
                                    value,
                                    line,
                                    is_override: o.is_override,
                                },
                                XSpan {
                                    tag_start: o.tag_start + off,
                                    range: o.inner_start + off..before + off,
                                    self_closing: false,
                                },
                            );
                        }
                    }
                }
            }
            Event::Empty(e) => {
                if stack.is_empty() && root_end.is_none() && root_empty.is_none() {
                    // 根元素是自闭合标签：记下位置，插入新条目时展开它。
                    root_empty = Some((
                        e.name().into_inner().to_owned(),
                        before + off..after + off,
                    ));
                } else if let Some(o) = open.as_mut() {
                    o.nested = true;
                } else if entry_level(&stack) && !is_container(e.name().into_inner()) {
                    let key = e.name().into_inner().to_owned();
                    let line = line_of(text, before + off);
                    push(
                        &mut parsed,
                        &mut spans,
                        &mut seen,
                        Entry {
                            key,
                            value: String::new(),
                            line,
                            is_override: root_is_override || stack.len() > 1,
                        },
                        XSpan {
                            tag_start: before + off,
                            range: before + off..after + off,
                            self_closing: true,
                        },
                    );
                }
            }
            Event::Comment(_) => {
                if let Some(o) = open.as_mut()
                    && o.depth == stack.len()
                {
                    o.comment = true;
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }

    // quick-xml 在 EOF 时不校验元素是否全部闭合：根/容器/条目未闭合的截断
    // 文件会静默返回部分条目，未闭合条目连 skipped 都不进。导入侧据此把
    // 缺失条目标 obsolete、导出侧产出残缺文件，故此处必须报错。
    if let Some((_, name)) = stack.last() {
        return Err(syntax(
            body.len(),
            format!(
                "文件结束时元素 <{name}> 未闭合（共 {} 个未闭合元素），文件可能被截断",
                stack.len()
            ),
        ));
    }

    Ok(XmlDoc {
        parsed,
        spans,
        root_end,
        root_empty,
    })
}

fn push(
    parsed: &mut Parsed,
    spans: &mut Vec<XSpan>,
    seen: &mut HashSet<String>,
    entry: Entry,
    span: XSpan,
) {
    if !seen.insert(entry.key.clone()) {
        parsed.duplicates.push(entry.key.clone());
    }
    parsed.entries.push(entry);
    spans.push(span);
}

/// 解码元素内部原始文本：普通段做实体反转义，CDATA 段原样保留。
fn decode(raw: &str) -> Result<String, String> {
    const OPEN: &str = "<![CDATA[";
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(i) = rest.find(OPEN) {
        out.push_str(&unescape(&rest[..i])?);
        let after = &rest[i + OPEN.len()..];
        let end = after.find("]]>").ok_or("CDATA 未闭合")?;
        out.push_str(&after[..end]);
        rest = &after[end + 3..];
    }
    out.push_str(&unescape(rest)?);
    Ok(out)
}

fn unescape(s: &str) -> Result<String, String> {
    quick_xml::escape::unescape(s)
        .map(|c| c.into_owned())
        .map_err(|e| e.to_string())
}

fn escape(s: &str) -> String {
    quick_xml::escape::partial_escape(s).into_owned()
}

fn valid_name(key: &str) -> bool {
    let mut chars = key.chars();
    match chars.next() {
        Some(c) if c.is_alphabetic() || c == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | ':'))
}

/// 改根元素的属性（已有就改值，没有就加在标签末尾），其余字节不动。
pub fn set_root_attrs(text: &str, attrs: &[(&str, &str)]) -> Result<String, FormatError> {
    let off = bom_len(text);
    let body = &text[off..];
    let mut reader = Reader::from_str(body);
    let (start, end) = loop {
        let before = reader.buffer_position() as usize;
        match reader.read_event() {
            Ok(Event::Start(_)) | Ok(Event::Empty(_)) => {
                break (before + off, reader.buffer_position() as usize + off);
            }
            Ok(Event::Eof) => return Err(FormatError::NoRoot),
            Err(e) => {
                return Err(FormatError::Syntax {
                    line: line_of(text, reader.error_position() as usize + off),
                    msg: e.to_string(),
                });
            }
            _ => {}
        }
    };
    let mut tag = text[start..end].to_owned();
    for (k, v) in attrs {
        let val = escape(v).replace('"', "&quot;");
        let re = regex_lite(k);
        if let Some((a, b)) = re(&tag) {
            tag.replace_range(a..b, &format!("{k}=\"{val}\""));
        } else {
            let close = if tag.ends_with("/>") {
                tag.len() - 2
            } else {
                tag.len() - 1
            };
            tag.insert_str(close, &format!(" {k}=\"{val}\""));
        }
    }
    let mut out = text.to_owned();
    out.replace_range(start..end, &tag);
    Ok(out)
}

/// 在标签文本里找 `name="..."`（或单引号）的区间。不引入正则依赖。
/// 只认引号之外的属性名：别的属性值里出现的 ` language='en'` 不是属性，
/// 误改会把值改坏、真正的属性反而没设上。
fn regex_lite(name: &str) -> impl Fn(&str) -> Option<(usize, usize)> + '_ {
    move |tag: &str| {
        let bytes = tag.as_bytes();
        let mut i = 0;
        let mut quote: Option<u8> = None;
        while i < bytes.len() {
            let b = bytes[i];
            if let Some(q) = quote {
                if b == q {
                    quote = None;
                }
                i += 1;
                continue;
            }
            if b == b'"' || b == b'\'' {
                quote = Some(b);
                i += 1;
                continue;
            }
            if bytes[i..].starts_with(name.as_bytes()) {
                let a = i;
                let before_ok = a > 0 && bytes[a - 1].is_ascii_whitespace();
                let mut j = a + name.len();
                while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                    j += 1;
                }
                if before_ok && j < bytes.len() && bytes[j] == b'=' {
                    j += 1;
                    while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                        j += 1;
                    }
                    if j < bytes.len() && (bytes[j] == b'"' || bytes[j] == b'\'') {
                        let q = bytes[j];
                        if let Some(e) = tag[j + 1..].bytes().position(|c| c == q) {
                            return Some((a, j + 1 + e + 1));
                        }
                    }
                }
            }
            i += 1;
        }
        None
    }
}

pub(crate) fn write(text: &str, updates: &[(String, String)]) -> Result<WriteOutcome, FormatError> {
    let doc = parse(text)?;
    let mut index: HashMap<&str, usize> = HashMap::new();
    for (i, e) in doc.parsed.entries.iter().enumerate() {
        index.entry(e.key.as_str()).or_insert(i);
    }

    let mut splices = Vec::new();
    let mut inserts: Vec<(&str, &str)> = Vec::new();
    let mut seen = HashSet::new();
    for (key, value) in updates {
        // 同一个 key 出现多次时只取第一次。
        if !seen.insert(key.as_str()) {
            continue;
        }
        match index.get(key.as_str()) {
            Some(&i) => {
                if doc.parsed.entries[i].value == *value {
                    continue;
                }
                let span = &doc.spans[i];
                let with = if span.self_closing {
                    // 保留自闭合标签上的属性：`<k a="1"/>` → `<k a="1">v</k>`，
                    // 不能整段换成 `<k>v</k>` 把属性丢掉。
                    let tag = &text[span.range.clone()];
                    let open = tag
                        .strip_suffix("/>")
                        .expect("自闭合标签以 /> 结尾")
                        .trim_end();
                    format!("{open}>{}</{key}>", escape(value))
                } else {
                    escape(value)
                };
                splices.push(Splice {
                    range: span.range.clone(),
                    with,
                });
            }
            None => {
                if !valid_name(key) {
                    return Err(FormatError::InvalidXmlName(key.clone()));
                }
                inserts.push((key, value));
            }
        }
    }

    let updated = splices.len();
    let inserted = inserts.len();
    if !inserts.is_empty() {
        let nl = newline(text);
        let indent = doc
            .spans
            .last()
            .and_then(|s| indent_before(text, s.tag_start))
            .unwrap_or("  ");
        let mut block = String::new();
        for (k, v) in &inserts {
            block.push_str(&format!("{indent}<{k}>{}</{k}>{nl}", escape(v)));
        }
        if let Some(root_end) = doc.root_end {
            let at = if indent_before(text, root_end).is_some() {
                line_start(text, root_end)
            } else {
                block.insert_str(0, nl);
                root_end
            };
            splices.push(Splice {
                range: at..at,
                with: block,
            });
        } else if let Some((name, range)) = &doc.root_empty {
            // 自闭合根元素（`<infotexts/>`）与开/闭标签对等价：展开后插入，
            // 属性原样保留，标签之后的字节（换行、注释）不动。
            let tag = &text[range.clone()];
            let open = tag
                .strip_suffix("/>")
                .expect("自闭合标签以 /> 结尾")
                .trim_end();
            splices.push(Splice {
                range: range.clone(),
                with: format!("{open}>{nl}{block}</{name}>"),
            });
        } else {
            return Err(FormatError::NoRoot);
        }
    }

    Ok(WriteOutcome {
        text: apply_splices(text, splices),
        updated,
        inserted,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = concat!(
        "\u{feff}<?xml version=\"1.0\" encoding=\"utf-8\"?>\r\n",
        "<infotexts language=\"English\" nowhitespace=\"false\">\r\n",
        "  <!-- header -->\r\n",
        "  <a.one>Drives &amp; Buses</a.one>\r\n",
        "\r\n",
        "  <a.two><![CDATA[<b>raw</b>]]> tail</a.two>\r\n",
        "  <a.empty/>\r\n",
        "  <a.nested><x>1</x></a.nested>\r\n",
        "  <a.one>dup</a.one>\r\n",
        "</infotexts>\r\n",
    );

    fn kv(p: &Parsed) -> Vec<(&str, &str)> {
        p.entries
            .iter()
            .map(|e| (e.key.as_str(), e.value.as_str()))
            .collect()
    }

    #[test]
    fn parses_entries_entities_cdata_empty() {
        let d = parse(SAMPLE).unwrap();
        assert_eq!(
            kv(&d.parsed),
            vec![
                ("a.one", "Drives & Buses"),
                ("a.two", "<b>raw</b> tail"),
                ("a.empty", ""),
                ("a.one", "dup"),
            ]
        );
        assert_eq!(d.parsed.duplicates, vec!["a.one"]);
        assert_eq!(d.parsed.skipped.len(), 1);
        assert_eq!(d.parsed.entries[0].line, 4);
    }

    #[test]
    fn identity_write_is_byte_exact() {
        let d = parse(SAMPLE).unwrap();
        let ups: Vec<_> = d
            .parsed
            .entries
            .iter()
            .map(|e| (e.key.clone(), e.value.clone()))
            .collect();
        let out = write(SAMPLE, &ups).unwrap();
        assert!(!out.changed());
        assert_eq!(out.text, SAMPLE);
    }

    #[test]
    fn update_and_insert_preserve_everything_else() {
        let out = write(
            SAMPLE,
            &[
                ("a.one".into(), "驱动器 & 总线".into()),
                ("a.empty".into(), "空".into()),
                ("a.new".into(), "新 <条目>".into()),
            ],
        )
        .unwrap();
        assert_eq!((out.updated, out.inserted), (2, 1));
        let expected = SAMPLE
            .replace("Drives &amp; Buses", "驱动器 &amp; 总线")
            .replace("<a.empty/>", "<a.empty>空</a.empty>")
            .replace(
                "</infotexts>",
                "  <a.new>新 &lt;条目&gt;</a.new>\r\n</infotexts>",
            );
        assert_eq!(out.text, expected);
        let re = parse(&out.text).unwrap();
        assert!(
            re.parsed
                .entries
                .iter()
                .any(|e| e.key == "a.new" && e.value == "新 <条目>")
        );
    }

    #[test]
    fn insert_into_empty_root_on_one_line() {
        let src = "<infotexts language=\"Simplified Chinese\"></infotexts>";
        let out = write(src, &[("k".into(), "v".into())]).unwrap();
        assert_eq!(
            out.text,
            "<infotexts language=\"Simplified Chinese\">\n  <k>v</k>\n</infotexts>"
        );
    }


    #[test]
    fn insert_into_self_closing_root_expands_it() {
        // 自闭合根与开/闭标签对等价，插入不能报 NoRoot。
        for (src, want) in [
            ("<infotexts/>", "<infotexts>\n  <k>v</k>\n</infotexts>"),
            ("<infotexts />", "<infotexts>\n  <k>v</k>\n</infotexts>"),
            (
                "<infotexts language=\"English\"/>\n",
                "<infotexts language=\"English\">\n  <k>v</k>\n</infotexts>\n",
            ),
            (
                "\u{feff}<?xml version=\"1.0\"?>\r\n<infotexts/>\r\n",
                "\u{feff}<?xml version=\"1.0\"?>\r\n<infotexts>\r\n  <k>v</k>\r\n</infotexts>\r\n",
            ),
        ] {
            let out = write(src, &[("k".into(), "v".into())]).unwrap();
            assert_eq!(out.inserted, 1, "{src}");
            assert_eq!(out.text, want, "{src}");
            let re = parse(&out.text).unwrap();
            assert_eq!(kv(&re.parsed), vec![("k", "v")], "{src}");
        }
        // 健康对照：无插入时自闭合根原样不动；真没有根仍报错。
        let noop = write("<infotexts/>", &[]).unwrap();
        assert!(!noop.changed());
        assert_eq!(noop.text, "<infotexts/>");
        assert!(matches!(
            write("<!-- c -->", &[("k".into(), "v".into())]),
            Err(FormatError::NoRoot)
        ));
    }

    #[test]
    fn self_closing_update_preserves_attributes() {
        let src = "<r>\n  <a.empty lang=\"en\" note=\"x &amp; y\"/>\n  <b.spaced  />\n  <c.plain/>\n</r>\n";
        let out = write(
            src,
            &[
                ("a.empty".into(), "空".into()),
                ("b.spaced".into(), "乙".into()),
                ("c.plain".into(), "丙".into()),
            ],
        )
        .unwrap();
        assert_eq!(
            out.text,
            "<r>\n  <a.empty lang=\"en\" note=\"x &amp; y\">空</a.empty>\n  <b.spaced>乙</b.spaced>\n  <c.plain>丙</c.plain>\n</r>\n"
        );
    }

    #[test]
    fn rejects_bad_name() {
        assert!(matches!(
            write("<r></r>", &[("1bad".into(), "v".into())]),
            Err(FormatError::InvalidXmlName(_))
        ));
    }

    #[test]
    fn reports_syntax_line() {
        let err = parse("<r>\n<a>x</b>\n</r>").err().unwrap();
        assert!(matches!(err, FormatError::Syntax { line: 2, .. }), "{err}");
    }

    #[test]
    fn rejects_truncated_unclosed_elements() {
        // 元素层级未闭合（quick-xml EOF 不报错）：一律 Syntax，不得静默收部分条目。
        for src in [
            "<r><a>1</a>",                       // 根未闭合
            "<r><a>1</a><b>par",                 // 条目未闭合
            "<r><Override><a>1</a>",             // 容器未闭合
            "<r><a><x>1</x>",                    // 嵌套条目未闭合
            "<r><a><![CDATA[x]]>",               // CDATA 闭合但条目未闭合
            "\u{feff}<?xml version=\"1.0\"?>\n<r>\n<a>1</a>", // BOM+声明后截断
        ] {
            let err = parse(src).err().unwrap();
            assert!(matches!(err, FormatError::Syntax { .. }), "{src}: {err}");
        }
        // 错误定位到 EOF 行、报出最内层未闭合元素名。
        let err = parse("<r>\n<a>1</a>\n<b>par").err().unwrap();
        assert!(matches!(err, FormatError::Syntax { line: 3, .. }), "{err}");
        assert!(err.to_string().contains("<b>"), "{err}");
        // write 对截断文件更新已有 key 也必须报错，而非 splice 成功。
        assert!(matches!(
            write("<r><a>1</a>", &[("a".into(), "2".into())]),
            Err(FormatError::Syntax { .. })
        ));
        // 回归锁定：标签内部截断本就报错（quick-xml），不得被新检查掩盖。
        for src in ["<r><a", "<r><a k=\"x", "<r><!-- x", "<r><a><![CDATA[x"] {
            assert!(
                matches!(parse(src), Err(FormatError::Syntax { .. })),
                "{src}"
            );
        }
    }

    #[test]
    fn closed_forms_still_parse() {
        // 健康对照：闭合形态不得误报。
        for (src, want) in [
            ("<r><a>1</a></r>", vec![("a", "1")]),
            ("<r></r>", vec![]),
            ("<r><a></a><b/></r>", vec![("a", ""), ("b", "")]),
            ("<infotexts/>", vec![]),
            ("<infotexts language=\"English\"/>", vec![]),
            (
                "<r><Override><a>1</a></Override></r>\n<!-- tail -->\n",
                vec![("a", "1")],
            ),
            (
                "<r note=\"a > b\"><a>x &amp; &lt;y&gt;</a></r>",
                vec![("a", "x & <y>")],
            ),
        ] {
            let d = parse(src).unwrap();
            assert_eq!(kv(&d.parsed), want, "{src}");
        }
        assert_eq!(parse(SAMPLE).unwrap().parsed.entries.len(), 4);
    }
}

#[cfg(test)]
mod override_tests {
    use super::*;

    const OV: &str = "<infotexts language=\"English\">\n  <Override>\n    <!-- Items -->\n    <entityname.a>Acid Tank</entityname.a>\n    <entityname.b/>\n  </Override>\n  <plain.c>Plain</plain.c>\n</infotexts>\n";

    #[test]
    fn override_flag_marks_only_container_entries() {
        let src = "<infotexts>\
          <plain.a>甲</plain.a>\
          <Override><ov.b>乙</ov.b><ov.c/></Override>\
          <override><Override><ov.d>丁</ov.d></Override></override>\
          </infotexts>";
        let d = parse(src).unwrap();
        let flags: Vec<_> = d
            .parsed
            .entries
            .iter()
            .map(|e| (e.key.as_str(), e.is_override))
            .collect();
        assert_eq!(
            flags,
            vec![
                ("plain.a", false),
                ("ov.b", true),
                ("ov.c", true),
                ("ov.d", true)
            ]
        );
        // 根元素本身是 Override 时，子条目同样是覆盖条目（与游戏一致）。
        let d = parse("<Override><x.y>戊</x.y></Override>").unwrap();
        assert!(d.parsed.entries[0].is_override);
    }

    #[test]
    fn entries_inside_override_are_read_and_written_losslessly() {
        let d = parse(OV).unwrap();
        let keys: Vec<_> = d
            .parsed
            .entries
            .iter()
            .map(|e| (e.key.as_str(), e.value.as_str()))
            .collect();
        assert_eq!(
            keys,
            vec![
                ("entityname.a", "Acid Tank"),
                ("entityname.b", ""),
                ("plain.c", "Plain")
            ]
        );
        assert!(d.parsed.skipped.is_empty());
        let ups: Vec<_> = d
            .parsed
            .entries
            .iter()
            .map(|e| (e.key.clone(), e.value.clone()))
            .collect();
        assert_eq!(write(OV, &ups).unwrap().text, OV);
        let out = write(
            OV,
            &[
                ("entityname.a".into(), "硫酸罐".into()),
                ("new.k".into(), "新".into()),
            ],
        )
        .unwrap();
        assert!(out.text.contains("<entityname.a>硫酸罐</entityname.a>"));
        assert!(
            out.text.contains("  <new.k>新</new.k>\n</infotexts>"),
            "{}",
            out.text
        );
    }
}

#[cfg(test)]
mod root_attr_tests {
    use super::*;

    #[test]
    fn replaces_and_adds_root_attrs() {
        let src = "<?xml version=\"1.0\"?>\n<!-- c -->\n<infotexts language=\"English\" nowhitespace='false' translatedname=\"English\">\n  <a>x</a>\n</infotexts>\n";
        let out = set_root_attrs(
            src,
            &[
                ("language", "Simplified Chinese"),
                ("nowhitespace", "true"),
                ("extra", "1"),
            ],
        )
        .unwrap();
        assert_eq!(
            out,
            src.replace("language=\"English\" nowhitespace='false' translatedname=\"English\"", "language=\"Simplified Chinese\" nowhitespace=\"true\" translatedname=\"English\" extra=\"1\"")
        );
    }

    #[test]
    fn attr_name_inside_another_value_is_not_the_attribute() {
        // note 的值里有 ` language='en'`：不能改它，要另加真正的 language。
        let src = "<infotexts note=\" language='en'\"/>\n";
        let out = set_root_attrs(src, &[("language", "Simplified Chinese")]).unwrap();
        assert_eq!(
            out,
            "<infotexts note=\" language='en'\" language=\"Simplified Chinese\"/>\n"
        );
        // 值里有假的、后面有真的：只改真的。
        let src = "<infotexts note=' language=\"en\"' language=\"fr\">\n</infotexts>\n";
        let out = set_root_attrs(src, &[("language", "zh")]).unwrap();
        assert_eq!(
            out,
            "<infotexts note=' language=\"en\"' language=\"zh\">\n</infotexts>\n"
        );
    }
}
