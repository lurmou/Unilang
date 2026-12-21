//! Valve KeyValues（`.vdf` / `.acf`）文本格式解析。
//!
//! 只读：`libraryfolders.vdf`、`appmanifest_*.acf`、`appworkshop_*.acf` 都是这种格式。
//! 平台条件标签（`[$WIN32]` 等，可出现在键前、键值之间或值后）只跳过不求值，
//! 被守卫的条目一律保留——只读场景下宁可多读，不因条件语法整文件失败。

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Value {
    Str(String),
    Map(Vec<(String, Value)>),
}

impl Value {
    /// 按 key 取子节点（大小写不敏感，Valve 文件里大小写并不统一）。
    pub fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Map(m) => m
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case(key))
                .map(|(_, v)| v),
            Value::Str(_) => None,
        }
    }

    pub fn str(&self, key: &str) -> Option<&str> {
        match self.get(key)? {
            Value::Str(s) => Some(s),
            Value::Map(_) => None,
        }
    }

    pub fn entries(&self) -> &[(String, Value)] {
        match self {
            Value::Map(m) => m,
            Value::Str(_) => &[],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("VDF 第 {line} 行：{msg}")]
pub struct VdfError {
    pub line: usize,
    pub msg: String,
}

struct P<'a> {
    s: &'a [u8],
    i: usize,
    line: usize,
}

impl P<'_> {
    fn err<T>(&self, msg: &str) -> Result<T, VdfError> {
        Err(VdfError {
            line: self.line,
            msg: msg.into(),
        })
    }

    fn ws(&mut self) {
        while self.i < self.s.len() {
            match self.s[self.i] {
                b'\n' => {
                    self.line += 1;
                    self.i += 1;
                }
                b' ' | b'\t' | b'\r' => self.i += 1,
                b'/' if self.s.get(self.i + 1) == Some(&b'/') => {
                    while self.i < self.s.len() && self.s[self.i] != b'\n' {
                        self.i += 1;
                    }
                }
                _ => break,
            }
        }
    }

    fn token(&mut self) -> Result<String, VdfError> {
        if self.s.get(self.i) == Some(&b'"') {
            self.i += 1;
            let mut out = Vec::new();
            loop {
                match self.s.get(self.i) {
                    None => return self.err("字符串未闭合"),
                    Some(b'"') => {
                        self.i += 1;
                        break;
                    }
                    Some(b'\\') => {
                        let c = match self.s.get(self.i + 1) {
                            Some(b'n') => b'\n',
                            Some(b't') => b'\t',
                            Some(&c) => c,
                            None => return self.err("转义未结束"),
                        };
                        out.push(c);
                        self.i += 2;
                    }
                    Some(&c) => {
                        if c == b'\n' {
                            self.line += 1;
                        }
                        out.push(c);
                        self.i += 1;
                    }
                }
            }
            Ok(String::from_utf8_lossy(&out).into_owned())
        } else {
            let start = self.i;
            while self.i < self.s.len()
                && !matches!(
                    self.s[self.i],
                    b' ' | b'\t' | b'\r' | b'\n' | b'{' | b'}' | b'"' | b'='
                )
            {
                self.i += 1;
            }
            if self.i == start {
                return self.err("这里应为 key 或值");
            }
            Ok(String::from_utf8_lossy(&self.s[start..self.i]).into_owned())
        }
    }

    /// 跳过空白与条件标签 `[...]`（可连续多个，标签内可含空格）。
    fn skip_conditionals(&mut self) -> Result<(), VdfError> {
        loop {
            self.ws();
            if self.s.get(self.i) != Some(&b'[') {
                return Ok(());
            }
            self.i += 1;
            loop {
                match self.s.get(self.i) {
                    None => return self.err("条件标签未闭合"),
                    Some(b']') => {
                        self.i += 1;
                        break;
                    }
                    Some(b'\n') => {
                        self.line += 1;
                        self.i += 1;
                    }
                    Some(_) => self.i += 1,
                }
            }
        }
    }

    fn map(&mut self, top: bool) -> Result<Value, VdfError> {
        let mut out = Vec::new();
        loop {
            // 条件标签可出现在键前。
            self.skip_conditionals()?;
            match self.s.get(self.i) {
                None if top => return Ok(Value::Map(out)),
                None => return self.err("缺少 `}`"),
                Some(b'}') if !top => {
                    self.i += 1;
                    return Ok(Value::Map(out));
                }
                Some(b'}') => return self.err("多余的 `}`"),
                _ => {}
            }
            let key = self.token()?;
            // 条件标签也可出现在键与值之间；`=` 是可选的赋值分隔符。
            self.skip_conditionals()?;
            if self.s.get(self.i) == Some(&b'=') {
                self.i += 1;
                self.skip_conditionals()?;
            }
            let val = match self.s.get(self.i) {
                Some(b'{') => {
                    self.i += 1;
                    self.map(false)?
                }
                Some(_) => Value::Str(self.token()?),
                None => return self.err("key 后面缺少值"),
            };
            out.push((key, val));
            // 值（或块）之后的条件标签在下一轮键前处理时一并跳过。
        }
    }
}

