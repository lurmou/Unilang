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

/// 兼容多格式术语导入：支持标准 CSV/TSV（含中英文别名表头）及 JSON（LinguaGacha/GalTransl 风格数组或键值对象）。
pub fn read_flexible(text: &str) -> Result<Vec<Term>, TermIoError> {
    let trimmed = text.trim_start_matches('\u{feff}').trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    if trimmed.starts_with('[') || trimmed.starts_with('{') {
        return read_json_glossary(trimmed);
    }
    let first_line = trimmed.lines().next().unwrap_or("");
    let delimiter = if first_line.matches('\t').count() > first_line.matches(',').count() {
        b'\t'
    } else {
        b','
    };
    let mut r = csv::ReaderBuilder::new()
        .delimiter(delimiter)
        .flexible(true)
        .trim(csv::Trim::Fields)
        .from_reader(trimmed.as_bytes());
    let headers = r
        .headers()
        .map_err(|e| TermIoError::Csv {
            line: 1,
            msg: e.to_string(),
        })?
        .iter()
        .map(|h| h.trim_start_matches('\u{feff}').trim().to_ascii_lowercase())
        .collect::<Vec<_>>();
    let find_any = |aliases: &[&str]| headers.iter().position(|h| aliases.iter().any(|a| h == a));
    let src = find_any(&[
        "source", "src", "原文", "英文", "term", "english", "en", "key",
    ])
    .ok_or(TermIoError::MissingColumn("source / 原文"))?;
    let tgt = find_any(&[
        "target",
        "dst",
        "tgt",
        "译文",
        "中文",
        "translation",
        "chinese",
        "zh",
    ])
    .ok_or(TermIoError::MissingColumn("target / 译文"))?;
    let pos = find_any(&["pos", "词性"]);
    let note = find_any(&["note", "info", "comment", "备注", "说明"]);
    let forb = find_any(&["forbidden", "禁用", "不要译成"]);
    let case = find_any(&["case_sensitive", "区分大小写"]);
    let appr = find_any(&["approved", "已确认"]);

    let mut out = Vec::new();
    for rec in r.records() {
        let rec = rec.map_err(|e| TermIoError::Csv {
            line: e.position().map_or(0, |p| p.line()),
            msg: e.to_string(),
        })?;
        let get = |i: Option<usize>| i.and_then(|i| rec.get(i));
        let source = get(Some(src)).unwrap_or("").trim().to_owned();
        if source.is_empty() {
            continue;
        }
        out.push(Term {
            source,
            target: get(Some(tgt)).unwrap_or("").trim().to_owned(),
            pos: opt(get(pos)),
            note: opt(get(note)),
            forbidden: get(forb)
                .map(|f| {
                    f.split(['|', '、', '，'])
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

fn read_json_glossary(trimmed: &str) -> Result<Vec<Term>, TermIoError> {
    let val: serde_json::Value = serde_json::from_str(trimmed).map_err(|e| TermIoError::Csv {
        line: 1,
        msg: format!("JSON 解析失败：{e}"),
    })?;
    let mut out = Vec::new();
    match val {
        serde_json::Value::Array(arr) => {
            for item in arr {
                let Some(obj) = item.as_object() else {
                    continue;
                };
                // 别名按序取第一个非空字符串：空/纯空白别名不占位，
                // 否则模板留下的空字段会挡住后面的有效别名（整条丢弃或译文变空）。
                let pick = |keys: &[&str]| {
                    keys.iter().find_map(|k| {
                        obj.get(*k)
                            .and_then(|v| v.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                    })
                };
                let Some(source) = pick(&["source", "src", "原文", "term"]) else {
                    continue;
                };
                let target = pick(&["target", "dst", "tgt", "译文"]).unwrap_or_default();
                let note = pick(&["note", "info", "comment", "备注"]);
                out.push(Term {
                    source,
                    target,
                    pos: pick(&["pos"]),
                    note,
                    forbidden: Vec::new(),
                    case_sensitive: obj
                        .get("case_sensitive")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false),
                    approved: true,
                });
            }
        }
        serde_json::Value::Object(map) => {
            for (k, v) in map {
                let s = k.trim();
                if s.is_empty() {
                    continue;
                }
                if let Some(t) = v.as_str() {
                    out.push(Term::new(s, t.trim()));
                } else if let Some(obj) = v.as_object() {
                    // 与数组形同口径：空/纯空白/非字符串的 target、note
                    // 不挡住后面的 dst、info 别名。
                    let pick = |keys: &[&str]| {
                        keys.iter().find_map(|k| {
                            obj.get(*k)
                                .and_then(|v| v.as_str())
                                .map(str::trim)
                                .filter(|v| !v.is_empty())
                                .map(str::to_owned)
                        })
                    };
                    let target = pick(&["target", "dst"]).unwrap_or_default();
                    let note = pick(&["note", "info"]);
                    let mut term = Term::new(s, target);
                    term.note = note;
                    out.push(term);
                }
            }
        }
        _ => {
            return Err(TermIoError::Csv {
                line: 1,
                msg: "JSON 术语表应为数组或对象".into(),
            });
        }
    }
    Ok(out)
}

/// 读取 TBX：每个 `<termEntry>`（或 TBX v3 的 `<conceptEntry>`）里，
/// 取 `source_lang` 的第一个 `<term>` 作原文、`target_lang` 的第一个 `<term>` 作译文。
/// 语言比较前两侧都经 `unilang_core::lang::canonical` 归一：调用方传的是规范标签
/// （简体为 `zh-Hans`、繁体为 `zh-Hant`），TBX 文件里却常见地区写法
/// （`zh-CN`/`zh-TW`/`zh-HK`），只做小写与 `_`→`-` 时前缀匹配不上，译文会被整条丢掉。
/// 归一后仍接受前缀匹配，兜住 `de` 对 `de-AT`、`pt` 对 `pt-BR` 这类地区变体。
pub fn read_tbx(
    text: &str,
    source_lang: &str,
    target_lang: &str,
) -> Result<Vec<Term>, TermIoError> {
    use quick_xml::Reader;
    use quick_xml::events::Event;

    // canonical 的输出带规范大小写（zh-Hans/pt-BR），比较前统一小写。
    let norm = |s: &str| unilang_core::lang::canonical(s).to_ascii_lowercase();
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
            // CDATA 是字符数据的另一种写法（XML 1.0 §2.7），与普通文本等价：
            // 不收会让纯 CDATA 的原文整条丢弃、译文变空、混合形态被截断。
            // 与 TMX 读取（crates/tm/src/tmx.rs）同口径，原样保留不做实体解码。
            Event::CData(c) if in_term => buf.push_str(&c.into_inner()),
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
                    // 空 term 不占位：同一 langSet 里排在前面的空/纯空白
                    // tig 不能挡住后面真正有内容的 term，否则原文整条
                    // 丢弃、译文变空。取第一个非空 term。
                    if !v.is_empty()
                        && let Some(l) = &lang
                    {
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

    #[test]
    fn tbx_matches_canonical_tags_against_regional_file_tags() {
        // 调用方（ops::terms::Langs）传规范标签 zh-Hans/zh-Hant，文件里是地区写法。
        let tbx = r#"<?xml version="1.0"?>
<martif type="TBX-Basic"><text><body>
<termEntry id="1">
  <langSet xml:lang="en-US"><tig><term>Storage Bus</term></tig></langSet>
  <langSet xml:lang="zh-CN"><tig><term>存储总线</term></tig></langSet>
</termEntry>
<termEntry id="2">
  <langSet xml:lang="en"><tig><term>Reactor</term></tig></langSet>
  <langSet xml:lang="zh-TW"><tig><term>反應爐</term></tig></langSet>
</termEntry>
<termEntry id="3">
  <langSet xml:lang="en-GB"><tig><term>Coilgun</term></tig></langSet>
  <langSet xml:lang="zh"><tig><term>电磁枪</term></tig></langSet>
</termEntry>
</body></text></martif>"#;
        // 简体：zh-CN 与裸 zh 都归一到 zh-Hans；zh-TW 是繁体，不串进来。
        let hans = read_tbx(tbx, "en", "zh-Hans").unwrap();
        assert_eq!(
            hans,
            vec![
                Term::new("Storage Bus", "存储总线"),
                Term::new("Reactor", ""),
                Term::new("Coilgun", "电磁枪"),
            ]
        );
        // 繁体：zh-TW 归一到 zh-Hant；裸 zh 按规范口径是简体，不再被前缀误认成繁体。
        let hant = read_tbx(tbx, "en", "zh-Hant").unwrap();
        assert_eq!(hant[1], Term::new("Reactor", "反應爐"));
        assert_eq!(hant[0].target, "");
        assert_eq!(hant[2].target, "");
        // 健康对照：文件与调用方同为规范写法、地区变体前缀兜底，都不变。
        let de = r#"<martif><text><body><termEntry>
  <langSet xml:lang="de-AT"><tig><term>Reaktor</term></tig></langSet>
  <langSet xml:lang="zh-Hans"><tig><term>反应堆</term></tig></langSet>
</termEntry></body></text></martif>"#;
        assert_eq!(
            read_tbx(de, "de", "zh-Hans").unwrap(),
            vec![Term::new("Reaktor", "反应堆")]
        );
    }

    #[test]
    fn tbx_reads_cdata_terms() {
        // CDATA 与普通文本/实体写法等价：纯 CDATA 原文此前整条丢弃、
        // 纯 CDATA 译文变空、文本+CDATA+实体混合形态被截断。
        let tbx = r#"<martif><text><body>
<termEntry id="1">
  <langSet xml:lang="en"><tig><term><![CDATA[Reactor & Core]]></term></tig></langSet>
  <langSet xml:lang="zh-CN"><tig><term><![CDATA[反应堆]]></term></tig></langSet>
</termEntry>
<termEntry id="2">
  <langSet xml:lang="en"><tig><term>A <![CDATA[< B]]> &amp; C</term></tig></langSet>
  <langSet xml:lang="zh-CN"><tig><term>甲<![CDATA[乙]]>丙</term></tig></langSet>
</termEntry>
<termEntry id="3">
  <langSet xml:lang="en"><tig><term><![CDATA[  Coilgun  ]]></term></tig></langSet>
  <langSet xml:lang="zh-CN"><tig><term>电磁枪</term></tig></langSet>
</termEntry>
</body></text></martif>"#;
        assert_eq!(
            read_tbx(tbx, "en", "zh-Hans").unwrap(),
            vec![
                Term::new("Reactor & Core", "反应堆"),
                Term::new("A < B & C", "甲乙丙"),
                Term::new("Coilgun", "电磁枪"),
            ]
        );
        // 健康对照：普通文本与实体写法不变（tbx_basic 已覆盖，此处同文件混排）。
        let plain = r#"<martif><text><body><termEntry>
  <langSet xml:lang="en"><tig><term>Storage Bus</term></tig></langSet>
  <langSet xml:lang="zh-CN"><tig><term>存储总线</term></tig></langSet>
</termEntry></body></text></martif>"#;
        assert_eq!(
            read_tbx(plain, "en", "zh-Hans").unwrap(),
            vec![Term::new("Storage Bus", "存储总线")]
        );
    }

    #[test]
    fn tbx_empty_first_term_does_not_block_later_term() {
        // 逐形态：原文空/纯空白在前、译文空在前，都应取同语言后续的
        // 第一个非空 term；有效 term 在前时仍取它（健康对照）；
        // 全部为空仍整条丢弃。
        let tbx = r#"<martif><text><body>
<termEntry id="1">
  <langSet xml:lang="en"><tig><term></term></tig><tig><term>Reactor</term></tig></langSet>
  <langSet xml:lang="zh-CN"><tig><term>反应堆</term></tig></langSet>
</termEntry>
<termEntry id="2">
  <langSet xml:lang="en"><tig><term>   </term></tig><tig><term>Coilgun</term></tig></langSet>
  <langSet xml:lang="zh-CN"><tig><term></term></tig><tig><term>电磁枪</term></tig></langSet>
</termEntry>
<termEntry id="3">
  <langSet xml:lang="en"><tig><term>Storage Bus</term></tig><tig><term></term></tig></langSet>
  <langSet xml:lang="zh-CN"><tig><term>存储总线</term></tig><tig><term>总线</term></tig></langSet>
</termEntry>
<termEntry id="4">
  <langSet xml:lang="en"><tig><term></term></tig></langSet>
  <langSet xml:lang="zh-CN"><tig><term>无源</term></tig></langSet>
</termEntry>
</body></text></martif>"#;
        assert_eq!(
            read_tbx(tbx, "en", "zh-Hans").unwrap(),
            vec![
                Term::new("Reactor", "反应堆"),
                Term::new("Coilgun", "电磁枪"),
                Term::new("Storage Bus", "存储总线"),
            ]
        );
    }

    #[test]
    fn flexible_reads_tsv_aliases_and_json() {
        let tsv = "\u{feff}原文\t译文\t备注\nPower Core\t能源核心\t设备\n";
        let a = read_flexible(tsv).unwrap();
        assert_eq!(a.len(), 1);
        assert_eq!(a[0].source, "Power Core");
        assert_eq!(a[0].target, "能源核心");
        assert_eq!(a[0].note.as_deref(), Some("设备"));

        let j_arr = r#"[{"src":"Husk","dst":"画皮","info":"怪物"}]"#;
        let b = read_flexible(j_arr).unwrap();
        assert_eq!(b.len(), 1);
        assert_eq!(b[0].source, "Husk");
        assert_eq!(b[0].target, "画皮");

        let j_obj = r#"{"Coilgun":"电磁枪"}"#;
        let c = read_flexible(j_obj).unwrap();
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].target, "电磁枪");
    }

    #[test]
    fn flexible_json_empty_alias_does_not_block_valid_alias() {
        // 数组形：空/纯空白的首选别名不占位，后面的有效别名照常取。
        let arr = r#"[
            {"source":"","src":"Reactor","target":"","dst":"反应堆","note":"","info":"设备"},
            {"source":"  ","原文":"Coilgun","target":" ","译文":"电磁枪"},
            {"src":"","term":"Husk","dst":"","tgt":"画皮","info":" ","comment":"怪物"}
        ]"#;
        let a = read_flexible(arr).unwrap();
        assert_eq!(a.len(), 3, "{a:?}");
        assert_eq!(
            (a[0].source.as_str(), a[0].target.as_str(), a[0].note.as_deref()),
            ("Reactor", "反应堆", Some("设备"))
        );
        assert_eq!(
            (a[1].source.as_str(), a[1].target.as_str()),
            ("Coilgun", "电磁枪")
        );
        assert_eq!(
            (a[2].source.as_str(), a[2].target.as_str(), a[2].note.as_deref()),
            ("Husk", "画皮", Some("怪物"))
        );

        // 对象形：空/非字符串 target、note 同样不挡 dst、info。
        let obj = r#"{
            "Reactor": {"target":"","dst":"反应堆","note":"","info":"设备"},
            "Coilgun": {"target":3,"dst":"电磁枪","note":null,"info":"武器"}
        }"#;
        let b = read_flexible(obj).unwrap();
        assert_eq!(b.len(), 2, "{b:?}");
        let by_src = |s: &str| b.iter().find(|t| t.source == s).unwrap();
        assert_eq!(by_src("Reactor").target, "反应堆");
        assert_eq!(by_src("Reactor").note.as_deref(), Some("设备"));
        assert_eq!(by_src("Coilgun").target, "电磁枪");
        assert_eq!(by_src("Coilgun").note.as_deref(), Some("武器"));

        // 健康对照：首选别名有效时仍优先于后面的别名；全部为空的条目仍跳过，
        // 非字符串原文别名不挡后续字符串别名（既有口径不变）。
        let healthy = r#"[
            {"source":"Reactor","src":"Other","target":"反应堆","dst":"别译"},
            {"source":"","src":"  "},
            {"source":3,"src":"Coilgun","dst":"电磁枪"}
        ]"#;
        let c = read_flexible(healthy).unwrap();
        assert_eq!(c.len(), 2, "{c:?}");
        assert_eq!(
            (c[0].source.as_str(), c[0].target.as_str()),
            ("Reactor", "反应堆")
        );
        assert_eq!(
            (c[1].source.as_str(), c[1].target.as_str()),
            ("Coilgun", "电磁枪")
        );
    }
}
