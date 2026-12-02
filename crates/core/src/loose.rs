//! 宽松比较：判断两条译文是否「只差标点或空白」。
//!
//! 全角标点换成半角，弯引号换成直引号，去掉所有空白，再逐字比较。
//! 用于「已修订」判断时忽略纯格式差异。

pub fn loose(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace() && *c != '\u{3000}')
        .map(|c| match c {
            '\u{FF01}'..='\u{FF5E}' => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
            '。' => '.',
            '、' => ',',
            '“' | '”' | '「' | '」' => '"',
            '‘' | '’' | '『' | '』' => '\'',
            '…' => '.',
            '—' | '–' => '-',
            other => other,
        })
        .collect()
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
    }
}
