//! 无损 JSON / JSONC 解析器：记录字符串叶子与对象节点的字节区间。
//! 支持 `//`、`/* */` 注释与尾逗号（Minecraft 旧版 lang 与部分应用语言文件会用到）。

use std::collections::{HashMap, HashSet};
use std::ops::Range;

use crate::text::{bom_len, indent_before, line_of, line_start, newline};
use crate::{Entry, FormatError, Parsed, Splice, WriteOutcome, apply_splices};

pub(crate) struct JsonDoc {
    pub parsed: Parsed,
    /// 与 `parsed.entries` 一一对应：字符串字面量（含引号）的区间。
    spans: Vec<Range<usize>>,
    objects: Vec<JObj>,
    /// 每个值节点的路径与种类（含数字/布尔/null/数组等非条目节点），
    /// 插入新 key 前据此判断目标路径是否已被占用，避免生成重复 key。
    nodes: Vec<(Vec<String>, NodeKind)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum NodeKind {
    Object,
    Array,
    /// 字符串、数字、布尔、null：不能在其下插入成员。
    Leaf,
}

struct JObj {
    path: Vec<String>,
    open: usize,
    close: usize,
    /// 最后一个成员值结束的位置。
    last_member_end: Option<usize>,
    /// 最后一个成员 key 所在行的缩进（成员独占一行时才有）。
    member_indent: Option<String>,
}

/// 路径 → 显示 key：各段做 JSON Pointer 转义（`~`→`~0`，`/`→`~1`）后用 `/` 连接。
pub(crate) fn join_key(path: &[String]) -> String {
    path.iter()
        .map(|s| s.replace('~', "~0").replace('/', "~1"))
        .collect::<Vec<_>>()
        .join("/")
}

pub(crate) fn split_key(key: &str) -> Vec<String> {
    key.split('/')
        .map(|s| s.replace("~1", "/").replace("~0", "~"))
        .collect()
}

/// 容器嵌套上限，与 serde_json 的递归上限一致：语言文件来自 mod 目录，
/// 深嵌套输入必须报语法错误，不能靠调用栈深度硬扛到进程 abort。
const MAX_DEPTH: usize = 128;

struct P<'a> {
    src: &'a str,
    b: &'a [u8],
    i: usize,
    parsed: Parsed,
    spans: Vec<Range<usize>>,
    objects: Vec<JObj>,
    nodes: Vec<(Vec<String>, NodeKind)>,
    seen: HashSet<String>,
    depth: usize,
}

impl<'a> P<'a> {
    fn err(&self, msg: impl Into<String>) -> FormatError {
        FormatError::Syntax {
            line: line_of(self.src, self.i),
            msg: msg.into(),
        }
    }

    fn peek(&self) -> Option<u8> {
        self.b.get(self.i).copied()
    }

    fn ws(&mut self) -> Result<(), FormatError> {
        loop {
            match self.peek() {
                Some(b' ' | b'\t' | b'\r' | b'\n') => self.i += 1,
                Some(b'/') if self.b.get(self.i + 1) == Some(&b'/') => {
                    while !matches!(self.peek(), None | Some(b'\n')) {
                        self.i += 1;
                    }
                }
                Some(b'/') if self.b.get(self.i + 1) == Some(&b'*') => {
                    let rest = &self.src[self.i + 2..];
                    let end = rest.find("*/").ok_or_else(|| self.err("块注释未闭合"))?;
                    self.i += 2 + end + 2;
                }
                _ => return Ok(()),
            }
        }
    }

    fn expect(&mut self, c: u8) -> Result<(), FormatError> {
        if self.peek() == Some(c) {
            self.i += 1;
            Ok(())
        } else {
            Err(self.err(format!("这里应为 `{}`", c as char)))
        }
    }

    /// 读一个字符串字面量，返回（含引号的区间，解码值）。
    fn string(&mut self) -> Result<(Range<usize>, String), FormatError> {
        let start = self.i;
        self.expect(b'"')?;
        loop {
            match self.peek() {
                None => return Err(self.err("字符串未闭合")),
                Some(b'\\') => self.i += 2,
                Some(b'"') => {
                    self.i += 1;
                    break;
                }
                Some(_) => self.i += 1,
            }
        }
        let range = start..self.i;
        let value: String = serde_json::from_str(&self.src[range.clone()])
            .map_err(|e| self.err(format!("字符串无效：{e}")))?;
        Ok((range, value))
    }

