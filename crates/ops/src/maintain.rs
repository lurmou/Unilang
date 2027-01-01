//! 维护引擎（架构文档 §5）：检查每个已收录 mod 的本地文件与创意工坊状态，
//! 原文变了就自动增量导入并用 TM 预翻译，远程有新版本就把状态标成「有更新」。
//!
//! 信号：L0 本地文件指纹 + `appworkshop_*.acf`；L1 `GetPublishedFileDetails`（免 key）。
//! 只读游戏文件；写的只有 Unilang 自己的数据库。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use unilang_profiles::Registry;
use unilang_store::{ModSource, Store};
use unilang_sync::{fingerprint, steam, webapi};

use crate::{ImportReport, import_found};

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// 从路径猜创意工坊 id：`.../workshop/content/<appid>/<id>` 或 `.../WorkshopMods/Installed/<id>`。
pub fn workshop_id_from_path(root: &Path) -> Option<u64> {
    let parts: Vec<String> = root
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
        .collect();
    let n = parts.len();
    if n >= 2 {
        let id = &parts[n - 1];
        let parent = &parts[n - 2];
        let grand = if n >= 3 { parts[n - 3].as_str() } else { "" };
        let numeric = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_digit());
        if numeric(id) && (parent == "installed" || (numeric(parent) && grand == "content")) {
            return id.parse().ok();
        }
    }
    None
}

#[derive(Debug, Clone, Default)]
pub struct Options {
    /// 是否查询 Steam Web API。
    pub remote: bool,
    pub api_base: Option<String>,
    /// 原文变化后是否立即用 TM 预翻译。
    pub pretranslate: bool,
    /// Steam 根目录（测试或非常规安装时指定）。
    pub steam_root: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// 首次登记来源。
    Tracked,
    /// 本地原文变了，已增量导入。
    Reimported(Box<ImportReport>),
    /// 创意工坊有新版本，Steam 还没下载。
    RemoteNewer { local: Option<i64>, remote: i64 },
    /// 创意工坊上找不到了。
    RemoteMissing,
    /// mod 目录不见了（退订或移动）。
    LocalMissing,
    /// 这个 mod 检查失败（配置丢失、原文解析失败等）；其余 mod 照常检查，
    /// 失败不落库（指纹不推进），下轮重试。括号里是失败原因。
    Failed(String),
}

#[derive(Debug, Clone)]
pub struct ModCheck {
    pub mod_id: i64,
    pub name: String,
    pub changes: Vec<Change>,
    pub filled_from_tm: usize,
}

#[derive(Debug, Clone, Default)]
pub struct Report {
    pub checked: usize,
    pub mods: Vec<ModCheck>,
    /// Web API 失败时的原因（本地检查照常完成）。
    pub remote_error: Option<String>,
}

/// 本地创意工坊清单里每个条目的 `timeupdated`。
fn local_workshop_times(opts: &Options, appids: &[u32]) -> HashMap<u64, i64> {
    let mut out = HashMap::new();
    let root = match &opts.steam_root {
        Some(r) => Ok(r.clone()),
        None => steam::steam_root(),
    };
    let Ok(root) = root else { return out };
    let Ok(libs) = steam::libraries(&root) else {
        return out;
    };
    for lib in &libs {
        for &appid in appids {
            if let Ok(items) = steam::workshop_items(lib, appid) {
                for it in items {
                    out.insert(it.id, it.time_updated);
                }
            }
        }
    }
    out
}

