//! Paradox Interactive 本地化 YAML（`l_english:` / `l_simp_chinese:`）：
//! 覆盖群星（Stellaris）、钢铁雄心 4（HOI4）、欧陆风云 4（EU4）、十字军之王 3（CK3）、维多利亚 3。
//!
//! 格式示例：
//! ```yaml
//! l_english:
//!  tech_lasers_1:0 "Red Lasers" # optional comment
//!  tech_lasers_1_desc:0 "Basic laser weaponry.\nLine 2."
//! ```
//! 无损写回：只替换双引号内部的字节区间，保留 UTF-8 BOM、版本号（`:0`）、注释、缩进与换行风格。

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use crate::text::{bom_len, line_of, newline};
use crate::{Entry, FormatError, Parsed, Splice, WriteOutcome, apply_splices};

struct Doc {
    parsed: Parsed,
    /// key → 双引号内部内容的字节区间（首次出现）。
    value_ranges: HashMap<String, Range<usize>>,
    /// 新增条目时的缩进（从已有条目推断，默认单空格）。
    indent: String,
    /// 新增条目的插入点（文件末尾或最后一行之后）。
    insert_at: usize,
}

fn unescape_pdx(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn escape_pdx(val: &str) -> String {
    let mut out = String::with_capacity(val.len());
    let mut chars = val.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' => out.push_str("\\\""),
            // CRLF 归一为一个 \n；孤立 CR 也是换行，不能静默丢弃。
            '\r' => {
                if chars.peek() != Some(&'\n') {
                    out.push_str("\\n");
                }
            }
            '\n' => out.push_str("\\n"),
            // 值模型里 `\n`、`§` 等反斜杠序列原样保留（游戏内换行/颜色码），
            // 不能无条件把反斜杠翻倍。但反斜杠紧跟 `"`、`\`、真实换行或位于
            // 值末尾时不翻倍会让闭合引号被转义、或重解析时反斜杠被吞掉，
            // 故只在这几种形态下写成 `\\`，与 unescape_pdx 互逆。
            '\\' => match chars.peek() {
                None | Some('"') | Some('\\') | Some('\n') | Some('\r') => out.push_str("\\\\"),
                Some(_) => out.push('\\'),
            },
            other => out.push(other),
        }
    }
    out
}

fn parse_doc(text: &str) -> Result<Doc, FormatError> {
    let mut parsed = Parsed::default();
    let mut value_ranges: HashMap<String, Range<usize>> = HashMap::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut indent: Option<String> = None;

    let start = bom_len(text);
    let mut pos = start;
    let bytes = text.as_bytes();
    while pos < bytes.len() {
        let line_start = pos;
        let line_end = text[pos..].find('\n').map_or(bytes.len(), |rel| pos + rel);
        let raw_line = text[line_start..line_end].trim_end_matches('\r');
        pos = if line_end < bytes.len() {
            line_end + 1
        } else {
            bytes.len()
        };

        let trimmed = raw_line.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        // 语言头行如 `l_english:` 或 `l_simp_chinese:`（没有双引号值）
        let ws_len = raw_line.len() - trimmed.len();
        let Some(colon_rel) = trimmed.find(':') else {
            continue;
        };
        let key = trimmed[..colon_rel].trim();
        if key.is_empty() || key.starts_with('#') {
            continue;
        }
        let after_colon = &trimmed[colon_rel + 1..];
        let Some(open_q_rel) = after_colon.find('"') else {
            // 语言头行（如 `l_english:`）
            continue;
        };
        // 校验冒号与左引号之间只含空白或数字版本号（如 `:0`）
        let between = after_colon[..open_q_rel].trim();
        if !between.is_empty() && !between.bytes().all(|b| b.is_ascii_digit()) {
            continue;
        }

        let content_start = line_start + ws_len + colon_rel + 1 + open_q_rel + 1;
        // 找匹配的未转义右双引号
        let mut i = content_start;
        let mut escaped = false;
        let mut close_q = None;
        while i < line_end {
            let b = bytes[i];
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                close_q = Some(i);
                break;
            }
            i += 1;
        }
        let Some(content_end) = close_q else {
            return Err(FormatError::Syntax {
                line: line_of(text, line_start),
                msg: format!("键 `{key}` 缺少闭合双引号"),
            });
        };

        if indent.is_none() && ws_len > 0 {
            indent = Some(raw_line[..ws_len].to_owned());
        }

        let value = unescape_pdx(&text[content_start..content_end]);
        let key_owned = key.to_owned();
        if seen.insert(key_owned.clone()) {
            value_ranges.insert(key_owned.clone(), content_start..content_end);
            parsed.entries.push(Entry {
                key: key_owned,
                value,
                line: line_of(text, line_start),
                is_override: false,
            });
        } else {
            parsed.duplicates.push(key_owned);
        }
    }

    Ok(Doc {
        parsed,
        value_ranges,
        indent: indent.unwrap_or_else(|| " ".into()),
        insert_at: text.len(),
    })
}

