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
    /// 第一个分节头的行首位置；全局键必须插在这里之前，
    /// 否则会被解析进最后一个分节。无分节时为 `None`。
    first_section_start: Option<usize>,
    file_end: usize,
}

/// 引号值后跟行内注释时，返回引号内部的结束位置（相对 `trimmed_val`）。
///
/// 只认无歧义形态：开头的双引号有配对的未转义闭引号，且闭引号之后
/// 只有空白或 `;`/`#` 注释。未引号值的行内注释不处理——`;`/`#` 可能
/// 是译文正文的一部分；闭引号后跟其他文本时也不处理，保持旧口径。
fn quoted_inner_end(trimmed_val: &str) -> Option<usize> {
    let bytes = trimmed_val.as_bytes();
    if bytes.first() != Some(&b'"') {
        return None;
    }
    let mut i = 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'"' => {
                let tail = trimmed_val[i + 1..].trim();
                return (tail.is_empty() || tail.starts_with(';') || tail.starts_with('#'))
                    .then_some(i);
            }
            _ => i += 1,
        }
    }
    None
}

fn parse_doc(text: &str) -> Result<Doc, FormatError> {
    let mut parsed = Parsed::default();
    let mut value_ranges: HashMap<String, (Range<usize>, bool)> = HashMap::new();
    let mut section_ends: HashMap<String, usize> = HashMap::new();
    let mut first_section_start: Option<usize> = None;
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
        // 分节头：`[Name]` 后只能跟空白或 `;`/`#` 注释，节名不能为空。
        // 只看首尾字符会把 `[Items] ; 注释` 漏认（后续键归错节）、
        // 把 `[foo]=[bar]` 这样的键值行误认成分节、把 `[ ]` 认成空名节（键变 `.x`）。
        let section = trimmed.strip_prefix('[').and_then(|rest| {
            let (name, tail) = rest.split_once(']')?;
            let name = name.trim();
            let tail = tail.trim();
            (!name.is_empty()
                && (tail.is_empty() || tail.starts_with(';') || tail.starts_with('#')))
            .then(|| name.to_owned())
        });
        if let Some(sec) = section {
            if first_section_start.is_none() {
                first_section_start = Some(line_start);
            }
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
        let (range, quoted, value) = if let Some(inner_end_rel) = quoted_inner_end(trimmed_val) {
            let inner_start = val_abs_start + 1;
            let inner_end = val_abs_start + inner_end_rel;
            let v = text[inner_start..inner_end].replace("\\\"", "\"");
            (inner_start..inner_end, true, v)
        } else if trimmed_val.len() >= 2
            && trimmed_val.starts_with('"')
            && trimmed_val.ends_with('"')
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
                is_override: false,
            });
        } else {
            parsed.duplicates.push(full_key);
        }
    }

    Ok(Doc {
        parsed,
        value_ranges,
        section_ends,
        first_section_start,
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
    // 已有分节内的新增键：分节名 → (叶键, 值)。
    let mut inserts_by_sec: HashMap<String, Vec<(String, String)>> = HashMap::new();
    // 文件里还没有的分节：按首次出现顺序分组，写回时在文件末尾新建分节头。
    // 若把 `Section.key` 原样追加到末尾，重解析会变成 `LastSection.Section.key`。
    let mut new_sections: Vec<(String, Vec<(String, String)>)> = Vec::new();
    // 全局键：必须插在第一个分节头之前，追加到末尾会被解析进最后一个分节。
    let mut global_inserts: Vec<(String, String)> = Vec::new();
    let mut updated = 0usize;
    let mut inserted = 0usize;

    let mut seen = HashSet::new();
    for (k, v) in updates {
        // 同一个 key 出现多次时只取第一次（与 json/xml 写回一致）：
        // 重复已有 key 会生成同区间双 splice，第二次替换切进新值中间
        // 甚至吃掉后续内容；重复新 key 会插入两条同名条目。
        if !seen.insert(k.as_str()) {
            continue;
        }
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
                encode_value(&clean_v)
            };
            splices.push(Splice {
                range: range.clone(),
                with,
            });
            updated += 1;
        } else {
            // 优先匹配已有的最长分节名前缀（分节名本身可含 `.`，
            // 如 `[A.B]` 里的键编码为 `A.B.key`，叶键也可含 `.`）。
            let existing_sec = k
                .match_indices('.')
                .rev()
                .find(|(i, _)| {
                    *i > 0 && *i + 1 < k.len() && doc.section_ends.contains_key(&k[..*i])
                })
                .map(|(i, _)| (k[..i].to_owned(), k[i + 1..].to_owned()));
            match existing_sec {
                Some((sec, leaf)) => {
                    inserts_by_sec.entry(sec).or_default().push((leaf, clean_v));
                }
                None => match k.split_once('.') {
                    // 文件本身是分节结构时，点号键按 `Section.key` 编码理解：
                    // 分节不存在就新建。文件无任何分节时保持字面键名，
                    // 兼容 properties 风格的点号全局键（如 `gui.menu`）。
                    Some((sec, leaf))
                        if doc.first_section_start.is_some()
                            && !sec.is_empty()
                            && !leaf.is_empty() =>
                    {
                        match new_sections.iter_mut().find(|(s, _)| s.as_str() == sec) {
                            Some((_, items)) => items.push((leaf.to_owned(), clean_v)),
                            None => new_sections
                                .push((sec.to_owned(), vec![(leaf.to_owned(), clean_v)])),
                        }
                    }
                    _ => global_inserts.push((k.clone(), clean_v)),
                },
            }
            inserted += 1;
        }
    }

    let nl = newline(text);
    // 插入点之前需要补换行的情形：前文非空、不以换行结尾、且不只是 BOM。
    let needs_leading_nl = |insert_at: usize| {
        insert_at > 0
            && !text[..insert_at].ends_with('\n')
            && &text[..insert_at] != "\u{feff}"
    };
    let push_lines = |block: &mut String, items: &[(String, String)]| {
        for (k, v) in items {
            block.push_str(k);
            block.push('=');
            block.push_str(&encode_value(v));
            block.push_str(nl);
        }
    };

    // 新分节的 splice 先入队：它与「最后一个已有分节末尾」的插入点同为文件末尾时，
    // apply_splices 的稳定排序保证先应用新分节块、再应用已有分节的键，
    // 最终顺序为已有分节的键在前、新分节头在后。
    if !new_sections.is_empty() {
        let mut block = String::new();
        if needs_leading_nl(doc.file_end) {
            block.push_str(nl);
        }
        for (idx, (sec, items)) in new_sections.iter().enumerate() {
            if idx > 0 || (!text.is_empty() && !block.ends_with(nl)) {
                block.push_str(nl);
            }
            block.push('[');
            block.push_str(sec);
            block.push(']');
            block.push_str(nl);
            push_lines(&mut block, items);
        }
        splices.push(Splice {
            range: doc.file_end..doc.file_end,
            with: block,
        });
    }
    for (sec, items) in &inserts_by_sec {
        let insert_at = doc.section_ends.get(sec).copied().unwrap_or(doc.file_end);
        let mut block = String::new();
        if needs_leading_nl(insert_at) {
            block.push_str(nl);
        }
        push_lines(&mut block, items);
        splices.push(Splice {
            range: insert_at..insert_at,
            with: block,
        });
    }
    if !global_inserts.is_empty() {
        let insert_at = doc.first_section_start.unwrap_or(doc.file_end);
        let mut block = String::new();
        if needs_leading_nl(insert_at) {
            block.push_str(nl);
        }
        push_lines(&mut block, &global_inserts);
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

/// 写回时编码一个值：解析端会 trim 未引号值的首尾空白、并把首尾双引号
/// 当作引号层剥掉，所以带首尾空白或长得像引号层的值必须加引号写回，
/// 否则重解析时空白/引号被静默吃掉，且每次写回都重复报 updated。
fn encode_value(v: &str) -> String {
    let looks_quoted = v.len() >= 2 && v.starts_with('"') && v.ends_with('"');
    if looks_quoted || v.trim() != v {
        format!("\"{}\"", v.replace('"', "\\\""))
    } else {
        v.to_owned()
    }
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

    fn reparsed_keys(text: &str) -> Vec<String> {
        parse(text)
            .unwrap()
            .entries
            .into_iter()
            .map(|e| e.key)
            .collect()
    }

    #[test]
    fn insert_into_missing_section_creates_section_header() {
        // 修复前：`Quests.intro=…` 被追加到文件末尾，重解析变成 `Items.Quests.intro`。
        let src = "[Items]\nsword=Iron Sword\n";
        let out = write(
            src,
            &[
                ("Quests.intro".into(), "序章".into()),
                ("NPC.greet".into(), "你好".into()),
                ("Quests.outro".into(), "终章".into()),
            ],
        )
        .unwrap();
        assert_eq!(out.inserted, 3);
        assert_eq!(
            reparsed_keys(&out.text),
            ["Items.sword", "Quests.intro", "Quests.outro", "NPC.greet"]
        );
        // 同一新分节只建一个分节头，且按首次出现顺序分组。
        assert_eq!(out.text.matches("[Quests]").count(), 1);
        assert!(out.text.find("[Quests]") < out.text.find("[NPC]"));
    }

    #[test]
    fn insert_global_key_before_first_section() {
        // 修复前：全局键追加到末尾，重解析变成 `Items.title`。
        let src = "; comment\n[Items]\nsword=Iron Sword\n";
        let out = write(src, &[("title".into(), "标题".into())]).unwrap();
        assert_eq!(reparsed_keys(&out.text), ["title", "Items.sword"]);
        assert!(out.text.find("title=标题") < out.text.find("[Items]"));
    }

    #[test]
    fn insert_global_key_with_bom_and_crlf() {
        let src = "\u{feff}[Items]\r\nsword=Iron Sword\r\n";
        let out = write(src, &[("title".into(), "标题".into())]).unwrap();
        assert_eq!(reparsed_keys(&out.text), ["title", "Items.sword"]);
        assert!(out.text.starts_with("\u{feff}title=标题\r\n[Items]"));
    }

    #[test]
    fn dotted_key_without_any_section_stays_literal() {
        // 无分节文件按 properties 风格理解，点号键保持字面，不擅自建分节。
        let src = "title=Main Menu\n";
        let out = write(src, &[("gui.menu".into(), "菜单".into())]).unwrap();
        assert_eq!(reparsed_keys(&out.text), ["title", "gui.menu"]);
        assert!(!out.text.contains("[gui]"));
    }

    #[test]
    fn insert_uses_longest_existing_section_prefix() {
        // 分节名本身含 `.` 时，`A.B.key` 应进 `[A.B]` 而不是 `[A]` 的 `B.key`。
        let src = "[A]\nx=1\n[A.B]\ny=2\n";
        let out = write(src, &[("A.B.key".into(), "值".into())]).unwrap();
        assert_eq!(reparsed_keys(&out.text), ["A.x", "A.B.y", "A.B.key"]);
        assert!(out.text.find("[A.B]") < out.text.find("key=值"));
    }

    #[test]
    fn insert_into_last_section_and_new_section_together() {
        // 两个插入点同为文件末尾：已有分节的键必须排在新分节头之前。
        let src = "[Items]\nsword=Iron Sword\n";
        let out = write(
            src,
            &[
                ("Quests.intro".into(), "序章".into()),
                ("Items.bow".into(), "长弓".into()),
                ("title".into(), "标题".into()),
            ],
        )
        .unwrap();
        assert_eq!(
            reparsed_keys(&out.text),
            ["title", "Items.sword", "Items.bow", "Quests.intro"]
        );
    }

    #[test]
    fn section_header_allows_trailing_comment() {
        // 修复前：`[Items] ; 注释` 不被认成分节头，sword 变全局键；
        // 前面已有分节时更糟，后续键会归进上一个分节。
        for src in [
            "[Items] ; weapons\nsword=Iron Sword\n",
            "[Items] # weapons\nsword=Iron Sword\n",
            "[Items] \t ; weapons\nsword=Iron Sword\n",
        ] {
            assert_eq!(reparsed_keys(src), ["Items.sword"], "{src:?}");
        }
        let src = "[A]\nx=1\n[B] ; c\ny=2\n";
        assert_eq!(reparsed_keys(src), ["A.x", "B.y"]);
        // 写回新增键应落进带注释的分节，而不是新建一个 [Items]。
        let out = write(
            "[Items] ; weapons\nsword=Iron Sword\n",
            &[("Items.bow".into(), "长弓".into())],
        )
        .unwrap();
        assert_eq!(reparsed_keys(&out.text), ["Items.sword", "Items.bow"]);
        assert_eq!(out.text.matches("[Items]").count(), 1);
    }

    #[test]
    fn bracket_key_value_and_empty_section_are_not_sections() {
        // 修复前：`[foo]=[bar]` 首尾是 [] 被误认成分节、整行被吞；
        // `[ ]` 被认成空名节，后续键编码成 `.x`。
        let p = parse("[foo]=[bar]\n").unwrap();
        assert_eq!(p.entries.len(), 1);
        assert_eq!(p.entries[0].key, "[foo]");
        assert_eq!(p.entries[0].value, "[bar]");
        assert_eq!(reparsed_keys("[ ]\nx=1\n"), ["x"]);
        assert_eq!(reparsed_keys("[]\nx=1\n"), ["x"]);
        // 健康形态不变：点号节名、节名内空白照常。
        assert_eq!(reparsed_keys("[A.B]\ny=2\n"), ["A.B.y"]);
        assert_eq!(reparsed_keys("[ My Section ]\ny=2\n"), ["My Section.y"]);
    }

    #[test]
    fn insert_into_missing_section_without_trailing_newline() {
        let src = "[Items]\nsword=Iron Sword";
        let out = write(src, &[("Quests.intro".into(), "序章".into())]).unwrap();
        assert_eq!(
            reparsed_keys(&out.text),
            ["Items.sword", "Quests.intro"]
        );
    }

    #[test]
    fn write_duplicate_update_keys_first_wins() {
        // 重复已有 key：只取第一次，后续行不被第二次 splice 吃掉。
        let src = "[Items]\nsword=Iron\nshield=Oak\n";
        let out = write(
            src,
            &[
                ("Items.sword".into(), "x".into()),
                ("Items.sword".into(), "yy".into()),
            ],
        )
        .unwrap();
        assert_eq!(out.updated, 1);
        let reparsed = parse(&out.text).unwrap();
        assert_eq!(reparsed.entries[0].value, "x");
        assert_eq!(reparsed.entries[1].value, "Oak");

        // 重复新 key：只插入一条。
        let out = write(
            src,
            &[
                ("Items.bow".into(), "甲".into()),
                ("Items.bow".into(), "乙".into()),
            ],
        )
        .unwrap();
        assert_eq!(out.inserted, 1);
        let reparsed = parse(&out.text).unwrap();
        assert_eq!(reparsed.entries.len(), 3);
        assert!(reparsed.duplicates.is_empty());
        assert_eq!(reparsed.entries[2].value, "甲");

        // 健康形态：唯一 key 的更新与新增原样保留。
        let out = write(
            src,
            &[
                ("Items.sword".into(), "钢剑".into()),
                ("Items.bow".into(), "长弓".into()),
            ],
        )
        .unwrap();
        assert_eq!((out.updated, out.inserted), (1, 1));
        let reparsed = parse(&out.text).unwrap();
        assert_eq!(reparsed.entries[0].value, "钢剑");
        assert_eq!(reparsed.entries[2].value, "长弓");
    }

    #[test]
    fn unquoted_write_quotes_values_that_would_not_roundtrip() {
        // 修复前：未引号条目写入带首尾空白或首尾双引号的值，重解析时
        // 空白被 trim、引号被当引号层剥掉，且每次写回都重复 updated。
        fn write_one(src: &str, key: &str, v: &str) -> WriteOutcome {
            write(src, &[(key.to_owned(), v.to_owned())]).unwrap()
        }
        fn value_at(text: &str, idx: usize) -> String {
            parse(text).unwrap().entries[idx].value.clone()
        }
        let src = "[Items]\nsword=Iron Sword\n";
        for v in ["\"你好\"", "\"\"", " 你好", "你好 ", "\t你好", "   ", "\" x \""] {
            let out = write_one(src, "Items.sword", v);
            assert_eq!(out.updated, 1, "{v:?}");
            assert_eq!(value_at(&out.text, 0), v, "{v:?} via {:?}", out.text);
            // 幂等：同一值再写一次应是 no-op。
            let again = write_one(&out.text, "Items.sword", v);
            assert_eq!((again.updated, &again.text), (0, &out.text), "{v:?}");
        }
        // 新增键同口径。
        let out = write_one(src, "Items.bow", " 长弓");
        assert_eq!(value_at(&out.text, 1), " 长弓");
        // 健康形态不变：普通值不加引号、单侧引号原样、已引号条目保持引号层。
        for v in ["钢剑", "\"你好", "你好\"", "\""] {
            let out = write_one(src, "Items.sword", v);
            assert!(out.text.contains(&format!("sword={v}\n")), "{v:?} via {:?}", out.text);
            assert_eq!(value_at(&out.text, 0), v, "{v:?}");
        }
        let out = write_one("[Items]\nshield=\"Oak Shield\"\n", "Items.shield", " 橡木盾");
        assert!(out.text.contains("shield=\" 橡木盾\""));
        assert_eq!(value_at(&out.text, 0), " 橡木盾");
    }

    #[test]
    fn quoted_value_with_trailing_comment() {
        // 修复前：`"Iron Sword" ; 注释` 整段被当未引号值，译文被污染，
        // 写回时值区间覆盖整段、行内注释被删掉。
        for (src, want) in [
            ("sword=\"Iron Sword\" ; starter\n", "Iron Sword"),
            ("sword=\"Iron Sword\" # starter\n", "Iron Sword"),
            ("sword=\"Iron Sword\";starter\n", "Iron Sword"),
            ("sword=\"Iron Sword\"\t# starter\n", "Iron Sword"),
            ("sword=\"\" ; empty\n", ""),
            ("sword=\"a \\\"b\\\" c\" ; note\n", "a \"b\" c"),
            ("sword=\"a ; b\" ; note\n", "a ; b"),
            ("sword=\"a # b\" # note\n", "a # b"),
            ("sword=\" v \" ; note\n", " v "),
            ("sword=\"Iron Sword\" ; say \"hi\"\n", "Iron Sword"),
        ] {
            let p = parse(src).unwrap();
            assert_eq!(p.entries[0].value, want, "{src:?}");
        }
        // 写回只换引号内部，注释原样保留；新值含引号仍转义。
        let out = write(
            "[Items]\nsword=\"Iron Sword\" ; starter\n",
            &[("Items.sword".into(), "铁\"剑".into())],
        )
        .unwrap();
        assert_eq!(out.updated, 1);
        assert_eq!(out.text, "[Items]\nsword=\"铁\\\"剑\" ; starter\n");
        assert_eq!(parse(&out.text).unwrap().entries[0].value, "铁\"剑");
        // 健康形态不变：无注释引号值、未引号值里的 ;/# 是正文、
        // 闭引号后跟非注释文本与未闭合引号保持旧口径整段作值。
        for (src, want) in [
            ("sword=\"Iron Sword\"\n", "Iron Sword"),
            ("sword=Iron Sword ; starter\n", "Iron Sword ; starter"),
            ("sword=\"Iron Sword\" junk\n", "\"Iron Sword\" junk"),
            ("sword=\"Iron Sword\"x ; note\n", "\"Iron Sword\"x ; note"),
            ("sword=\"Iron Sword ; note\n", "\"Iron Sword ; note"),
            ("sword=\"a\" \"b\"\n", "a\" \"b"),
        ] {
            let p = parse(src).unwrap();
            assert_eq!(p.entries[0].value, want, "{src:?}");
        }
    }
}