pub fn parse(text: &str) -> Result<Value, VdfError> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    P {
        s: text.as_bytes(),
        i: 0,
        line: 1,
    }
    .map(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_nested_with_escapes_and_comments() {
        let v = parse(
            "// header\n\"libraryfolders\"\n{\n\t\"0\"\n\t{\n\t\t\"path\"\t\t\"D:\\\\Steam\"\n\t\t\"apps\" { \"92\" \"1\" }\n\t}\n}\n",
        )
        .unwrap();
        let lf = v.get("LibraryFolders").unwrap();
        assert_eq!(lf.get("0").unwrap().str("path"), Some("D:\\Steam"));
        assert_eq!(
            lf.get("0").unwrap().get("apps").unwrap().str("92"),
            Some("1")
        );
    }

    #[test]
    fn conditionals_and_assignment_do_not_corrupt_entries() {
        // 条件标签的全部位置：键前、键值之间、块前、值后、块后、文件尾；
        // 表达式内含空格/运算符；与相邻 token 无空格。条目一律保留、不求值。
        for src in [
            "\"root\" { \"a\" \"1\" [$WIN32] \"b\" \"2\" }",
            "\"root\" { \"a\" { \"x\" \"1\" } [$WIN32] \"b\" \"2\" }",
            "\"root\" { [$WIN32] \"a\" \"1\" \"b\" \"2\" }",
            "\"root\" { \"a\" [$WIN32] \"1\" \"b\" \"2\" }",
            "\"root\" { \"a\" \"1\" [ $WIN32 || $WIN64 ] \"b\" \"2\" }",
            "\"root\"{\"a\" \"1\"[$WIN32]\"b\" \"2\"}",
        ] {
            let v = parse(src).unwrap();
            let root = v.get("root").unwrap();
            assert!(root.get("a").is_some(), "{src}");
            assert_eq!(root.str("b"), Some("2"), "{src}");
        }
        let v = parse("\"root\" [$WIN32] { \"a\" \"1\" }").unwrap();
        assert_eq!(v.get("root").unwrap().str("a"), Some("1"));
        let v = parse("\"a\" \"1\" [$WIN32]").unwrap();
        assert_eq!(v.str("a"), Some("1"));
        assert!(parse("\"a\" \"1\" [$WIN32").is_err(), "未闭合条件标签应报错");

        // `=` 赋值分隔：字符串值、块、无引号、与键/值相邻。
        for src in [
            "\"root\" { \"a\" = \"1\" \"b\" \"2\" }",
            "\"root\" { a = 1 b 2 }",
            "\"root\" { a=1 b 2 }",
            "\"root\" { \"a\"=1 \"b\" \"2\" }",
        ] {
            let v = parse(src).unwrap();
            let root = v.get("root").unwrap();
            assert_eq!(root.str("a"), Some("1"), "{src}");
            assert_eq!(root.str("b"), Some("2"), "{src}");
        }
        let v = parse("\"root\" = { \"a\" \"1\" }").unwrap();
        assert_eq!(v.get("root").unwrap().str("a"), Some("1"));

        // 健康对照：引号内的括号与等号是字面量，不受影响。
        let v = parse("\"root\" { \"os [$WIN32]\" \"win\" \"k\" \"v=1\" }").unwrap();
        let root = v.get("root").unwrap();
        assert_eq!(root.str("os [$WIN32]"), Some("win"));
        assert_eq!(root.str("k"), Some("v=1"));
    }

    #[test]
    fn reports_line_of_error() {
        let e = parse("\"a\"\n{\n\"b\" \"c\"\n").unwrap_err();
        assert_eq!(e.msg, "缺少 `}`");
    }
}
