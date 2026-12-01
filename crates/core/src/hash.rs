/// 源文本指纹：blake3 前 16 字节的十六进制。
///
/// 用于判断「key 不变但原文改了」，从而触发 `Event::SourceChanged`。
pub fn source_hash(text: &str) -> String {
    let hash = blake3::hash(text.as_bytes());
    hash.as_bytes()[..16]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_and_sensitive() {
        assert_eq!(source_hash("abc"), source_hash("abc"));
        assert_ne!(source_hash("abc"), source_hash("abd"));
        assert_eq!(source_hash("abc").len(), 32);
    }
}
