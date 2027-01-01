//! 宽松比较：判断两条译文是否「只差标点或空白」。
//!
//! 全角标点换成半角，弯引号换成直引号，去掉所有空白，再逐字比较。
//! 用于「已修订」判断时忽略纯格式差异。

pub fn loose(s: &str) -> String {
    // 省略号/破折号展开成其 ASCII 多字拼写（… → ...、— → --），
    // 不能各压成单个 '.'/'-'：否则 … 与 ...、— 与 -- 反而不等价，
    // 且 … 会与句号 。 混同、— 会与 en dash – 混同，真实的语气
    // 修改被判 Same 掩盖。– 保持单 '-'，与连字符等价不变。
    let mut out = String::with_capacity(s.len());
    for c in s.chars().filter(|c| !c.is_whitespace() && *c != '\u{3000}') {
        match c {
            '\u{FF01}'..='\u{FF5E}' => out.push(char::from_u32(c as u32 - 0xFEE0).unwrap_or(c)),
            '。' => out.push('.'),
            '、' => out.push(','),
            '“' | '”' | '「' | '」' => out.push('"'),
            '‘' | '’' | '『' | '』' => out.push('\''),
            '…' => out.push_str("..."),
            '—' => out.push_str("--"),
            '–' => out.push('-'),
            other => out.push(other),
        }
    }
    out
}

pub fn loose_eq(a: &str, b: &str) -> bool {
    a == b || loose(a) == loose(b)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn punctuation_and_spaces_ignored() {
        assert!(loose_eq("耐压 6200，适合深海。", "耐压6200,适合深海."));
        assert!(loose_eq("“好”  的", "\"好\"的"));
        assert!(!loose_eq("耐压 6200", "耐压 5750"));
        // 省略号/破折号与其 ASCII 多字拼写等价（…… → ......、
        // —— → ---- 同理）；健康对照：省略号与句号、破折号与
        // en dash 是不同标点，不能混同，标点有无仍判异。
        assert!(loose_eq("等等…", "等等..."));
        assert!(loose_eq("等等……", "等等......"));
        assert!(loose_eq("a—b", "a--b"));
        assert!(loose_eq("a——b", "a----b"));
        assert!(!loose_eq("好…", "好。"));
        assert!(!loose_eq("a—b", "a–b"));
        assert!(!loose_eq("好。", "好"));
    }
}