    fn value(&mut self, path: &mut Vec<String>) -> Result<(), FormatError> {
        let kind = match self.peek() {
            Some(b'{') => NodeKind::Object,
            Some(b'[') => NodeKind::Array,
            _ => NodeKind::Leaf,
        };
        self.nodes.push((path.clone(), kind));
        if kind != NodeKind::Leaf {
            if self.depth >= MAX_DEPTH {
                return Err(self.err(format!("嵌套超过 {MAX_DEPTH} 层")));
            }
            self.depth += 1;
            let r = match self.peek() {
                Some(b'{') => self.object(path),
                _ => self.array(path),
            };
            self.depth -= 1;
            return r;
        }
        match self.peek() {
            Some(b'"') => {
                let line = line_of(self.src, self.i);
                let (range, value) = self.string()?;
                let key = join_key(path);
                if !self.seen.insert(key.clone()) {
                    self.parsed.duplicates.push(key.clone());
                }
                self.parsed.entries.push(Entry {
                    key,
                    value,
                    line,
                    is_override: false,
                });
                self.spans.push(range);
                Ok(())
            }
            Some(_) => {
                let start = self.i;
                while let Some(c) = self.peek() {
                    if matches!(c, b',' | b'}' | b']' | b' ' | b'\t' | b'\r' | b'\n' | b'/') {
                        break;
                    }
                    self.i += 1;
                }
                if self.i == start {
                    return Err(self.err("这里应为一个值"));
                }
                Ok(())
            }
            None => Err(self.err("文件意外结束")),
        }
    }

    fn object(&mut self, path: &mut Vec<String>) -> Result<(), FormatError> {
        let open = self.i;
        self.expect(b'{')?;
        let slot = self.objects.len();
        self.objects.push(JObj {
            path: path.clone(),
            open,
            close: 0,
            last_member_end: None,
            member_indent: None,
        });
        loop {
            self.ws()?;
            if self.peek() == Some(b'}') {
                break;
            }
            let key_start = self.i;
            let (_, key) = self.string()?;
            self.ws()?;
            self.expect(b':')?;
            self.ws()?;
            path.push(key);
            self.value(path)?;
            path.pop();
            let end = self.i;
            let indent = indent_before(self.src, key_start).map(str::to_owned);
            let obj = &mut self.objects[slot];
            obj.last_member_end = Some(end);
            obj.member_indent = indent;
            self.ws()?;
            match self.peek() {
                Some(b',') => self.i += 1,
                Some(b'}') => break,
                _ => return Err(self.err("这里应为 `,` 或 `}`")),
            }
        }
        self.objects[slot].close = self.i;
        self.i += 1;
        Ok(())
    }

    fn array(&mut self, path: &mut Vec<String>) -> Result<(), FormatError> {
        self.expect(b'[')?;
        let mut idx = 0usize;
        loop {
            self.ws()?;
            if self.peek() == Some(b']') {
                break;
            }
            path.push(idx.to_string());
            self.value(path)?;
            path.pop();
            idx += 1;
            self.ws()?;
            match self.peek() {
                Some(b',') => self.i += 1,
                Some(b']') => break,
                _ => return Err(self.err("这里应为 `,` 或 `]`")),
            }
        }
        self.i += 1;
        Ok(())
    }
}

pub(crate) fn parse(text: &str) -> Result<JsonDoc, FormatError> {
    let mut p = P {
        src: text,
        b: text.as_bytes(),
        i: bom_len(text),
        parsed: Parsed::default(),
        spans: Vec::new(),
        objects: Vec::new(),
        nodes: Vec::new(),
        seen: HashSet::new(),
        depth: 0,
    };
    p.ws()?;
    let mut path = Vec::new();
    p.value(&mut path)?;
    p.ws()?;
    if p.i != p.b.len() {
        return Err(p.err("根值之后还有多余内容"));
    }
    Ok(JsonDoc {
        parsed: p.parsed,
        spans: p.spans,
        objects: p.objects,
        nodes: p.nodes,
    })
}

fn quote(s: &str) -> String {
    serde_json::to_string(s).expect("字符串序列化不会失败")
}

/// 推断一级缩进：取第一个「成员独占一行」的对象，成员缩进减去对象所在行缩进。
fn indent_step(text: &str, doc: &JsonDoc) -> String {
    for o in &doc.objects {
        if let Some(mi) = &o.member_indent {
            let parent = &text[line_start(text, o.open)..o.open];
            let parent_ws: String = parent.chars().take_while(|c| c.is_whitespace()).collect();
            if let Some(step) = mi.strip_prefix(parent_ws.as_str())
                && !step.is_empty()
            {
                return step.to_owned();
            }
        }
    }
    "  ".to_owned()
}