pub(crate) fn parse(text: &str) -> Result<Parsed, FormatError> {
    parse_doc(text).map(|d| d.parsed)
}

pub(crate) fn write(text: &str, updates: &[(String, String)]) -> Result<WriteOutcome, FormatError> {
    let doc = parse_doc(text)?;
    let existing: HashMap<&str, &str> = doc
        .parsed
        .entries
        .iter()
        .map(|e| (e.key.as_str(), e.value.as_str()))
        .collect();

    let mut splices = Vec::new();
    let mut inserts = Vec::new();
    let mut updated = 0usize;

    let mut seen = HashSet::new();
    for (k, v) in updates {
        // 同一个 key 出现多次时只取第一次（与 json/xml 写回一致）：
        // 重复已有 key 会生成同区间双 splice，第二次替换切进新值中间
        // 甚至吃掉闭合引号与注释；重复新 key 会插入两条同名条目。
        if !seen.insert(k.as_str()) {
            continue;
        }
        if let Some(range) = doc.value_ranges.get(k) {
            if existing
                .get(k.as_str())
                .is_some_and(|old| *old == v.as_str())
            {
                continue;
            }
            splices.push(Splice {
                range: range.clone(),
                with: escape_pdx(v),
            });
            updated += 1;
        } else {
            inserts.push((k.as_str(), v.as_str()));
        }
    }

    let inserted = inserts.len();
    if !inserts.is_empty() {
        let nl = newline(text);
        let mut block = String::new();
        if !text.is_empty() && !text.ends_with('\n') {
            block.push_str(nl);
        }
        for (k, v) in inserts {
            block.push_str(&doc.indent);
            block.push_str(k);
            block.push_str(":0 \"");
            block.push_str(&escape_pdx(v));
            block.push('"');
            block.push_str(nl);
        }
        splices.push(Splice {
            range: doc.insert_at..doc.insert_at,
            with: block,
        });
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

    #[test]
    fn roundtrip_preserves_bom_comments_and_versions() {
        let src = "\u{feff}l_english:\n # Weapon tech\n tech_laser:0 \"Red \\\"Laser\\\"\" # keep me\n tech_desc:1 \"Line 1\\nLine 2\"\n";
        let p = parse(src).unwrap();
        assert_eq!(p.entries.len(), 2);
        assert_eq!(p.entries[0].key, "tech_laser");
        assert_eq!(p.entries[0].value, "Red \"Laser\"");
        assert_eq!(p.entries[1].value, "Line 1\\nLine 2");

        let out = write(
            src,
            &[
                ("tech_laser".into(), "红色“激光”".into()),
                ("tech_new".into(), "新科技".into()),
            ],
        )
        .unwrap();
        assert_eq!(out.updated, 1);
        assert_eq!(out.inserted, 1);
        assert!(out.text.starts_with('\u{feff}'));
        assert!(out.text.contains("# Weapon tech"));
        assert!(out.text.contains("tech_laser:0 \"红色“激光”\" # keep me"));
        assert!(out.text.contains(" tech_new:0 \"新科技\"\n"));

        let reparsed = parse(&out.text).unwrap();
        assert_eq!(reparsed.entries.len(), 3);
        assert_eq!(reparsed.entries[0].value, "红色“激光”");
        assert_eq!(reparsed.entries[2].value, "新科技");
    }

    #[test]
    fn write_escapes_backslash_forms_without_touching_game_sequences() {
        // 逐形态：反斜杠+引号、结尾反斜杠、双反斜杠、双反斜杠+引号必须
        // 写回后重解析为原值；`\n` 字面序列与普通路径反斜杠保持原样。
        let cases = [
            r#"a\"b"#,
            r"a\",
            r"a\\b",
            r#"\\""#,
            r"a\nb",
            r"C:\path\to",
            r#"say "hi""#,
        ];
        for (i, value) in cases.iter().enumerate() {
            let src = "l_english:\n k:0 \"old\"\n";
            let out = write(src, &[("k".into(), (*value).into())]).unwrap();
            let reparsed = parse(&out.text)
                .unwrap_or_else(|e| panic!("形态 {i} {value:?} 写回后无法重解析：{e}"));
            assert_eq!(&reparsed.entries[0].value, value, "形态 {i}");
        }

        // 孤立 CR 与 CRLF 都归一为游戏内换行 \n，不静默丢弃。
        for value in ["a\rb", "a\r\nb", "a\nb"] {
            let src = "l_english:\n k:0 \"old\"\n";
            let out = write(src, &[("k".into(), value.into())]).unwrap();
            assert!(out.text.contains(r#"k:0 "a\nb""#), "{value:?} -> {:?}", out.text);
        }

        // 新增条目走同一转义路径。
        let src = "l_english:\n k:0 \"old\"\n";
        let out = write(src, &[("k2".into(), r#"a\"b"#.into())]).unwrap();
        let reparsed = parse(&out.text).unwrap();
        assert_eq!(reparsed.entries[1].value, r#"a\"b"#);
    }

    #[test]
    fn write_duplicate_update_keys_first_wins() {
        // 重复已有 key：只取第一次，闭合引号与注释不被第二次 splice 吃掉。
        let src = "l_english:\n k:0 \"old\" # c\n";
        let out = write(
            src,
            &[("k".into(), "x".into()), ("k".into(), "yy".into())],
        )
        .unwrap();
        assert_eq!(out.updated, 1);
        assert_eq!(out.text, "l_english:\n k:0 \"x\" # c\n");

        // 多字节首值同样只替换一次，不切进字符中间。
        let out = write(
            src,
            &[("k".into(), "红色激光".into()), ("k".into(), "蓝".into())],
        )
        .unwrap();
        assert_eq!(out.updated, 1);
        assert_eq!(parse(&out.text).unwrap().entries[0].value, "红色激光");

        // 重复新 key：只插入一条。
        let out = write(
            src,
            &[("n".into(), "甲".into()), ("n".into(), "乙".into())],
        )
        .unwrap();
        assert_eq!(out.inserted, 1);
        let reparsed = parse(&out.text).unwrap();
        assert_eq!(reparsed.entries.len(), 2);
        assert!(reparsed.duplicates.is_empty());
        assert_eq!(reparsed.entries[1].value, "甲");

        // 健康形态：唯一 key 的更新与新增原样保留。
        let out = write(
            src,
            &[("k".into(), "红色".into()), ("n".into(), "新".into())],
        )
        .unwrap();
        assert_eq!((out.updated, out.inserted), (1, 1));
        assert!(out.text.contains("k:0 \"红色\" # c"));
        assert!(out.text.contains(" n:0 \"新\"\n"));
    }
}
