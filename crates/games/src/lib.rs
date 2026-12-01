//! 游戏适配（架构文档 §12 个人模式接口）：
//! - `LoadOrderReader`：读取当前启用的 mod 与加载顺序；
//! - `LoadOrderWriter`：把汉化包放进加载列表（先备份）；
//! - `PackBuilder`：汉化包的文件布局；
//! - `GameGuard`：游戏运行时拒绝写入。
//!
//! 每个游戏实现一次 `Game`。适配器只读写游戏自己的文件，不碰数据库。

pub mod barotrauma;

use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Debug, thiserror::Error)]
pub enum GameError {
    #[error("游戏正在运行（{0}），请先退出游戏再写入")]
    Running(String),
    #[error("读取 {path} 失败：{source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{path} 格式不对：{msg}")]
    Format { path: PathBuf, msg: String },
    #[error("找不到游戏目录：{0}")]
    NotFound(String),
    #[error("拒绝操作：{0}")]
    Refused(String),
}

pub type Result<T> = std::result::Result<T, GameError>;

pub(crate) fn io(path: &Path) -> impl FnOnce(std::io::Error) -> GameError + '_ {
    move |e| GameError::Io {
        path: path.to_path_buf(),
        source: e,
    }
}

/// 一个 mod 提供的一份文本文件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextFile {
    /// 相对 mod 根目录，`/` 分隔。
    pub rel: String,
    /// 规范语言标签；未知时为文件声明的原样小写。
    pub lang: String,
}

/// 当前启用的一个 mod（或游戏本体）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EnabledMod {
    pub name: String,
    pub root: PathBuf,
    pub workshop_id: Option<u64>,
    /// 加载顺序，0 起。
    pub order: usize,
    /// 是否游戏本体（只提供已有译文，不翻译、不进汉化包）。
    pub core: bool,
    pub texts: Vec<TextFile>,
}

/// 汉化包里的一个文件：相对包根目录的路径 + 内容。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackFile {
    pub rel: String,
    pub content: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallReport {
    pub pack_dir: PathBuf,
    pub files: usize,
    /// 这次是否新加进了加载列表（已在列表里则为 false）。
    pub enabled_now: bool,
    pub backup: Option<PathBuf>,
}

/// 汉化包标记文件：卸载时只删除带这个标记的目录。
pub const PACK_MARKER: &str = ".unilang-pack";

pub trait Game {
    /// 对应的游戏配置 id（`profiles/*.toml`）。
    fn id(&self) -> &str;
    fn game_dir(&self) -> &Path;
    /// 游戏进程名（小写，含扩展名）。
    fn process_names(&self) -> &[&str];
    /// 当前启用的 mod，按加载顺序；游戏本体排在最前（`core = true`）。
    fn enabled_mods(&self) -> Result<Vec<EnabledMod>>;
    /// 汉化包目录。
    fn pack_dir(&self) -> PathBuf;
    /// 给一个 mod 的一份原文文件分配汉化包内的文件路径。
    fn pack_text_path(&self, m: &EnabledMod, source_rel: &str) -> String;
    /// 汉化包的清单文件（例如 Barotrauma 的 filelist.xml），参数是包内全部文本文件路径。
    fn pack_manifest(&self, text_files: &[String]) -> Vec<PackFile>;
    /// 新建译文文件的模板。
    fn text_template(&self) -> &str;
    /// 写入汉化包并加入加载列表。调用方先确认游戏没在运行。
    fn install(&self, files: &[PackFile], backup_dir: &Path) -> Result<InstallReport>;
    /// 从加载列表移除并删除汉化包目录。返回是否做了改动。
    fn uninstall(&self, backup_dir: &Path) -> Result<bool>;
}

/// 游戏是否在运行：返回命中的进程名。
pub fn running(names: &[&str]) -> Option<String> {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};
    let mut sys = System::new();
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
    sys.processes().values().find_map(|p| {
        let n = p.name().to_string_lossy().to_lowercase();
        names.iter().any(|w| *w == n).then_some(n)
    })
}

pub fn guard(g: &dyn Game) -> Result<()> {
    match running(g.process_names()) {
        Some(p) => Err(GameError::Running(p)),
        None => Ok(()),
    }
}

/// 备份一个文件到 `backup_dir`，文件名带时间戳；只保留最近 `keep` 份。
pub fn backup(file: &Path, backup_dir: &Path, keep: usize) -> Result<PathBuf> {
    std::fs::create_dir_all(backup_dir).map_err(io(backup_dir))?;
    let name = file
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into());
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let dest = backup_dir.join(format!("{name}.{ts}.bak"));
    std::fs::copy(file, &dest).map_err(io(file))?;
    let mut olds: Vec<PathBuf> = std::fs::read_dir(backup_dir)
        .map_err(io(backup_dir))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name()
                .map(|n| n.to_string_lossy())
                .is_some_and(|n| n.starts_with(&format!("{name}.")) && n.ends_with(".bak"))
        })
        .collect();
    olds.sort();
    while olds.len() > keep {
        let p = olds.remove(0);
        let _ = std::fs::remove_file(p);
    }
    Ok(dest)
}

/// 原子写文件：先写临时文件再改名，避免写到一半时游戏或断电留下半个文件。
pub fn write_atomic(path: &Path, content: &str) -> Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(io(dir))?;
    }
    let tmp = path.with_extension("unilang-tmp");
    std::fs::write(&tmp, content).map_err(io(&tmp))?;
    std::fs::rename(&tmp, path).map_err(io(path))
}

/// 各启用 mod（含本体）里已有的目标语言 key → 提供它的 mod 名。用于「已有汉化就跳过」。
pub fn existing_keys(
    mods: &[EnabledMod],
    target_lang: &str,
    parse: impl Fn(&Path) -> Option<Vec<String>>,
) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for m in mods {
        for t in m.texts.iter().filter(|t| t.lang == target_lang) {
            let p = t.rel.split('/').fold(m.root.clone(), |p, s| p.join(s));
            if let Some(keys) = parse(&p) {
                for k in keys {
                    out.entry(k).or_insert_with(|| m.name.clone());
                }
            }
        }
    }
    out
}

/// 按名字取适配器。
pub fn open(id: &str, game_dir: PathBuf) -> Result<Box<dyn Game>> {
    match id {
        "barotrauma" => Ok(Box::new(barotrauma::Barotrauma::new(game_dir)?)),
        other => Err(GameError::Refused(format!(
            "个人模式暂不支持 `{other}`（目前支持：barotrauma）"
        ))),
    }
}

/// 支持个人模式的游戏：(配置 id, Steam appid)。
pub const SUPPORTED: &[(&str, u32)] = &[("barotrauma", 602960)];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backup_keeps_latest_n() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("cfg.xml");
        std::fs::write(&f, "x").unwrap();
        let b = d.path().join("bk");
        for _ in 0..5 {
            backup(&f, &b, 3).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(3));
        }
        assert_eq!(std::fs::read_dir(&b).unwrap().count(), 3);
    }

    #[test]
    fn atomic_write_creates_dirs() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("a/b/c.txt");
        write_atomic(&p, "hi").unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "hi");
        assert!(!p.with_extension("unilang-tmp").exists());
    }
}
