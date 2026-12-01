//! 维护引擎的信号层（架构文档 §5）：
//! - L0 本地：Steam 库目录、`appmanifest`、`appworkshop` 清单；文件指纹。
//! - L1 远程：Steam Web API `GetPublishedFileDetails`（免 key）。
//!
//! 本 crate 只读，不改任何游戏文件，也不碰数据库。

pub mod steam;
pub mod vdf;
pub mod webapi;

use std::path::Path;

/// 一组文件的内容指纹：路径（相对、`/` 分隔）+ 内容的 blake3。路径排序后再算，结果与遍历顺序无关。
pub fn fingerprint(root: &Path, rel_paths: &[String]) -> std::io::Result<String> {
    let mut paths: Vec<&String> = rel_paths.iter().collect();
    paths.sort();
    let mut h = blake3::Hasher::new();
    for rel in paths {
        let bytes = std::fs::read(rel.split('/').fold(root.to_path_buf(), |p, s| p.join(s)))?;
        h.update(rel.as_bytes());
        h.update(&[0]);
        h.update(blake3::hash(&bytes).as_bytes());
    }
    Ok(h.finalize().to_hex()[..32].to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fingerprint_order_independent_and_content_sensitive() {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("a")).unwrap();
        std::fs::write(d.path().join("a/x.xml"), "1").unwrap();
        std::fs::write(d.path().join("y.xml"), "2").unwrap();
        let f1 = fingerprint(d.path(), &["a/x.xml".into(), "y.xml".into()]).unwrap();
        let f2 = fingerprint(d.path(), &["y.xml".into(), "a/x.xml".into()]).unwrap();
        assert_eq!(f1, f2);
        std::fs::write(d.path().join("y.xml"), "3").unwrap();
        assert_ne!(
            f1,
            fingerprint(d.path(), &["a/x.xml".into(), "y.xml".into()]).unwrap()
        );
    }
}
