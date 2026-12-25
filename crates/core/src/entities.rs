//! HTML 实体反转义：单遍扫描，只解一层。
//!
//! 机翻引擎的 HTML 模式与 Steam 商店简介都会把 `&`/`<`/`>`/引号写成
//! `&amp;`/`&lt;`/`&quot;`/`&#39;` 等字符引用。解码必须单遍：
//! `&amp;lt;` 是作者字面写下的 `&lt;`，只能解成 `&lt;`，不能再解成 `<`；
//! 顺序 `replace` 链（尤其 `&amp;` 在前）会把已解出的 `&` 喂回后续替换，
//! 造成双重解码。未知实体与裸 `&` 原样保留。
//!
//! 数字引用的取值按 HTML 规范的数值字符引用规则：0、代理区
//! （U+D800–U+DFFF）与大于 U+10FFFF 的值解为 U+FFFD，而不是把
//! NUL 写进译文或把引用原文漏进文本；0x0D 解为 U+000A；
//! 0x80–0x9F 按规范的 Windows-1252 映射表解（如 `&#128;` 是 €、
//! `&#150;` 是 –），无映射的五个数值（0x81/0x8D/0x8F/0x90/0x9D）
//! 保留为控制字符。数字串按饱和方式累加，长前导零与超大数值
//! 都不会溢出或被窗口截断。

/// 0x80–0x9F 的 Windows-1252 映射（HTML 规范数值字符引用表）。
const C1_REMAP: [u32; 32] = [
    0x20AC, 0x0081, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, 0x02C6, 0x2030, 0x0160,
    0x2039, 0x0152, 0x008D, 0x017D, 0x008F, 0x0090, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022,
    0x2013, 0x2014, 0x02DC, 0x2122, 0x0161, 0x203A, 0x0153, 0x009D, 0x017E, 0x0178,
];

/// 数字引用数值 → 字符（HTML 规范口径，见模块说明）。
fn numeric_char(value: u32) -> char {
    let mapped = match value {
        0 => 0xFFFD,
        0x0D => 0x000A,
        0x80..=0x9F => C1_REMAP[(value - 0x80) as usize],
        0xD800..=0xDFFF => 0xFFFD,
        v if v > 0x10FFFF => 0xFFFD,
        v => v,
    };
    char::from_u32(mapped).unwrap_or('\u{FFFD}')
}

/// 解析 `&#...;` / `&#x...;` 形态：返回（字符， 消费字节数含 `&` 与 `;`）。
/// 数字串饱和累加到 0x110000 以上即封顶，避免溢出。
fn parse_numeric(tail: &str) -> Option<(char, usize)> {
    let bytes = tail.as_bytes();
    debug_assert_eq!(bytes.get(1), Some(&b'#'));
    let (radix, mut i) = match bytes.get(2) {
        Some(b'x' | b'X') => (16u32, 3usize),
        _ => (10u32, 2usize),
    };
    let start = i;
    let mut value: u32 = 0;
    while let Some(&b) = bytes.get(i) {
        let Some(digit) = (b as char).to_digit(radix) else {
            break;
        };
        value = value
            .saturating_mul(radix)
            .saturating_add(digit)
            .min(0x110000);
        i += 1;
    }
    if i == start || bytes.get(i) != Some(&b';') {
        return None;
    }
    Some((numeric_char(value), i + 1))
}

/// 反转义常见 HTML 实体（命名实体只认 amp/lt/gt/quot/apos/nbsp
/// 及 HTML 规范定义的大写 AMP/LT/GT/QUOT，
/// 另支持十进制与十六进制数字引用）。
pub fn html_unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let tail = &rest[i..];
        if tail.as_bytes().get(1) == Some(&b'#') {
            match parse_numeric(tail) {
                Some((c, consumed)) => {
                    out.push(c);
                    rest = &tail[consumed..];
                }
                None => {
                    out.push('&');
                    rest = &tail[1..];
                }
            }
            continue;
        }
        // 命名实体：& 后跟 ASCII 字母数字串并以 ; 结尾才算候选。
        let name_len = tail[1..]
            .bytes()
            .take_while(|b| b.is_ascii_alphanumeric())
            .count();
        let ch = if name_len > 0 && tail.as_bytes().get(1 + name_len) == Some(&b';') {
            match &tail[1..1 + name_len] {
                "amp" | "AMP" => Some('&'),
                "lt" | "LT" => Some('<'),
                "gt" | "GT" => Some('>'),
                "quot" | "QUOT" => Some('"'),
                "apos" => Some('\''),
                "nbsp" => Some('\u{a0}'),
                _ => None,
            }
        } else {
            None
        };
        match ch {
            Some(c) => {
                out.push(c);
                rest = &tail[name_len + 2..];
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
        // 规范未定义的大写命名实体不解：APOS/NBSP 只有小写形态。
        assert_eq!(html_unescape("&APOS; &NBSP;"), "&APOS; &NBSP;");
        // 无数字或无分号的数字引用原样保留。
        assert_eq!(html_unescape("&#; &#x; &#39 &#x27"), "&#; &#x; &#39 &#x27");
    }

    #[test]
    fn numeric_zero_surrogate_and_out_of_range_become_replacement() {
        // HTML 规范：0、代理区、大于 U+10FFFF 一律 U+FFFD，
        // 不能把 NUL 写进译文，也不能把引用原文漏进文本。
        assert_eq!(html_unescape("a&#0;b"), "a\u{FFFD}b");
        assert_eq!(html_unescape("&#x0;"), "\u{FFFD}");
        assert_eq!(html_unescape("&#xD800;&#xDFFF;&#55296;"), "\u{FFFD}\u{FFFD}\u{FFFD}");
        assert_eq!(html_unescape("&#x110000;&#1114112;"), "\u{FFFD}\u{FFFD}");
        assert_eq!(html_unescape("&#99999999999999999999;"), "\u{FFFD}");
        // 健康对照：合法上限与普通码点原样解出。
        assert_eq!(html_unescape("&#x10FFFF;&#65;"), "\u{10FFFF}A");
    }

    #[test]
    fn numeric_c1_and_cr_follow_html_remap() {
        // 0x80–0x9F 按 Windows-1252 映射表，0x0D 解为换行。
        assert_eq!(html_unescape("&#128;&#x80;"), "€€");
        assert_eq!(html_unescape("&#150;&#146;&#153;"), "–’™");
        // 无映射的五个数值保留为控制字符（规范口径）。
        assert_eq!(html_unescape("&#129;"), "\u{81}");
        assert_eq!(html_unescape("a&#13;b"), "a\nb");
        // 健康对照：C1 区间外不映射。
        assert_eq!(html_unescape("&#127;&#160;"), "\u{7f}\u{a0}");
    }

    #[test]
    fn numeric_leading_zeros_and_uppercase_named() {
        assert_eq!(html_unescape("&#00000000000000000039;"), "'");
        assert_eq!(html_unescape("&#x000000000000000027;"), "'");
        // HTML 规范定义的大写命名实体。
        assert_eq!(html_unescape("&AMP; &LT;b&GT; &QUOT;q&QUOT;"), "& <b> \"q\"");
    }
}