fn line_indent(text: &str, pos: usize) -> String {
    text[line_start(text, pos)..pos]
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .collect()
}

/// 把 `rest` 段路径渲染成成员文本：`"a": {"b": "v"}`，多层时换行缩进。
fn render_member(rest: &[String], value: &str, indent: &str, step: &str, nl: &str) -> String {
    if rest.len() == 1 {
        return format!("{}: {}", quote(&rest[0]), quote(value));
    }
    let inner_indent = format!("{indent}{step}");
    let inner = render_member(&rest[1..], value, &inner_indent, step, nl);
    format!(
        "{}: {{{nl}{inner_indent}{inner}{nl}{indent}}}",
        quote(&rest[0])
    )
}

fn insert_one(text: &str, path: &[String], value: &str) -> Result<String, FormatError> {
    let doc = parse(text)?;
    let key = join_key(path);
    // 同一路径出现多次时以最后一次为准（主流 JSON 解析器的重复 key 语义）。
    let kind_at = |p: &[String]| {
        doc.nodes
            .iter()
            .rev()
            .find(|(np, _)| np.as_slice() == p)
            .map(|(_, k)| *k)
    };
    let conflict = |msg: String| FormatError::PathConflict {
        key: key.clone(),
        msg,
    };
    // 插入路径本身决定新文件深度：超过解析上限会生成自己读不回的文件，
    // render_member 的递归也须有界。
    if path.len() > MAX_DEPTH {
        return Err(conflict(format!("路径嵌套超过 {MAX_DEPTH} 层")));
    }
    // 目标路径已被任意节点占用（对象/数组/数字/布尔/null/字符串）：
    // 再插入会生成重复 key，解析结果不可预测（RFC 8259 §4），必须拒绝。
    // 字符串叶子本应走更新路径，走到这里同样是冲突。
    if kind_at(path).is_some() {
        return Err(conflict(format!("`{key}` 已存在且不是可更新的字符串")));
    }
    // 中间段：叶子下不能建成员；数组下只能穿过已存在的下标元素，
    // 不能凭空新增下标或命名字段（那会退化成在父对象里重复 key）。
    for i in 1..path.len() {
        match kind_at(&path[..i]) {
            Some(NodeKind::Leaf) => {
                return Err(conflict(format!(
                    "`{}` 已经是叶子值",
                    join_key(&path[..i])
                )));
            }
            Some(NodeKind::Array) if kind_at(&path[..=i]).is_none() => {
                return Err(conflict(format!(
                    "`{}` 是数组，不能新增元素或字段",
                    join_key(&path[..i])
                )));
            }
            _ => {}
        }
    }
    let obj = doc
        .objects
        .iter()
        .filter(|o| path.starts_with(&o.path) && o.path.len() < path.len())
        .max_by_key(|o| o.path.len())
        .ok_or(FormatError::NoRoot)?;
    let rest = &path[obj.path.len()..];
    let nl = newline(text);
    let step = indent_step(text, &doc);
    let parent = line_indent(text, obj.open);
    let indent = obj
        .member_indent
        .clone()
        .unwrap_or_else(|| format!("{parent}{step}"));
    let member = render_member(rest, value, &indent, &step, nl);

    let splice = match obj.last_member_end {
        Some(end) => {
            let after = &text[end..obj.close];
            let trimmed = after.trim_start();
            if trimmed.starts_with(',') {
                let comma = end + (after.len() - trimmed.len()) + 1;
                Splice {
                    range: comma..comma,
                    with: format!("{nl}{indent}{member},"),
                }
            } else {
                Splice {
                    range: end..end,
                    with: format!(",{nl}{indent}{member}"),
                }
            }
        }
        None => {
            let inside = &text[obj.open + 1..obj.close];
            let range = if inside.trim().is_empty() {
                obj.open + 1..obj.close
            } else {
                obj.open + 1..obj.open + 1
            };
            Splice {
                range,
                with: format!("{nl}{indent}{member}{nl}{parent}"),
            }
        }
    };
    Ok(apply_splices(text, vec![splice]))
}

