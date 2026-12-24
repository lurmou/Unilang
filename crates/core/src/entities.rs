//! HTML 实体反转义：单遍扫描，只解一层。
//!
//! 机翻引擎的 HTML 模式与 Steam 商店简介都会把 `&`/`<`/`>`/引号写成
//! `&amp;`/`&lt;`/`&quot;`/`&#39;` 等字符引用。解码必须单遍：
//! `&amp;lt;` 是作者字面写下的 `&lt;`，只能解成 `&lt;`，不能再解成 `<`；
//! 顺序 `replace` 链（尤其 `&amp;` 在前）会把已解出的 `&` 喂回后续替换，
//! 造成双重解码。未知实体与裸 `&` 原样保留。

/// 反转义常见 HTML 实体（命名实体只认 amp/lt/gt/quot/apos/nbsp，
/// 另支持十进制与十六进制数字引用）。
pub fn html_unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        let Some(end) = tail.find(';').filter(|&e| e <= 10) else {
            out.push('&');
            rest = &tail[1..];
            continue;
        };
        let ent = &tail[1..end];
        let ch = match ent {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some('\u{a0}'),
            _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                u32::from_str_radix(&ent[2..], 16)
                    .ok()
                    .and_then(char::from_u32)
            }
            _ if ent.starts_with('#') => ent[1..].parse().ok().and_then(char::from_u32),
            _ => None,
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &tail[end + 1..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_named_and_numeric_references() {
        assert_eq!(
            html_unescape("Tom &amp; Jerry &lt;b&gt; &quot;q&quot; &apos;a&apos;"),
            "Tom & Jerry <b> \"q\" 'a'"
        );
        assert_eq!(html_unescape("It&#39;s &#x27;ok&#X27;"), "It's 'ok'");
        assert_eq!(html_unescape("a&nbsp;b"), "a\u{a0}b");
    }

    #[test]
    fn decodes_only_one_layer() {
        // 双重转义的字面量只解一层：&amp;lt; 是作者写下的 &lt;，不是 <。
        assert_eq!(html_unescape("&amp;lt;b&amp;gt;"), "&lt;b&gt;");
        assert_eq!(html_unescape("&amp;quot;hi&amp;quot;"), "&quot;hi&quot;");
        assert_eq!(html_unescape("&amp;amp;"), "&amp;");
        assert_eq!(html_unescape("&amp;#39;"), "&#39;");
    }

    #[test]
    fn keeps_unknown_and_bare_ampersand() {
        assert_eq!(
            html_unescape("a & b &foo; &#x4e2d;&#25991;"),
            "a & b &foo; 中文"
        );
        assert_eq!(html_unescape("R&D &amp"), "R&D &amp");
    }
}
