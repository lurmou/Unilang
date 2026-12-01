//! 文本工具：BOM、行号、换行风格、缩进推断。

pub(crate) const BOM: &str = "\u{feff}";

/// 返回 BOM 长度（字节）。
pub(crate) fn bom_len(text: &str) -> usize {
    if text.starts_with(BOM) { BOM.len() } else { 0 }
}

pub(crate) fn line_of(text: &str, pos: usize) -> usize {
    text.as_bytes()[..pos.min(text.len())]
        .iter()
        .filter(|&&b| b == b'\n')
        .count()
        + 1
}

pub(crate) fn newline(text: &str) -> &'static str {
    if text.contains("\r\n") { "\r\n" } else { "\n" }
}

pub(crate) fn line_start(text: &str, pos: usize) -> usize {
    text[..pos].rfind('\n').map_or(0, |i| i + 1)
}

/// `pos` 所在行从行首到 `pos` 的内容；若不全是空白则返回 `None`。
pub(crate) fn indent_before(text: &str, pos: usize) -> Option<&str> {
    let s = &text[line_start(text, pos)..pos];
    s.chars().all(|c| c == ' ' || c == '\t').then_some(s)
}
