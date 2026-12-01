//! 本地 Steam：库目录、已安装游戏、创意工坊已订阅条目（L0 信号，不联网）。

use std::path::{Path, PathBuf};

use crate::vdf;

#[derive(Debug, thiserror::Error)]
pub enum SteamError {
    #[error("找不到 Steam 安装目录（可用 UNILANG_STEAM_ROOT 指定）")]
    NoSteam,
    #[error("读取 {path} 失败：{source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{path}：{source}")]
    Vdf {
        path: PathBuf,
        source: vdf::VdfError,
    },
}

fn read(path: &Path) -> Result<vdf::Value, SteamError> {
    let text = std::fs::read_to_string(path).map_err(|e| SteamError::Io {
        path: path.into(),
        source: e,
    })?;
    vdf::parse(&text).map_err(|e| SteamError::Vdf {
        path: path.into(),
        source: e,
    })
}

/// Steam 安装目录：环境变量 `UNILANG_STEAM_ROOT` → 注册表 → 常见路径。
pub fn steam_root() -> Result<PathBuf, SteamError> {
    if let Ok(p) = std::env::var("UNILANG_STEAM_ROOT") {
        let p = PathBuf::from(p);
        if p.join("steamapps").is_dir() {
            return Ok(p);
        }
    }
    #[cfg(windows)]
    if let Some(p) = registry_steam_path()
        && p.join("steamapps").is_dir()
    {
        return Ok(p);
    }
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from);
    let mut guesses = vec![
        PathBuf::from(r"C:\Program Files (x86)\Steam"),
        PathBuf::from(r"C:\Program Files\Steam"),
    ];
    if let Some(h) = home {
        guesses.push(h.join(".steam/steam"));
        guesses.push(h.join(".local/share/Steam"));
        guesses.push(h.join("Library/Application Support/Steam"));
    }
    guesses
        .into_iter()
        .find(|p| p.join("steamapps").is_dir())
        .ok_or(SteamError::NoSteam)
}

#[cfg(windows)]
fn registry_steam_path() -> Option<PathBuf> {
    // 不引入注册表依赖：调用系统自带的 reg.exe 只读查询。
    let out = std::process::Command::new("reg")
        .args(["query", r"HKCU\Software\Valve\Steam", "/v", "SteamPath"])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let line = text.lines().find(|l| l.contains("SteamPath"))?;
    let value = line.split("REG_SZ").nth(1)?.trim();
    Some(PathBuf::from(value.replace('/', "\\")))
}

/// 全部 Steam 库目录（含主目录）。
pub fn libraries(root: &Path) -> Result<Vec<PathBuf>, SteamError> {
    let path = root.join("steamapps").join("libraryfolders.vdf");
    let mut out = vec![root.to_path_buf()];
    if path.exists() {
        let v = read(&path)?;
        if let Some(lf) = v.get("libraryfolders") {
            for (_, lib) in lf.entries() {
                if let Some(p) = lib.str("path") {
                    let p = PathBuf::from(p);
                    if !out.iter().any(|o| same_path(o, &p)) && p.join("steamapps").is_dir() {
                        out.push(p);
                    }
                }
            }
        }
    }
    Ok(out)
}