/// 检查库里全部 mod（或 `only` 指定的）。
pub fn check(
    store: &mut Store,
    reg: &Registry,
    only: Option<i64>,
    opts: &Options,
) -> Result<Report> {
    let mods: Vec<_> = store
        .mods()?
        .into_iter()
        .filter(|m| only.is_none_or(|id| m.id == id))
        .collect();
    let appids: Vec<u32> = mods
        .iter()
        .filter_map(|m| reg.get(&m.game_id).ok().and_then(|p| p.steam_appid))
        .collect();
    let local_times = local_workshop_times(opts, &appids);
    let mut rep = Report {
        checked: mods.len(),
        ..Default::default()
    };

    // 远程：一次批量查询全部创意工坊 id。
    let mut sources: Vec<ModSource> = Vec::new();
    for m in &mods {
        let mut s = store.mod_source(m.id)?.unwrap_or(ModSource {
            mod_id: m.id,
            ..Default::default()
        });
        if s.workshop_id.is_none() {
            s.workshop_id = workshop_id_from_path(Path::new(&m.root));
        }
        if s.appid.is_none() {
            s.appid = reg.get(&m.game_id).ok().and_then(|p| p.steam_appid);
        }
        sources.push(s);
    }
    let ids: Vec<u64> = sources.iter().filter_map(|s| s.workshop_id).collect();
    let mut remote: HashMap<u64, webapi::Details> = HashMap::new();
    if opts.remote && !ids.is_empty() {
        let base = opts
            .api_base
            .clone()
            .unwrap_or_else(|| webapi::DEFAULT_BASE.to_owned());
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        match rt.block_on(webapi::published_file_details(&base, &ids)) {
            Ok(list) => remote = list.into_iter().map(|d| (d.id, d)).collect(),
            Err(e) => rep.remote_error = Some(e.to_string()),
        }
    }

    for (m, mut src) in mods.into_iter().zip(sources) {
        let mut changes = Vec::new();
        let mut filled = 0;
        // 单个 mod 的失败（配置丢失、目录不可读、原文解析失败等）只记进它自己的
        // 报告，不中断其余 mod——与远程查询失败不挡本地检查是同一姿态。失败时
        // 不落库：指纹与首次登记状态都不推进，修好后下轮照常重试、照常导入。
        let result = (|store: &mut Store,
                       src: &mut ModSource,
                       changes: &mut Vec<Change>,
                       filled: &mut usize|
         -> Result<()> {
            let profile = reg.get(&m.game_id)?;
            let root = PathBuf::from(&m.root);
            let first = store.mod_source(m.id)?.is_none();
            if first {
                changes.push(Change::Tracked);
            }
            if let Some(id) = src.workshop_id {
                if let Some(t) = local_times.get(&id) {
                    src.local_time_updated = Some(*t);
                }
                if let Some(d) = remote.get(&id) {
                    src.remote_missing = !d.found;
                    if d.found {
                        src.remote_time_updated = d.time_updated;
                        if src.title.is_none() {
                            src.title = d.title.clone();
                        }
                    }
                    if src.remote_missing {
                        changes.push(Change::RemoteMissing);
                    } else if src.remote_newer() {
                        changes.push(Change::RemoteNewer {
                            local: src.local_time_updated,
                            remote: src.remote_time_updated.unwrap_or(0),
                        });
                    }
                }
            }

            if !root.is_dir() {
                changes.push(Change::LocalMissing);
            } else {
                // 只看库里登记过的原文文件，加上配置新发现的文件。
                let found = crate::layers::merged_resources(store, profile, m.id, &root)?;
                let rels: Vec<String> = found.iter().map(|d| d.source_rel.clone()).collect();
                let fp = fingerprint(&root, &rels)
                    .with_context(|| format!("读取 {}", root.display()))?;
                if src.fingerprint.as_deref() != Some(fp.as_str()) {
                    // 指纹为空不等于已同步：首次检查时目录缺失会登记一行空指纹，
                    // 目录恢复后若只推进指纹不导入，缺失期间的原文变化会被静默
                    // 吞掉、译文与原文从此对不上。故空指纹一律先增量导入再推进；
                    // 只有首次登记的基线导入不报 Reimported（已有 Tracked）。
                    let had_fingerprint = src.fingerprint.is_some();
                    let r = import_found(store, profile, &root, Some(&m.name), &found)?;
                    let counts = (r.added, r.changed, r.removed);
                    store.add_mod_version(m.id, &fp, src.local_time_updated, counts)?;
                    if had_fingerprint || !first {
                        changes.push(Change::Reimported(Box::new(r)));
                    }
                    src.fingerprint = Some(fp);
                    if opts.pretranslate {
                        *filled = crate::tm::pretranslate(store, m.id)?.filled;
                    }
                }
            }
            src.last_checked = Some(now());
            store.put_mod_source(src)?;
            Ok(())
        })(store, &mut src, &mut changes, &mut filled);
        if let Err(e) = result {
            changes.push(Change::Failed(format!("{e:#}")));
        }
        if !changes.is_empty() || filled > 0 {
            rep.mods.push(ModCheck {
                mod_id: m.id,
                name: m.name,
                changes,
                filled_from_tm: filled,
            });
        }
    }
    Ok(rep)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workshop_id_detection() {
        assert_eq!(
            workshop_id_from_path(Path::new(
                r"E:\SteamLibrary\steamapps\workshop\content\602960\3279470465"
            )),
            Some(3279470465)
        );
        assert_eq!(
            workshop_id_from_path(Path::new(
                r"C:\Users\x\AppData\Local\Daedalic Entertainment GmbH\Barotrauma\WorkshopMods\Installed\3279470465"
            )),
            Some(3279470465)
        );
        assert_eq!(
            workshop_id_from_path(Path::new(r"E:\Barotrauma\LocalMods\XenoEnergistics")),
            None
        );
        assert_eq!(workshop_id_from_path(Path::new(r"D:\foo\12345")), None);
    }

    const EN1: &str = "<infotexts language=\"English\">\n  <a.one>One</a.one>\n  <a.two>Two</a.two>\n</infotexts>\n";
    const EN2: &str = "<infotexts language=\"English\">\n  <a.one>One changed</a.one>\n  <a.three>Three</a.three>\n</infotexts>\n";

    fn setup(dir: &Path) -> (Store, Registry, PathBuf, i64) {
        let reg = Registry::builtin().unwrap();
        // 模拟创意工坊目录结构：content/602960/<id>
        let m = dir.join("steamapps/workshop/content/602960/777");
        std::fs::create_dir_all(m.join("Texts")).unwrap();
        std::fs::write(m.join("Texts/English.xml"), EN1).unwrap();
        let mut s = Store::open_in_memory().unwrap();
        let id = crate::import(&mut s, reg.get("barotrauma").unwrap(), &m, None)
            .unwrap()
            .mod_id;
        (s, reg, m, id)
    }

    #[test]
    fn detects_local_change_and_reimports() {
        let d = tempfile::tempdir().unwrap();
        let (mut s, reg, m, id) = setup(d.path());
        let opts = Options {
            steam_root: Some(d.path().join("nosteam")),
            ..Default::default()
        };
        let r = check(&mut s, &reg, None, &opts).unwrap();
        assert!(matches!(r.mods[0].changes[..], [Change::Tracked]));
        assert_eq!(s.mod_source(id).unwrap().unwrap().workshop_id, Some(777));
        assert_eq!(
            s.mod_versions(id).unwrap().len(),
            1,
            "首次检查记一个基线版本"
        );

        let r = check(&mut s, &reg, None, &opts).unwrap();
        assert!(r.mods.is_empty(), "没有变化就没有报告");

        std::fs::write(m.join("Texts/English.xml"), EN2).unwrap();
        let r = check(&mut s, &reg, None, &opts).unwrap();
        let Change::Reimported(imp) = &r.mods[0].changes[0] else {
            panic!("{:?}", r.mods[0].changes)
        };
        assert_eq!((imp.added, imp.changed, imp.removed), (1, 1, 1));
        assert_eq!(s.mod_versions(id).unwrap().len(), 2);
        let st = crate::status(&s).unwrap();
        assert_eq!(st[0].counts.obsolete, 1);
    }

    #[test]
    fn remote_newer_and_missing_drive_status() {
        let d = tempfile::tempdir().unwrap();
        let (mut s, reg, _m, id) = setup(d.path());
        // 本地 Steam 清单：已下载版本时间 100。
        let lib = d.path().to_path_buf();
        std::fs::create_dir_all(lib.join("steamapps/workshop")).unwrap();
        std::fs::write(
            lib.join("steamapps/workshop/appworkshop_602960.acf"),
            "\"AppWorkshop\"\n{\n\"WorkshopItemsInstalled\"\n{\n\"777\"\n{\n\"timeupdated\" \"100\"\n}\n}\n}\n",
        )
        .unwrap();

        let rt = tokio::runtime::Runtime::new().unwrap();
        let server = rt.block_on(wiremock::MockServer::start());
        rt.block_on(
            wiremock::Mock::given(wiremock::matchers::method("POST"))
                .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "response": {"publishedfiledetails": [{"publishedfileid": "777", "result": 1, "title": "Mod", "time_updated": 200}]}
                })))
                .up_to_n_times(1)
                .mount(&server),
        );
        rt.block_on(
            wiremock::Mock::given(wiremock::matchers::method("POST"))
                .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "response": {"publishedfiledetails": [{"publishedfileid": "777", "result": 9}]}
                })))
                .mount(&server),
        );
        let opts = Options {
            remote: true,
            api_base: Some(server.uri()),
            steam_root: Some(lib),
            ..Default::default()
        };
        let r = check(&mut s, &reg, None, &opts).unwrap();
        assert!(
            r.mods[0].changes.contains(&Change::RemoteNewer {
                local: Some(100),
                remote: 200
            }),
            "{:?}",
            r.mods[0].changes
        );
        assert_eq!(
            crate::status(&s).unwrap()[0].status,
            unilang_core::ModStatus::HasUpdate
        );
        assert_eq!(
            s.mod_source(id).unwrap().unwrap().title.as_deref(),
            Some("Mod")
        );

        let r = check(&mut s, &reg, None, &opts).unwrap();
        assert!(r.mods[0].changes.contains(&Change::RemoteMissing));
        assert_eq!(
            crate::status(&s).unwrap()[0].status,
            unilang_core::ModStatus::Removed
        );
    }

    #[test]
    fn one_broken_mod_does_not_block_others_and_retries() {
        let d = tempfile::tempdir().unwrap();
        let reg = Registry::builtin().unwrap();
        let mut s = Store::open_in_memory().unwrap();
        // 坏 mod 排在前面：游戏配置已丢失（用户删了自定义配置）。
        let broken_root = d.path().join("Broken");
        std::fs::create_dir_all(&broken_root).unwrap();
        s.upsert_game("gone-profile", "Gone").unwrap();
        let broken = s
            .upsert_mod("gone-profile", "Broken", &broken_root.to_string_lossy())
            .unwrap();
        // 健康 mod：正常导入。
        let m = d.path().join("steamapps/workshop/content/602960/777");
        std::fs::create_dir_all(m.join("Texts")).unwrap();
        std::fs::write(m.join("Texts/English.xml"), EN1).unwrap();
        let id = crate::import(&mut s, reg.get("barotrauma").unwrap(), &m, None)
            .unwrap()
            .mod_id;
        let opts = Options {
            steam_root: Some(d.path().join("nosteam")),
            ..Default::default()
        };
        let find = |r: &Report, mid: i64| {
            r.mods
                .iter()
                .find(|c| c.mod_id == mid)
                .unwrap_or_else(|| panic!("mod {mid} 不在报告里：{:?}", r.mods))
                .changes
                .clone()
        };

        // 坏 mod 报 Failed，健康 mod 照常首次登记；坏 mod 不落库。
        let r = check(&mut s, &reg, None, &opts).unwrap();
        assert!(
            matches!(&find(&r, broken)[..], [Change::Failed(_)]),
            "{:?}",
            find(&r, broken)
        );
        assert!(matches!(&find(&r, id)[..], [Change::Tracked]));
        assert!(s.mod_source(broken).unwrap().is_none(), "失败不落库");
        let fp_before = s.mod_source(id).unwrap().unwrap().fingerprint;
        assert!(fp_before.is_some());

        // 健康 mod 的新版英文写坏了：报 Failed，指纹不推进。
        std::fs::write(
            m.join("Texts/English.xml"),
            "<infotexts language=\"English\">\n  <a.one>One</a.two>\n</infotexts>\n",
        )
        .unwrap();
        let r = check(&mut s, &reg, None, &opts).unwrap();
        assert!(
            find(&r, id)
                .iter()
                .any(|c| matches!(c, Change::Failed(_))),
            "{:?}",
            find(&r, id)
        );
        assert_eq!(
            s.mod_source(id).unwrap().unwrap().fingerprint,
            fp_before,
            "解析失败不推进指纹"
        );

        // 修好英文：下轮照常增量导入（不被失败吞掉这一版）。
        std::fs::write(m.join("Texts/English.xml"), EN2).unwrap();
        let r = check(&mut s, &reg, None, &opts).unwrap();
        assert!(
            find(&r, id)
                .iter()
                .any(|c| matches!(c, Change::Reimported(_))),
            "{:?}",
            find(&r, id)
        );
        assert!(
            matches!(&find(&r, broken)[..], [Change::Failed(_)]),
            "坏 mod 每轮如实报，不挡别人"
        );
    }

    #[test]
    fn missing_first_check_then_return_reimports() {
        // 修复前：首次检查时目录缺失登记空指纹行，目录带着新版原文恢复后
        // 只推进指纹不导入，缺失期间的变化被静默吞掉。
        let d = tempfile::tempdir().unwrap();
        let (mut s, reg, m, id) = setup(d.path());
        let opts = Options {
            steam_root: Some(d.path().join("nosteam")),
            ..Default::default()
        };
        std::fs::remove_dir_all(&m).unwrap();
        let r = check(&mut s, &reg, None, &opts).unwrap();
        assert!(matches!(
            r.mods[0].changes[..],
            [Change::Tracked, Change::LocalMissing]
        ));
        assert!(s.mod_source(id).unwrap().unwrap().fingerprint.is_none());
        assert_eq!(s.mod_versions(id).unwrap().len(), 0);

        // 目录带着新版原文恢复：必须增量导入并报告，而不是当基线吞掉。
        std::fs::create_dir_all(m.join("Texts")).unwrap();
        std::fs::write(m.join("Texts/English.xml"), EN2).unwrap();
        let r = check(&mut s, &reg, None, &opts).unwrap();
        let Change::Reimported(imp) = &r.mods[0].changes[0] else {
            panic!("{:?}", r.mods[0].changes)
        };
        assert_eq!((imp.added, imp.changed, imp.removed), (1, 1, 1));
        assert_eq!(s.mod_versions(id).unwrap().len(), 1);
        assert_eq!(crate::status(&s).unwrap()[0].counts.obsolete, 1);

        // 健康对照：同步后再查无变化、无报告。
        let r = check(&mut s, &reg, None, &opts).unwrap();
        assert!(r.mods.is_empty(), "没有变化就没有报告");
    }

    #[test]
    fn missing_first_check_then_return_unchanged_syncs_baseline() {
        // 目录缺失期间原文没变：恢复后仍要把基线指纹与版本登记上，
        // 导入计数为零，之后不再重复报告。
        let d = tempfile::tempdir().unwrap();
        let (mut s, reg, m, id) = setup(d.path());
        let opts = Options {
            steam_root: Some(d.path().join("nosteam")),
            ..Default::default()
        };
        std::fs::remove_dir_all(&m).unwrap();
        check(&mut s, &reg, None, &opts).unwrap();

        std::fs::create_dir_all(m.join("Texts")).unwrap();
        std::fs::write(m.join("Texts/English.xml"), EN1).unwrap();
        let r = check(&mut s, &reg, None, &opts).unwrap();
        let Change::Reimported(imp) = &r.mods[0].changes[0] else {
            panic!("{:?}", r.mods[0].changes)
        };
        assert_eq!((imp.added, imp.changed, imp.removed), (0, 0, 0));
        assert!(s.mod_source(id).unwrap().unwrap().fingerprint.is_some());
        assert_eq!(s.mod_versions(id).unwrap().len(), 1);

        let r = check(&mut s, &reg, None, &opts).unwrap();
        assert!(r.mods.is_empty(), "没有变化就没有报告");
    }

    #[test]
    fn remote_error_does_not_block_local() {
        let d = tempfile::tempdir().unwrap();
        let (mut s, reg, _m, _) = setup(d.path());
        let opts = Options {
            remote: true,
            api_base: Some("http://127.0.0.1:9".into()),
            steam_root: Some(d.path().join("x")),
            ..Default::default()
        };
        let r = check(&mut s, &reg, None, &opts).unwrap();
        assert!(r.remote_error.is_some());
        assert_eq!(r.checked, 1);
    }
}
