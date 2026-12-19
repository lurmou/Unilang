//! 游戏适配（架构文档 §12 个人模式接口）：
//! - `LoadOrderReader`：读取当前启用的 mod 与加载顺序；
//! - `LoadOrderWriter`：把汉化包放进加载列表（先备份）；
//! - `PackBuilder`：汉化包的文件布局；
//! - `GameGuard`：游戏运行时拒绝写入。
//!
//! 每个游戏实现一次 `Game`。适配器只读写游戏自己的文件，不碰数据库。

pub mod barotrauma;
pub mod kenshi;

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
///
/// 同一毫秒内备份同名文件（或目标名已被占用）时追加序号并以独占方式创建，
/// 绝不覆盖已有备份——时间戳只有毫秒精度，不能当唯一标识。
pub fn backup(file: &Path, backup_dir: &Path, keep: usize) -> Result<PathBuf> {
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    backup_at(file, backup_dir, keep, ts)
}

fn backup_at(file: &Path, backup_dir: &Path, keep: usize, ts: u128) -> Result<PathBuf> {
    std::fs::create_dir_all(backup_dir).map_err(io(backup_dir))?;
    let name = file
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into());
    let mut seq = 0u32;
    let (dest, mut out) = loop {
        let dest = if seq == 0 {
            backup_dir.join(format!("{name}.{ts}.bak"))
        } else {
            backup_dir.join(format!("{name}.{ts}.{seq}.bak"))
        };
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&dest)
        {
            Ok(f) => break (dest, f),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => seq += 1,
            Err(e) => return Err(io(&dest)(e)),
        }
    };
    let copied = std::fs::File::open(file)
        .and_then(|mut src| std::io::copy(&mut src, &mut out));
    if let Err(e) = copied {
        drop(out);
        let _ = std::fs::remove_file(&dest);
        return Err(io(file)(e));
    }
    drop(out);
    // 轮换只认本文件自己的备份：`{name}.{毫秒}.bak` 或带序号的同形态。
    // 只按前缀匹配会把 `cfg.xml.bak` 这类同前缀文件的备份也算进来删掉。
    let mut olds: Vec<((u128, u32), PathBuf)> = std::fs::read_dir(backup_dir)
        .map_err(io(backup_dir))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter_map(|p| {
            let n = p.file_name()?.to_string_lossy().into_owned();
            let prefix = format!("{name}.");
            let rest = n.strip_prefix(&prefix)?.strip_suffix(".bak")?;
            let (ts, seq) = match rest.split_once('.') {
                Some((t, s)) => (t.parse().ok()?, s.parse().ok()?),
                None => (rest.parse().ok()?, 0),
            };
            Some(((ts, seq), p))
        })
        .collect();
    olds.sort();
    while olds.len() > keep {
        let (_, p) = olds.remove(0);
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

/// 词条在所属游戏实体中的角色（由具体游戏适配器显式声明，不做全局模糊猜词干）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EntityRole {
    /// 实体主名称（如物品名、天赋名、病症名、职业名等）
    Name,
    /// 实体说明/描述（如物品描述、天赋描述、病症描述等）
    Description,
    /// 同实体其他附属字段（如病症死因、任务成功/失败说明等）
    Detail,
}

impl EntityRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Name => "name",
            Self::Description => "description",
            Self::Detail => "detail",
        }
    }
}

/// 游戏适配器显式声明的实体归属信息。
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct EntityRef {
    /// 含类别命名空间的归一化实体标识（如 `"entity:divingsuit"`），防止跨类别误撞。
    pub entity_id: String,
    pub role: EntityRole,
    /// 面向界面和提示词的中文角色标签（如 `"物品名称"`、`"物品描述"`）。
    pub label: &'static str,
}