pub(crate) fn write(text: &str, updates: &[(String, String)]) -> Result<WriteOutcome, FormatError> {
    let doc = parse(text)?;
    let mut index: HashMap<&str, usize> = HashMap::new();
    for (i, e) in doc.parsed.entries.iter().enumerate() {
        index.entry(e.key.as_str()).or_insert(i);
    }
    let mut splices = Vec::new();
    let mut inserts = Vec::new();
    let mut seen = HashSet::new();
    for (key, value) in updates {
        // 同一个 key 出现多次时只取第一次。
        if !seen.insert(key.as_str()) {
            continue;
        }
        match index.get(key.as_str()) {
            Some(&i) => {
                if doc.parsed.entries[i].value != *value {
                    splices.push(Splice {
                        range: doc.spans[i].clone(),
                        with: quote(value),
                    });
                }
            }
            None => inserts.push((key, value)),
        }
    }
    let updated = splices.len();
    let mut out = apply_splices(text, splices);
    for (key, value) in &inserts {
        out = insert_one(&out, &split_key(key), value)?;
    }
    Ok(WriteOutcome {
        text: out,
        updated,
        inserted: inserts.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const FLAT: &str = "{\r\n  \"setup.title\": \"BEEP\",\r\n  \"msg\": \"Open {error} \\\"x\\\" \\u00e9\",\r\n  \"n\": 3\r\n}\r\n";

    #[test]
    fn parses_flat_with_escapes() {
        let d = parse(FLAT).unwrap();
        let kv: Vec<_> = d
            .parsed
            .entries
            .iter()
            .map(|e| (e.key.as_str(), e.value.as_str()))
            .collect();
        assert_eq!(
            kv,
            vec![("setup.title", "BEEP"), ("msg", "Open {error} \"x\" é")]
        );
    }

    #[test]
    fn identity_write_is_byte_exact() {
        for src in [FLAT, NESTED] {
            let d = parse(src).unwrap();
            let ups: Vec<_> = d
                .parsed
                .entries
                .iter()
                .map(|e| (e.key.clone(), e.value.clone()))
                .collect();
            let out = write(src, &ups).unwrap();
            assert!(!out.changed());
            assert_eq!(out.text, src);
        }
    }

    #[test]
    fn update_and_insert_flat() {
        let out = write(
            FLAT,
            &[
                ("setup.title".into(), "哔".into()),
                ("new.key".into(), "新 \"引号\"".into()),
            ],
        )
        .unwrap();
        assert_eq!((out.updated, out.inserted), (1, 1));
        assert_eq!(
            out.text,
            "{\r\n  \"setup.title\": \"哔\",\r\n  \"msg\": \"Open {error} \\\"x\\\" \\u00e9\",\r\n  \"n\": 3,\r\n  \"new.key\": \"新 \\\"引号\\\"\"\r\n}\r\n"
        );
    }

    const NESTED: &str = "// comment\n{\n    \"a\": {\n        \"b\": \"x\", /* c */\n    },\n    \"arr\": [\"p\", \"q\"]\n}\n";

    #[test]
    fn nested_keys_comments_trailing_comma() {
        let d = parse(NESTED).unwrap();
        let keys: Vec<_> = d.parsed.entries.iter().map(|e| e.key.as_str()).collect();
        assert_eq!(keys, vec!["a/b", "arr/0", "arr/1"]);

        let out = write(
            NESTED,
            &[("a/c".into(), "y".into()), ("z/w".into(), "v".into())],
        )
        .unwrap();
        let re = parse(&out.text).unwrap();
        let kv: Vec<_> = re
            .parsed
            .entries
            .iter()
            .map(|e| (e.key.as_str(), e.value.as_str()))
            .collect();
        assert_eq!(
            kv,
            vec![
                ("a/b", "x"),
                ("a/c", "y"),
                ("arr/0", "p"),
                ("arr/1", "q"),
                ("z/w", "v")
            ]
        );
        assert!(
            out.text
                .contains("\"b\": \"x\",\n        \"c\": \"y\", /* c */"),
            "{}",
            out.text
        );
        assert!(
            out.text
                .contains("    \"z\": {\n        \"w\": \"v\"\n    }"),
            "{}",
            out.text
        );
    }

    #[test]
    fn insert_into_empty_object() {
        let out = write("{}", &[("k".into(), "v".into())]).unwrap();
        assert_eq!(out.text, "{\n  \"k\": \"v\"\n}");
    }

    #[test]
    fn conflict_with_string_leaf() {
        assert!(matches!(
            write("{\"a\": \"x\"}", &[("a/b".into(), "v".into())]),
            Err(FormatError::PathConflict { .. })
        ));
    }

    #[test]
    fn insert_conflicts_with_non_string_nodes() {
        // 目标或中间段已被非字符串节点占用时必须报冲突，
        // 不能在父对象里再插一个同名成员生成重复 key。
        let cases: &[(&str, &str)] = &[
            (r#"{"a": 3}"#, "a"),
            (r#"{"a": 3}"#, "a/b"),
            (r#"{"a": true}"#, "a/b"),
            (r#"{"a": null}"#, "a"),
            (r#"{"a": [1, 2]}"#, "a"),
            (r#"{"a": [1, 2]}"#, "a/b"),
            (r#"{"a": [1, 2]}"#, "a/2"),
            (r#"{"a": [1, 2]}"#, "a/0/b"),
            (r#"{"a": {"b": 3}}"#, "a"),
            (r#"{"a": {"b": 3}}"#, "a/b"),
            (r#"{"a": {"b": 3}}"#, "a/b/c"),
            (r#"{"a": {}}"#, "a"),
            (r#"{"a": {"b": {}}}"#, "a/b"),
            (r#"{"a": "x"}"#, "a/b"),
        ];
        for (src, key) in cases {
            assert!(
                matches!(
                    write(src, &[(key.to_string(), "v".into())]),
                    Err(FormatError::PathConflict { .. })
                ),
                "{src} insert {key} 应冲突"
            );
        }
    }

    #[test]
    fn insert_beside_non_string_nodes_still_works() {
        // 非字符串节点旁边的正常插入不受影响：同对象新成员、
        // 新建嵌套路径、数组元素对象内新成员。
        let out = write(
            r#"{"a": 3, "arr": [{"x": "p"}]}"#,
            &[
                ("b/c".into(), "v".into()),
                ("arr/0/y".into(), "w".into()),
            ],
        )
        .unwrap();
        let re = parse(&out.text).unwrap();
        let kv: Vec<_> = re
            .parsed
            .entries
            .iter()
            .map(|e| (e.key.as_str(), e.value.as_str()))
            .collect();
        assert_eq!(
            kv,
            vec![("arr/0/x", "p"), ("arr/0/y", "w"), ("b/c", "v")]
        );
    }

    #[test]
    fn pointer_escaping_roundtrip() {
        let p = vec!["a/b".to_owned(), "c~d".to_owned()];
        assert_eq!(join_key(&p), "a~1b/c~0d");
        assert_eq!(split_key(&join_key(&p)), p);
    }

    #[test]
    fn nesting_depth_is_bounded() {
        // 健康形态：上限内的数组/对象/混合嵌套照常解析。
        for n in [1usize, 2, MAX_DEPTH] {
            let arr = format!("{}1{}", "[".repeat(n), "]".repeat(n));
            assert!(parse(&arr).is_ok(), "array depth {n}");
            let obj = format!("{}\"x\"{}", "{\"a\":".repeat(n), "}".repeat(n));
            assert!(parse(&obj).is_ok(), "object depth {n}");
        }
        let mixed = format!("{}1{}", "[{\"a\":".repeat(64), "}]".repeat(64));
        assert!(parse(&mixed).is_ok());
        // 坏形态：超过上限报语法错误，而不是递归到栈溢出 abort。
        for src in [
            format!("{}1{}", "[".repeat(MAX_DEPTH + 1), "]".repeat(MAX_DEPTH + 1)),
            format!(
                "{}\"x\"{}",
                "{\"a\":".repeat(MAX_DEPTH + 1),
                "}".repeat(MAX_DEPTH + 1)
            ),
            format!("{}1{}", "[{\"a\":".repeat(65), "}]".repeat(65)),
            "[".repeat(100_000),
        ] {
            assert!(
                matches!(parse(&src), Err(FormatError::Syntax { .. })),
                "depth {} 应被拒绝",
                src.len()
            );
        }
        // 插入路径同样有界，且上限内的插入结果能被自己重解析。
        let ok_key = vec!["k"; MAX_DEPTH].join("/");
        let out = write("{}", &[(ok_key, "v".into())]).unwrap();
        assert!(parse(&out.text).is_ok());
        let deep_key = vec!["k"; MAX_DEPTH + 1].join("/");
        assert!(matches!(
            write("{}", &[(deep_key, "v".into())]),
            Err(FormatError::PathConflict { .. })
        ));
    }
}
