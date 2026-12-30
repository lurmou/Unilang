//! 交给原作者：按英文结构导出 + 改动说明 + 交稿记录。

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use unilang_core::State;
use unilang_core::loose::loose_eq;
use unilang_formats::FormatKind;
use unilang_profiles::Profile;
use unilang_store::{DeliveryUnit, Store, UnitFilter};

use crate::{ExportFile, rel_path};

#[derive(Debug, Clone)]
pub enum MirrorOut {
    /// 写到这个目录下（按译文文件的相对路径）。
    Dir(PathBuf),
    /// 覆盖工作副本（没设工作副本时覆盖 mod 目录里的译文文件），先备份。
    InPlace { backup_dir: PathBuf },
}

#[derive(Debug, Clone)]
pub struct MirrorOptions {
    pub out: MirrorOut,
    /// 把译文里的真换行写成 `\n`。
    pub escape_newlines: bool,
    /// 记一次交稿（以后改动说明可以对照这一次）。
    pub deliver: bool,
    pub note: Option<String>,
}

/// 默认导出目录名：清洗后的 mod 名 + `-{mod_id}`（server 与 CLI 共用同一口径）。
///
/// 只用清洗后的名字会撞车：mod 表的唯一键是 `(game_id, root)`，同名 mod
/// （不同游戏、不同目录）完全合法；仅标点/空格不同的名字（`Mod A` 与
/// `Mod_A`、`Mod/A` 与 `Mod:A`）清洗后也同名，仅大小写不同的名字在
/// Windows/macOS 默认文件系统上是同一个目录——后导出的会覆盖先导出的
/// 同相对路径文件。空名清洗后是空串，`join("")` 会把文件直接写进
/// exports 根目录。带上 mod_id 后每个 mod 一个目录；后缀同时让
/// `CON`/`NUL` 之类 Windows 保留名不再是保留名。名字部分截到
/// 80 个字符，避免超长 mod 名超过单段路径长度上限（常见 255 字符，
/// CJK 每字 3 字节时 80 字仍在限内）。
pub fn export_dir_name(name: &str, mod_id: i64) -> String {
    let safe: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(80)
        .collect();
    let safe: &str = if safe.is_empty() { "mod" } else { &safe };
    format!("{safe}-{mod_id}")
}

fn backup(file: &Path, dir: &Path) -> Result<PathBuf> {
    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    backup_at(file, dir, ts)
}

/// 备份到平铺的备份目录：多个资源常同名（如各子目录的 `SimplifiedChinese.xml`），
/// 同一毫秒内先后备份时追加序号并以独占方式创建，绝不覆盖已有备份。
fn backup_at(file: &Path, dir: &Path, ts: u128) -> Result<PathBuf> {
    std::fs::create_dir_all(dir).with_context(|| format!("创建 {}", dir.display()))?;
    let name = file
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "file".into());
    let mut seq = 0u32;
    let (dest, mut out) = loop {
        let dest = if seq == 0 {
            dir.join(format!("{name}.{ts}.bak"))
        } else {
            dir.join(format!("{name}.{ts}.{seq}.bak"))
        };
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&dest)
        {
            Ok(f) => break (dest, f),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => seq += 1,
            Err(e) => {
                return Err(e).with_context(|| format!("备份 {}", file.display()));
            }
        }
    };
    let copied = std::fs::File::open(file)
        .and_then(|mut src| std::io::copy(&mut src, &mut out));
    if let Err(e) = copied {
        drop(out);
        let _ = std::fs::remove_file(&dest);
        return Err(e).with_context(|| format!("备份 {}", file.display()));
    }
    Ok(dest)
}

