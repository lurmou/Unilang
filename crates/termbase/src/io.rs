//! 术语交换：CSV（读写）与 TBX（读，TBX-Basic 常见子集）。
//!
//! CSV 列：`source,target,pos,note,forbidden,case_sensitive,approved`
//! `forbidden` 用 `|` 分隔多个；`case_sensitive`、`approved` 接受 `1/0/true/false/yes/no`，
//! 缺省分别为 false、true。只有 `source`、`target` 两列也可以。

use crate::Term;

#[derive(Debug, thiserror::Error)]
pub enum TermIoError {
    #[error("CSV 第 {line} 行：{msg}")]
    Csv { line: u64, msg: String },
    #[error("CSV 缺少 `{0}` 列")]
    MissingColumn(&'static str),
    #[error("TBX 解析失败：{0}")]
    Tbx(String),
}

fn flag(s: &str, default: bool) -> bool {
    match s.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "y" => true,
        "0" | "false" | "no" | "n" => false,
        _ => default,
    }
}

fn opt(s: Option<&str>) -> Option<String> {
    s.map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

pub fn read_csv(text: &str) -> Result<Vec<Term>, TermIoError> {
    let mut r = csv::ReaderBuilder::new()
        .flexible(true)
        .trim(csv::Trim::Fields)
        .from_reader(text.as_bytes());
    let headers = r
        .headers()
        .map_err(|e| TermIoError::Csv {
            line: 1,
            msg: e.to_string(),
        })?
        .iter()
        .map(|h| h.trim_start_matches('\u{feff}').to_ascii_lowercase())
        .collect::<Vec<_>>();
    let col = |name: &str| headers.iter().position(|h| h == name);
    let src = col("source").ok_or(TermIoError::MissingColumn("source"))?;
    let tgt = col("target").ok_or(TermIoError::MissingColumn("target"))?;
    let (pos, note, forb, case, appr) = (
        col("pos"),
        col("note"),
        col("forbidden"),
        col("case_sensitive"),
        col("approved"),
    );
    let mut out = Vec::new();
    for rec in r.records() {
        let rec = rec.map_err(|e| TermIoError::Csv {
            line: e.position().map_or(0, |p| p.line()),
            msg: e.to_string(),
        })?;
        let get = |i: Option<usize>| i.and_then(|i| rec.get(i));
        let source = get(Some(src)).unwrap_or("").to_owned();
        if source.is_empty() {
            continue;
        }
        out.push(Term {
            source,
            target: get(Some(tgt)).unwrap_or("").to_owned(),
            pos: opt(get(pos)),
            note: opt(get(note)),
            forbidden: get(forb)
                .map(|f| {
                    f.split('|')
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default(),
            case_sensitive: get(case).is_some_and(|v| flag(v, false)),
            approved: get(appr).is_none_or(|v| flag(v, true)),
        });
    }
    Ok(out)
}

pub fn write_csv(terms: &[Term]) -> String {
    let mut w = csv::Writer::from_writer(Vec::new());
    w.write_record([
        "source",
        "target",
        "pos",
        "note",
        "forbidden",
        "case_sensitive",
        "approved",
    ])
    .expect("写内存不会失败");
    for t in terms {
        w.write_record([
            t.source.as_str(),
            t.target.as_str(),
            t.pos.as_deref().unwrap_or(""),
            t.note.as_deref().unwrap_or(""),
            &t.forbidden.join("|"),
            if t.case_sensitive { "1" } else { "0" },
            if t.approved { "1" } else { "0" },
        ])
        .expect("写内存不会失败");
    }
    String::from_utf8(w.into_inner().expect("写内存不会失败")).expect("CSV 输出是 UTF-8")
}

/// 读取 TBX：每个 `<termEntry>`（或 TBX v3 的 `<conceptEntry>`）里，
/// 取 `source_lang` 的第一个 `<term>` 作原文、`target_lang` 的第一个 `<term>` 作译文。
/// 语言比较前先做 `unilang_core` 风格的小写与 `_`→`-` 处理，并接受前缀匹配（`zh` 匹配 `zh-CN`）。
pub fn read_tbx(
    text: &str,
    source_lang: &str,
    target_lang: &str,
) -> Result<Vec<Term>, TermIoError> {
    use quick_xml::Reader;
    use quick_xml::events::Event;

    let norm = |s: &str| s.trim().to_ascii_lowercase().replace('_', "-");
    let (sl, tl) = (norm(source_lang), norm(target_lang));
    let lang_is = |have: &str, want: &str| {
        have == want
            || have.starts_with(&format!("{want}-"))
            || want.starts_with(&format!("{have}-"))
    };

    let mut r = Reader::from_str(text);
    r.config_mut().trim_text(false);
    let mut out = Vec::new();
    let (mut src, mut tgt): (Option<String>, Option<String>) = (None, None);
    let mut lang: Option<String> = None;
    let mut in_term = false;
    let mut buf = String::new();
    loop {
        match r
            .read_event()
            .map_err(|e| TermIoError::Tbx(e.to_string()))?
        {
            Event::Start(e) => match e.name().into_inner() {
                "termEntry" | "conceptEntry" => (src, tgt) = (None, None),
                "langSet" | "langSec" => {
                    lang = e
                        .attributes()
                        .flatten()
                        .find(|a| a.key.into_inner() == "xml:lang")
                        .and_then(|a| a.normalized_value(quick_xml::XmlVersion::Implicit1_0).ok())
                        .map(|v| norm(&v));
                }
                "term" => {
                    in_term = true;
                    buf.clear();
                }
                _ => {}
            },
            Event::Text(t) if in_term => buf.push_str(&t.xml10_content()),
            Event::GeneralRef(g) if in_term => {
                if let Ok(Some(c)) = g.resolve_char_ref() {
                    buf.push(c);
                } else {
                    buf.push_str(match g.into_inner().as_ref() {
                        "amp" => "&",
                        "lt" => "<",
                        "gt" => ">",
                        "quot" => "\"",
                        "apos" => "'",
                        _ => "",
                    });
                }
            }
            Event::End(e) => match e.name().into_inner() {
                "term" => {
                    in_term = false;
                    let v = buf.trim().to_owned();
                    if let Some(l) = &lang {
                        if lang_is(l, &sl) && src.is_none() {
                            src = Some(v);
                        } else if lang_is(l, &tl) && tgt.is_none() {
                            tgt = Some(v);
                        }
                    }
                }
                "termEntry" | "conceptEntry" => {
                    if let Some(s) = src.take().filter(|s| !s.is_empty()) {
                        out.push(Term::new(s, tgt.take().unwrap_or_default()));
                    }
                }
                _ => {}
            },
            Event::Eof => break,
            _ => {}
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_roundtrip_and_defaults() {
        let mut t = Term::new("Power Core", "能源核心");
        t.forbidden = vec!["动力核心".into(), "电源核心".into()];
        t.note = Some("游戏 UI 用语, 含逗号".into());
        let text = write_csv(&[t.clone()]);
        assert_eq!(read_csv(&text).unwrap(), vec![t]);

        let minimal = "\u{feff}Source,Target\nDrive,驱动器\n,空\n";
        let r = read_csv(minimal).unwrap();
        assert_eq!(r, vec![Term::new("Drive", "驱动器")]);
    }

    #[test]
    fn csv_requires_columns() {
        assert!(matches!(
            read_csv("a,b\n1,2\n"),
            Err(TermIoError::MissingColumn("source"))
        ));
    }

    #[test]
    fn tbx_basic() {
        let tbx = r#"<?xml version="1.0"?>
<martif type="TBX-Basic"><text><body>
<termEntry id="1">
  <langSet xml:lang="en-US"><tig><term>Storage Bus</term></tig></langSet>
  <langSet xml:lang="zh-CN"><tig><term>存储总线</term></tig></langSet>
</termEntry>
<termEntry id="2"><langSet xml:lang="en"><tig><term>Reactor &amp; Core</term></tig></langSet></termEntry>
</body></text></martif>"#;
        let r = read_tbx(tbx, "en", "zh-cn").unwrap();
        assert_eq!(
            r,
            vec![
                Term::new("Storage Bus", "存储总线"),
                Term::new("Reactor & Core", "")
            ]
        );
    }
}
