//! Valve KeyValues（`.vdf` / `.acf`）文本格式解析。
//!
//! 只读：`libraryfolders.vdf`、`appmanifest_*.acf`、`appworkshop_*.acf` 都是这种格式。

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
                    b' ' | b'\t' | b'\r' | b'\n' | b'{' | b'}' | b'"'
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

    fn map(&mut self, top: bool) -> Result<Value, VdfError> {
        let mut out = Vec::new();
        loop {
            self.ws();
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
            self.ws();
            let val = match self.s.get(self.i) {
                Some(b'{') => {
                    self.i += 1;
                    self.map(false)?
                }
                Some(_) => Value::Str(self.token()?),
                None => return self.err("key 后面缺少值"),
            };
            out.push((key, val));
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
    fn reports_line_of_error() {
        let e = parse("\"a\"\n{\n\"b\" \"c\"\n").unwrap_err();
        assert_eq!(e.msg, "缺少 `}`");
    }
}