/// 以英文原文文件为底稿，逐条换成译文：注释、`<Override>`、key 顺序都和英文一致；
/// 英文里已经没有的 key 自然不会出现。没有译文的条目保留英文（游戏本来也会退回英文）。
pub fn export_mirror(
    store: &Store,
    profile: &Profile,
    mod_id: i64,
    opts: &MirrorOptions,
) -> Result<Vec<ExportFile>> {
    let m = store
        .get_mod(mod_id)?
        .with_context(|| format!("没有 id 为 {mod_id} 的 mod"))?;
    let root = PathBuf::from(&m.root);
    let mut out = Vec::new();
    let mut snapshot = Vec::new();
    for r in store.resources(mod_id)? {
        let rule = profile
            .rules
            .get(r.rule)
            .context("游戏配置缺少这条资源规则")?;
        let src_path = rel_path(&root, &r.source_path);
        let src_text = std::fs::read_to_string(&src_path)
            .with_context(|| format!("读取 {}", src_path.display()))?;
        let mut updates: Vec<(String, String)> = store
            .exportable(r.id, &r.target_lang)?
            .into_iter()
            .map(|(k, t, _)| (k, t))
            .collect();
        if opts.escape_newlines {
            for (_, t) in &mut updates {
                *t = t.replace("\r\n", "\\n").replace('\n', "\\n");
            }
        }
        let res = unilang_formats::write(rule.format, &src_text, &updates)
            .with_context(|| format!("生成 {}", r.target_path))?;
        let mut text = res.text;
        if rule.format == FormatKind::XmlKeyed && !rule.mirror_root_attrs.is_empty() {
            let attrs: Vec<(&str, &str)> = rule
                .mirror_root_attrs
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            text = unilang_formats::set_xml_root_attrs(&text, &attrs)?;
        }
        let dest = match &opts.out {
            // 用 mod 里译文文件的路径和名字：作者拿到后直接覆盖。
            MirrorOut::Dir(d) => rel_path(d, &r.target_path),
            MirrorOut::InPlace { backup_dir } => {
                let p = match &r.working_path {
                    Some(w) => PathBuf::from(w),
                    None => rel_path(&root, &r.target_path),
                };
                if p.exists() {
                    backup(&p, backup_dir)?;
                }
                p
            }
        };
        if let Some(dir) = dest.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("创建 {}", dir.display()))?;
        }
        std::fs::write(&dest, &text).with_context(|| format!("写入 {}", dest.display()))?;
        out.push(ExportFile {
            path: dest,
            created: false,
            updated: res.updated,
            inserted: res.inserted,
            written: true,
            note: None,
        });
        if opts.deliver {
            for u in store.units_with_translation(r.id, &r.target_lang)? {
                let text =
                    u.tr.filter(|t| t.status.state.exportable())
                        .and_then(|t| t.text);
                snapshot.push(DeliveryUnit {
                    unit_id: u.unit_id,
                    key: u.key,
                    source: u.source,
                    text,
                });
            }
        }
    }
    if opts.deliver {
        store.add_delivery(mod_id, opts.note.as_deref(), &snapshot)?;
    }
    Ok(out)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Against {
    /// 和 mod 自带的译文（原作者手里的版本）比。
    Baseline,
    /// 和上一次交稿比。
    LastDelivery,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChangeStats {
    pub added: usize,
    pub modified: usize,
    pub removed: usize,
    /// 对方有、我这边没有译文（导出时会退回英文）。
    pub missing: usize,
    /// 交稿后英文变了的条目（只在对照上次交稿时统计）。
    pub source_changed: usize,
}

struct Row {
    key: String,
    source: String,
    old: Option<String>,
    new: Option<String>,
}

fn group_name(game_id: &str, key: &str) -> String {
    if let Some(label) = unilang_games::key_group_label(game_id, key) {
        return label.into();
    }
    let prefix = key.split('.').next().unwrap_or(key).to_ascii_lowercase();
    if prefix.is_empty() {
        "其他".into()
    } else {
        prefix
    }
}

fn cell(s: &str) -> String {
    let t = s
        .replace('|', "\\|")
        .replace("\r\n", " ")
        .replace('\n', " ");
    if t.chars().count() > 120 {
        format!("{}…", t.chars().take(120).collect::<String>())
    } else {
        t
    }
}

fn section(md: &mut String, game_id: &str, title: &str, rows: &[Row], cols: (&str, &str)) {
    if rows.is_empty() {
        return;
    }
    md.push_str(&format!("\n## {title}（{}）\n", rows.len()));
    let mut groups: BTreeMap<String, Vec<&Row>> = BTreeMap::new();
    for r in rows {
        groups
            .entry(group_name(game_id, &r.key))
            .or_default()
            .push(r);
    }
    for (g, list) in groups {
        md.push_str(&format!(
            "\n### {g}（{}）\n\n| key | 英文 | {} | {} |\n|---|---|---|---|\n",
            list.len(),
            cols.0,
            cols.1
        ));
        for r in list {
            md.push_str(&format!(
                "| `{}` | {} | {} | {} |\n",
                r.key,
                cell(&r.source),
                cell(r.old.as_deref().unwrap_or("—")),
                cell(r.new.as_deref().unwrap_or("—"))
            ));
        }
    }
}

/// 生成 Markdown 改动说明，可以直接贴到 Discord、邮件或 PR 里。
pub fn changelog(
    store: &Store,
    mod_id: i64,
    against: Against,
    loose: bool,
) -> Result<(String, ChangeStats)> {
    let m = store
        .get_mod(mod_id)?
        .with_context(|| format!("没有 id 为 {mod_id} 的 mod"))?;
    let all = store.browse_units(
        mod_id,
        &UnitFilter {
            limit: 0,
            ..Default::default()
        },
    )?;
    let delivery = match against {
        Against::LastDelivery => Some(
            store
                .last_delivery(mod_id)?
                .context("这个 mod 还没有交稿记录；先用「导出给作者」交一次")?,
        ),
        Against::Baseline => None,
    };
    let prev: std::collections::HashMap<i64, &DeliveryUnit> = delivery
        .as_ref()
        .map(|d| d.units.iter().map(|u| (u.unit_id, u)).collect())
        .unwrap_or_default();

    let (mut added, mut modified, mut removed, mut missing, mut src_changed) =
        (vec![], vec![], vec![], vec![], vec![]);
    let same = |a: &str, b: &str| a == b || (loose && loose_eq(a, b));
    for u in &all.items {
        let active = u.status.state != State::Obsolete;
        let new = u
            .text
            .clone()
            .filter(|_| active && u.status.state.exportable());
        let (old, old_source) = match against {
            Against::Baseline => (u.baseline.clone(), None),
            Against::LastDelivery => match prev.get(&u.unit_id) {
                Some(p) => (p.text.clone(), Some(p.source.clone())),
                None => (None, None),
            },
        };
        let row = || Row {
            key: u.key.clone(),
            source: u.source.clone(),
            old: old.clone(),
            new: new.clone(),
        };
        if !active {
            if old.is_some() {
                removed.push(row());
            }
            continue;
        }
        if let Some(os) = &old_source
            && os != &u.source
        {
            src_changed.push(Row {
                key: u.key.clone(),
                source: u.source.clone(),
                old: Some(os.clone()),
                new: Some(u.source.clone()),
            });
        }
        match (&old, &new) {
            (None, Some(_)) => added.push(row()),
            (Some(o), Some(n)) if !same(o, n) => modified.push(row()),
            (Some(_), None) => missing.push(row()),
            _ => {}
        }
    }
    if against == Against::Baseline {
        for r in store.resources(mod_id)? {
            for (k, t) in store.orphans(r.id)? {
                removed.push(Row {
                    key: k,
                    source: "（英文里已删除）".into(),
                    old: Some(t),
                    new: None,
                });
            }
        }
    }
    let stats = ChangeStats {
        added: added.len(),
        modified: modified.len(),
        removed: removed.len(),
        missing: missing.len(),
        source_changed: src_changed.len(),
    };

    let base_desc = match (&delivery, against) {
        (Some(d), _) => format!("上次交稿（{}）", unilang_mt_date(d.at)),
        (None, _) => "模组内置的简体中文".to_owned(),
    };
    let mut md = format!(
        "# {} 简体中文更新说明\n\n对照：{base_desc}　·　生成：{}\n\n- 新增 {} 条\n- 修订 {} 条\n- 移除 {} 条（英文里已删除）\n",
        m.name,
        unilang_mt_date(now()),
        stats.added,
        stats.modified,
        stats.removed
    );
    if stats.missing > 0 {
        md.push_str(&format!(
            "- 仍缺 {} 条（这些条目会显示英文）\n",
            stats.missing
        ));
    }
    if against == Against::LastDelivery {
        md.push_str(&format!("- 交稿后英文有变化 {} 条\n", stats.source_changed));
    }
    md.push_str("\n译文文件按英文 `English.xml` 的结构和顺序生成，可以直接覆盖原文件。\n");
    section(&mut md, &m.game_id, "修订", &modified, ("原译", "新译"));
    section(&mut md, &m.game_id, "新增", &added, ("原译", "新译"));
    section(&mut md, &m.game_id, "移除", &removed, ("原译", "—"));
    section(
        &mut md,
        &m.game_id,
        "英文有变化",
        &src_changed,
        ("旧英文", "新英文"),
    );
    section(&mut md, &m.game_id, "仍缺", &missing, ("原译", "—"));
    Ok((md, stats))
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn unilang_mt_date(ts: i64) -> String {
    unilang_mt::engines::utc_date(ts)
}

/// 交稿前的检查：没有任何译文时不让导出。
pub fn ensure_has_text(store: &Store, mod_id: i64) -> Result<()> {
    let c = store.counts(mod_id)?;
    if c.active() == c.untranslated {
        bail!("这个 mod 还没有任何译文");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use unilang_profiles::Registry;

    #[test]
    fn mirror_follows_english_structure_and_changelog_counts() {
        let d = tempfile::tempdir().unwrap();
        let m = d.path().join("Mod/Localization");
        std::fs::create_dir_all(&m).unwrap();
        std::fs::write(
            m.join("English.xml"),
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<infotexts language=\"English\" nowhitespace=\"false\" translatedname=\"English\">\n  <Override>\n    <!-- Items -->\n    <a>Depth 6200</a>\n    <b>Bed</b>\n    <c>New thing</c>\n  </Override>\n</infotexts>\n",
        )
        .unwrap();
        std::fs::write(m.join("SimplifiedChinese.xml"), "<infotexts language=\"Simplified Chinese\">\n<b>床</b>\n<a>耐压 6200</a>\n<gone>旧</gone>\n</infotexts>\n").unwrap();
        let reg = Registry::builtin().unwrap();
        let p = reg.get("barotrauma").unwrap();
        let mut s = Store::open_in_memory().unwrap();
        let id = crate::import(&mut s, p, &d.path().join("Mod"), None)
            .unwrap()
            .mod_id;
        let work = d.path().join("work/SimplifiedChinese.xml");
        crate::layers::set_working(&mut s, &reg, id, None, Some(&work)).unwrap();
        std::fs::write(&work, "<infotexts language=\"Simplified Chinese\">\n<b>睡床\n第二行</b>\n<a>耐压 6200</a>\n<c>新东西</c>\n</infotexts>\n").unwrap();
        crate::layers::reimport(&mut s, &reg, id).unwrap();

        let out = d.path().join("out");
        let files = export_mirror(
            &s,
            p,
            id,
            &MirrorOptions {
                out: MirrorOut::Dir(out.clone()),
                escape_newlines: true,
                deliver: true,
                note: None,
            },
        )
        .unwrap();
        assert!(
            files[0]
                .path
                .ends_with("Localization/SimplifiedChinese.xml")
        );
        let text = std::fs::read_to_string(&files[0].path).unwrap();
        assert_eq!(
            text,
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<infotexts language=\"Simplified Chinese\" nowhitespace=\"true\" translatedname=\"中文(简体)\">\n  <Override>\n    <!-- Items -->\n    <a>耐压 6200</a>\n    <b>睡床\\n第二行</b>\n    <c>新东西</c>\n  </Override>\n</infotexts>\n"
        );

        let (md, st) = changelog(&s, id, Against::Baseline, true).unwrap();
        assert_eq!(
            (st.added, st.modified, st.removed, st.missing),
            (1, 1, 1, 0),
            "{md}"
        );
        assert!(md.contains("| `b` | Bed | 床 | 睡床 第二行 |"), "{md}");
        let (_, st2) = changelog(&s, id, Against::LastDelivery, true).unwrap();
        assert_eq!((st2.added, st2.modified), (0, 0), "刚交过稿：没有新改动");
    }

    #[test]
    fn export_dir_name_never_collides_between_mods() {
        // 同名 mod（不同游戏/目录）与仅标点、空格、大小写不同的名字，
        // 清洗后原本同名、后导出覆盖先导出；带 mod_id 后各占一个目录。
        assert_ne!(export_dir_name("Mod A", 1), export_dir_name("Mod A", 2));
        assert_ne!(export_dir_name("Mod A", 1), export_dir_name("Mod_A", 2));
        assert_ne!(export_dir_name("Mod/A", 1), export_dir_name("Mod:A", 2));
        assert_ne!(export_dir_name("!!!", 1), export_dir_name("???", 2));
        assert_ne!(
            export_dir_name("Mod", 1).to_lowercase(),
            export_dir_name("mod", 2).to_lowercase()
        );
        // 空名不再写进 exports 根目录；Windows 保留名带后缀后不再保留。
        assert_eq!(export_dir_name("", 7), "mod-7");
        assert_eq!(export_dir_name("CON", 7), "CON-7");
        assert_eq!(export_dir_name("nul", 7), "nul-7");
        // 超长名字截断，单段长度有界（含后缀）。
        let long = export_dir_name(&"x".repeat(300), 7);
        assert_eq!(long.chars().count(), 82, "{long}");
        let long_cjk = export_dir_name(&"汉".repeat(300), 7);
        assert!(long_cjk.len() <= 255, "{}", long_cjk.len());
        // 健康对照：普通名字清洗口径不变，只多 `-{id}` 后缀；
        // 同一 mod 重复导出仍是同一目录（覆盖自己的旧导出是预期行为）。
        assert_eq!(export_dir_name("My Mod", 3), "My_Mod-3");
        assert_eq!(export_dir_name("潜水服", 3), "潜水服-3");
        assert_eq!(export_dir_name("My Mod", 3), export_dir_name("My Mod", 3));
    }

    #[test]
    fn backup_same_millisecond_never_overwrites() {
        let d = tempfile::tempdir().unwrap();
        let bk = d.path().join("bk");
        let mut dests = Vec::new();
        for (sub, content) in [("a", "first"), ("b", "second")] {
            let dir = d.path().join(sub);
            std::fs::create_dir_all(&dir).unwrap();
            let f = dir.join("SimplifiedChinese.xml");
            std::fs::write(&f, content).unwrap();
            dests.push(backup_at(&f, &bk, 1_700_000_000_000).unwrap());
        }
        assert_ne!(dests[0], dests[1]);
        assert_eq!(std::fs::read_to_string(&dests[0]).unwrap(), "first");
        assert_eq!(std::fs::read_to_string(&dests[1]).unwrap(), "second");
    }
}
