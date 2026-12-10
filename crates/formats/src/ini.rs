//! INI / Properties / Key=Value 文本格式：
//! 支持可选 `[Section]` 分节、`;` 与 `#` 注释、以及保留原样空白与注释的无损写回。
//!
//! 节内键名编码为 `Section.key`，全局键名保持 `key`。

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use crate::text::{bom_len, line_of, newline};
use crate::{Entry, FormatError, Parsed, Splice, WriteOutcome, apply_splices};

struct Doc {
    parsed: Parsed,
    /// full_key → 值字节区间（若原值带双引号，为引号内部区间）。
    value_ranges: HashMap<String, (Range<usize>, bool)>,
    /// 每个分节的末尾插入位置。
    section_ends: HashMap<String, usize>,
    file_end: usize,
}

fn parse_doc(text: &str) -> Result<Doc, FormatError> {
    let mut parsed = Parsed::default();
    let mut value_ranges: HashMap<String, (Range<usize>, bool)> = HashMap::new();
    let mut section_ends: HashMap<String, usize> = HashMap::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut current_section: Option<String> = None;

    let bytes = text.as_bytes();
    let mut pos = bom_len(text);
    while pos < bytes.len() {
        let line_start = pos;
        let line_end = text[pos..].find('\n').map_or(bytes.len(), |rel| pos + rel);
        let raw_line = text[line_start..line_end].trim_end_matches('\r');
        let next_pos = if line_end < bytes.len() {
            line_end + 1
        } else {
            bytes.len()
        };
        pos = next_pos;

        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') && trimmed.len() > 2 {
            let sec = trimmed[1..trimmed.len() - 1].trim().to_owned();
            section_ends.entry(sec.clone()).or_insert(next_pos);
            current_section = Some(sec);
            continue;
        }
        let Some(eq_rel) = raw_line.find('=') else {
            continue;
        };
        let raw_key = raw_line[..eq_rel].trim();
        if raw_key.is_empty() {
            continue;
        }
        let full_key = match &current_section {
            Some(sec) => format!("{sec}.{raw_key}"),
            None => raw_key.to_owned(),
        };
        if let Some(sec) = &current_section {
            section_ends.insert(sec.clone(), next_pos);
        }

        let val_slice = &raw_line[eq_rel + 1..];
        let lead_ws = val_slice.len() - val_slice.trim_start().len();
        let trimmed_val = val_slice.trim();
        let val_abs_start = line_start + eq_rel + 1 + lead_ws;
        let (range, quoted, value) =
            if trimmed_val.len() >= 2 && trimmed_val.starts_with('"') && trimmed_val.ends_with('"')
            {
                let inner_start = val_abs_start + 1;
                let inner_end = val_abs_start + trimmed_val.len() - 1;
                let v = text[inner_start..inner_end].replace("\\\"", "\"");
                (inner_start..inner_end, true, v)
            } else {
                let end = val_abs_start + trimmed_val.len();
                (val_abs_start..end, false, trimmed_val.to_owned())
            };

        if seen.insert(full_key.clone()) {
            value_ranges.insert(full_key.clone(), (range, quoted));
            parsed.entries.push(Entry {
                key: full_key,
                value,
                line: line_of(text, line_start),
            });
        } else {
            parsed.duplicates.push(full_key);
        }
    }

    Ok(Doc {
        parsed,
        value_ranges,
        section_ends,
        file_end: text.len(),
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
    let mut inserts_by_sec: HashMap<Option<String>, Vec<(String, String)>> = HashMap::new();
    let mut updated = 0usize;
    let mut inserted = 0usize;

    for (k, v) in updates {
        let clean_v = v.replace('\r', "").replace('\n', "\\n");
        if let Some((range, quoted)) = doc.value_ranges.get(k) {
            if existing
                .get(k.as_str())
                .is_some_and(|old| *old == v.as_str())
            {
                continue;
            }
            let with = if *quoted {
                clean_v.replace('"', "\\\"")
            } else {
                clean_v
            };
            splices.push(Splice {
                range: range.clone(),
                with,
            });
            updated += 1;
        } else {
            let (sec, leaf) = match k.split_once('.') {
                Some((s, l)) if doc.section_ends.contains_key(s) => {
                    (Some(s.to_owned()), l.to_owned())
                }
                _ => (None, k.clone()),
            };
            inserts_by_sec.entry(sec).or_default().push((leaf, clean_v));
            inserted += 1;
        }
    }

    let nl = newline(text);
    for (sec, items) in inserts_by_sec {
        let mut block = String::new();
        let insert_at = match sec {
            Some(ref s) => doc.section_ends.get(s).copied().unwrap_or(doc.file_end),
            None => doc.file_end,
        };
        if insert_at > 0 && !text[..insert_at].ends_with('\n') {
            block.push_str(nl);
        }
        for (k, v) in items {
            block.push_str(&k);
            block.push('=');
            block.push_str(&v);
            block.push_str(nl);
        }
        splices.push(Splice {
            range: insert_at..insert_at,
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
    fn roundtrip_sections_and_comments() {
        let src =
            "; Global\ntitle = Main Menu\n\n[Items]\nsword = Iron Sword\nshield = \"Oak Shield\"\n";
        let p = parse(src).unwrap();
        assert_eq!(p.entries.len(), 3);
        assert_eq!(p.entries[0].key, "title");
        assert_eq!(p.entries[1].key, "Items.sword");
        assert_eq!(p.entries[2].value, "Oak Shield");

        let out = write(
            src,
            &[
                ("Items.sword".into(), "铁剑".into()),
                ("Items.shield".into(), "橡木盾".into()),
                ("Items.bow".into(), "长弓".into()),
            ],
        )
        .unwrap();
        assert_eq!(out.updated, 2);
        assert_eq!(out.inserted, 1);
        assert!(out.text.contains("; Global"));
        assert!(out.text.contains("sword = 铁剑"));
        assert!(out.text.contains("shield = \"橡木盾\""));
        assert!(out.text.contains("bow=长弓"));
    }
}
