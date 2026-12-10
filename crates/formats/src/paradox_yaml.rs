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
    for c in val.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\r' => {}
            '\n' => out.push_str("\\n"),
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

    for (k, v) in updates {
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
}