/// 游戏级静态元信息（不依赖游戏安装目录）：
/// 统一收口各游戏专有的实体关联、交稿分组名与专有名词识别规则，避免在 ops/server 中散落硬编码。
pub trait GameMeta: Sync {
    fn id(&self) -> &'static str;
    /// 解析 key 的同实体归属（如潜渊症 `entityname.X` ↔ `entitydescription.X`）。
    fn entity_ref(&self, _key: &str) -> Option<EntityRef> {
        None
    }
    /// 返回与 `key` 同实体的其他精确候选 key（全部小写，不含自身）。
    fn related_keys(&self, _key: &str) -> Vec<String> {
        Vec::new()
    }
    /// 交稿更新说明里按 key 归类时的可读中文分组名。
    fn key_group_label(&self, _key: &str) -> Option<&'static str> {
        None
    }
    /// 判断该 key 是否代表游戏专有名词（如物品名/天赋名/病症名），适合从本体官译沉淀为术语。
    fn is_proper_noun_key(&self, _key: &str) -> bool {
        false
    }
}

/// 已注册的游戏静态元信息表；接入新游戏时只需在此追加一项。
const META_REGISTRY: &[&dyn GameMeta] = &[&barotrauma::BAROTRAUMA_META];

/// 按 `game_id` 查游戏静态元信息；未注册游戏返回 `None`。
pub fn meta(game_id: &str) -> Option<&'static dyn GameMeta> {
    META_REGISTRY
        .iter()
        .copied()
        .find(|m| m.id().eq_ignore_ascii_case(game_id))
}

/// 按游戏适配器规则解析一条 key 的实体归属；未显式支持的游戏一律返回 `None`。
pub fn entity_ref(game_id: &str, key: &str) -> Option<EntityRef> {
    meta(game_id).and_then(|m| m.entity_ref(key))
}

/// 按游戏适配器规则返回同实体的其他精确候选 key（全部小写，供数据库精确查询）。
pub fn related_keys(game_id: &str, key: &str) -> Vec<String> {
    meta(game_id)
        .map(|m| m.related_keys(key))
        .unwrap_or_default()
}

/// 按游戏适配器规则返回 key 的可读分组名（供交稿更新说明归类）。
pub fn key_group_label(game_id: &str, key: &str) -> Option<&'static str> {
    meta(game_id).and_then(|m| m.key_group_label(key))
}

/// 按游戏适配器规则判断 key 是否适合沉淀为专有名词术语。
pub fn is_proper_noun_key(game_id: &str, key: &str) -> bool {
    meta(game_id).is_some_and(|m| m.is_proper_noun_key(key))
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
    fn backup_same_millisecond_never_overwrites() {
        let d = tempfile::tempdir().unwrap();
        let b = d.path().join("bk");
        // 不同目录、同名文件、同一毫秒：两份备份都必须留住。
        let mut dests = Vec::new();
        for (sub, content) in [("a", "first"), ("b", "second")] {
            let dir = d.path().join(sub);
            std::fs::create_dir_all(&dir).unwrap();
            let f = dir.join("cfg.xml");
            std::fs::write(&f, content).unwrap();
            dests.push(backup_at(&f, &b, 10, 1_700_000_000_000).unwrap());
        }
        assert_ne!(dests[0], dests[1]);
        assert_eq!(std::fs::read_to_string(&dests[0]).unwrap(), "first");
        assert_eq!(std::fs::read_to_string(&dests[1]).unwrap(), "second");
    }

    #[test]
    fn backup_rotation_only_prunes_own_backups() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("cfg.xml");
        std::fs::write(&f, "new").unwrap();
        let b = d.path().join("bk");
        std::fs::create_dir_all(&b).unwrap();
        // 本文件旧备份（应被轮换删）与同前缀文件 cfg.xml.bak 的备份（不应动）。
        std::fs::write(b.join("cfg.xml.100.bak"), "old").unwrap();
        std::fs::write(b.join("cfg.xml.bak.200.bak"), "other").unwrap();
        backup_at(&f, &b, 1, 300).unwrap();
        assert!(!b.join("cfg.xml.100.bak").exists());
        assert_eq!(
            std::fs::read_to_string(b.join("cfg.xml.bak.200.bak")).unwrap(),
            "other"
        );
        assert_eq!(
            std::fs::read_to_string(b.join("cfg.xml.300.bak")).unwrap(),
            "new"
        );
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