fn same_path(a: &Path, b: &Path) -> bool {
    let n = |p: &Path| {
        p.to_string_lossy()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_lowercase()
    };
    n(a) == n(b)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppInstall {
    pub appid: u32,
    pub library: PathBuf,
    pub install_dir: PathBuf,
    pub build_id: Option<String>,
}

/// 在各库里找某个游戏的安装位置（读 `appmanifest_<appid>.acf`）。
pub fn find_app(libs: &[PathBuf], appid: u32) -> Result<Option<AppInstall>, SteamError> {
    for lib in libs {
        let m = lib
            .join("steamapps")
            .join(format!("appmanifest_{appid}.acf"));
        if !m.exists() {
            continue;
        }
        let v = read(&m)?;
        let state = v.get("AppState").unwrap_or(&v);
        if let Some(dir) = state.str("installdir") {
            return Ok(Some(AppInstall {
                appid,
                library: lib.clone(),
                install_dir: lib.join("steamapps").join("common").join(dir),
                build_id: state.str("buildid").map(str::to_owned),
            }));
        }
    }
    Ok(None)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkshopItem {
    pub id: u64,
    /// Steam 已下载版本的更新时间（Unix 秒）。
    pub time_updated: i64,
    pub manifest: Option<String>,
    pub size: Option<u64>,
    /// `steamapps/workshop/content/<appid>/<id>`
    pub content_dir: PathBuf,
}

pub fn workshop_manifest_path(lib: &Path, appid: u32) -> PathBuf {
    lib.join("steamapps")
        .join("workshop")
        .join(format!("appworkshop_{appid}.acf"))
}

/// 某游戏在某个库里已订阅、已下载的创意工坊条目。
pub fn workshop_items(lib: &Path, appid: u32) -> Result<Vec<WorkshopItem>, SteamError> {
    let path = workshop_manifest_path(lib, appid);
    if !path.exists() {
        return Ok(Vec::new());
    }
    let v = read(&path)?;
    let root = v.get("AppWorkshop").unwrap_or(&v);
    let mut out = Vec::new();
    if let Some(items) = root.get("WorkshopItemsInstalled") {
        for (id, item) in items.entries() {
            let Ok(id) = id.parse::<u64>() else { continue };
            out.push(WorkshopItem {
                id,
                time_updated: item
                    .str("timeupdated")
                    .and_then(|t| t.parse().ok())
                    .unwrap_or(0),
                manifest: item.str("manifest").map(str::to_owned),
                size: item.str("size").and_then(|s| s.parse().ok()),
                content_dir: lib
                    .join("steamapps")
                    .join("workshop")
                    .join("content")
                    .join(appid.to_string())
                    .join(id.to_string()),
            });
        }
    }
    out.sort_by_key(|i| i.id);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(p: &Path, s: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, s).unwrap();
    }

    #[test]
    fn libraries_apps_and_workshop() {
        let d = tempfile::tempdir().unwrap();
        let root = d.path().join("Steam");
        let lib2 = d.path().join("Lib2");
        std::fs::create_dir_all(lib2.join("steamapps")).unwrap();
        write(
            &root.join("steamapps/libraryfolders.vdf"),
            &format!(
                "\"libraryfolders\"\n{{\n\"0\" {{ \"path\" \"{}\" }}\n\"1\" {{ \"path\" \"{}\" }}\n\"2\" {{ \"path\" \"Z:\\\\gone\" }}\n}}\n",
                root.display().to_string().replace('\\', "\\\\"),
                lib2.display().to_string().replace('\\', "\\\\")
            ),
        );
        write(
            &lib2.join("steamapps/appmanifest_602960.acf"),
            "\"AppState\"\n{\n\"appid\" \"602960\"\n\"installdir\" \"Barotrauma\"\n\"buildid\" \"26920098\"\n}\n",
        );
        write(
            &lib2.join("steamapps/workshop/appworkshop_602960.acf"),
            "\"AppWorkshop\"\n{\n\"appid\" \"602960\"\n\"WorkshopItemsInstalled\"\n{\n\"3279470465\"\n{\n\"size\" \"38618404\"\n\"timeupdated\" \"1783211824\"\n\"manifest\" \"1637\"\n}\n}\n}\n",
        );
        let libs = libraries(&root).unwrap();
        assert_eq!(libs.len(), 2, "不存在的库被忽略：{libs:?}");
        let app = find_app(&libs, 602960).unwrap().unwrap();
        assert!(app.install_dir.ends_with("steamapps/common/Barotrauma"));
        assert_eq!(app.build_id.as_deref(), Some("26920098"));
        let items = workshop_items(&app.library, 602960).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(
            (items[0].id, items[0].time_updated),
            (3279470465, 1783211824)
        );
        assert!(find_app(&libs, 1).unwrap().is_none());
    }
}
