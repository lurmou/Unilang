use std::path::Path;

use unilang_games::Game;
use unilang_games::barotrauma::Barotrauma;
use unilang_profiles::Registry;
use unilang_store::Store;

use super::*;

const CFG: &str = "<config>\n  <contentpackages>\n    <corepackage\n      path=\"Content/ContentPackages/Vanilla.xml\" />\n    <regularpackages>\n      <package\n        path=\"LocalMods/A/filelist.xml\" />\n      <package\n        path=\"LocalMods/B/filelist.xml\" />\n      <package\n        path=\"LocalMods/B-CN/filelist.xml\" />\n    </regularpackages>\n  </contentpackages>\n</config>\n";

fn w(root: &Path, rel: &str, s: &str) {
    let p = root.join(rel);
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, s).unwrap();
}

/// 本体（有中文）+ A（只有英文，部分 key 复用本体）+ B（英文）+ B-CN（别人给 B 做的汉化，只覆盖一部分）。
fn game(d: &Path) -> Barotrauma {
    w(
        d,
        "Content/ContentPackages/Vanilla.xml",
        "<contentpackage name=\"Vanilla\" corepackage=\"true\" gameversion=\"1.15.33.2\">\n  <Text file=\"Content/Texts/Chinese.xml\" />\n</contentpackage>",
    );
    w(
        d,
        "Content/Texts/Chinese.xml",
        "<infotexts language=\"Simplified Chinese\"><entityname.wrench>扳手</entityname.wrench></infotexts>",
    );
    w(
        d,
        "LocalMods/A/filelist.xml",
        "<contentpackage name=\"Mod A\">\n  <Text file=\"%ModDir%/Texts/English.xml\" />\n</contentpackage>",
    );
    w(
        d,
        "LocalMods/A/Texts/English.xml",
        "<infotexts language=\"English\">\n  <a.power>Power Core</a.power>\n  <a.hello>Hello [name]</a.hello>\n  <entityname.wrench>Big Wrench</entityname.wrench>\n</infotexts>\n",
    );
    w(
        d,
        "LocalMods/B/filelist.xml",
        "<contentpackage name=\"Mod B\" steamworkshopid=\"555\">\n  <Text file=\"%ModDir%/Loc/English.xml\" />\n</contentpackage>",
    );
    w(
        d,
        "LocalMods/B/Loc/English.xml",
        "<infotexts language=\"English\">\n  <b.one>One</b.one>\n  <b.two>Two</b.two>\n</infotexts>\n",
    );
    w(
        d,
        "LocalMods/B-CN/filelist.xml",
        "<contentpackage name=\"Mod B 汉化\">\n  <Text file=\"%ModDir%/SimplifiedChinese.xml\" />\n</contentpackage>",
    );
    w(
        d,
        "LocalMods/B-CN/SimplifiedChinese.xml",
        "<infotexts language=\"Simplified Chinese\">\n  <b.one>一</b.one>\n</infotexts>\n",
    );
    w(d, "config_player.xml", CFG);
    Barotrauma::new(d.to_path_buf())
        .unwrap()
        .with_processes(&["unilang-test-no-such-process"])
}

fn opts(d: &Path) -> Options {
    Options {
        dry_run: false,
        backup_dir: d.join("backups"),
        translate: Default::default(),
        exclude: Vec::new(),
    }
}

#[test]
fn dry_run_plans_without_writing() {
    let d = tempfile::tempdir().unwrap();
    let g = game(d.path());
    let p = Registry::builtin()
        .unwrap()
        .get("barotrauma")
        .unwrap()
        .clone();
    let mut s = Store::open_in_memory().unwrap();
    let r = sync(
        &mut s,
        &p,
        &g,
        &[],
        &[],
        &Options {
            dry_run: true,
            ..opts(d.path())
        },
    )
    .unwrap();
    let plan: Vec<_> = r
        .mods
        .iter()
        .map(|m| (m.name.as_str(), m.source_keys, m.covered, m.missing))
        .collect();
    assert_eq!(plan, vec![("Mod A", 3, 1, 2), ("Mod B", 2, 1, 1)]);
    assert!(
        r.skipped.iter().any(|(n, _)| n == "Mod B 汉化"),
        "纯汉化包没有英文，跳过"
    );
    assert!(s.mods().unwrap().is_empty(), "试跑不写库");
    assert!(!g.pack_dir().exists());

    // 排除 Mod A：不进计划，记一条跳过原因。路径比较不分大小写和斜杠方向。
    let a = g
        .enabled_mods()
        .unwrap()
        .into_iter()
        .find(|m| m.name == "Mod A")
        .unwrap();
    let raw = a.root.to_string_lossy().to_uppercase().replace('\\', "/");
    let r = sync(
        &mut s,
        &p,
        &g,
        &[],
        &[],
        &Options {
            dry_run: true,
            exclude: vec![raw],
            ..opts(d.path())
        },
    )
    .unwrap();
    assert_eq!(
        r.mods.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(),
        vec!["Mod B"]
    );
    assert!(
        r.skipped
            .iter()
            .any(|(n, w)| n == "Mod A" && w == "设为不汉化")
    );
}

#[test]
fn builds_pack_from_tm_and_skips_covered_keys() {
    let d = tempfile::tempdir().unwrap();
    let g = game(d.path());
    let p = Registry::builtin()
        .unwrap()
        .get("barotrauma")
        .unwrap()
        .clone();
    let mut s = Store::open_in_memory().unwrap();
    // TM 里已有 「Power Core」和「Two」的译文（例如工作室模式翻过）。
    let tmx = unilang_tm::tmx::write(
        "en",
        &[
            unilang_tm::tmx::TmxUnit {
                source_lang: "en".into(),
                target_lang: "zh-Hans".into(),
                source: "Power Core".into(),
                target: "能源核心".into(),
                props: vec![],
            },
            unilang_tm::tmx::TmxUnit {
                source_lang: "en".into(),
                target_lang: "zh-Hans".into(),
                source: "Two".into(),
                target: "二".into(),
                props: vec![],
            },
        ],
    );
    crate::tm::import_tmx(&mut s, &tmx, "barotrauma").unwrap();

    let r = sync(&mut s, &p, &g, &[], &[], &opts(d.path())).unwrap();
    assert_eq!(r.tm_filled, 2);
    let plan: Vec<_> = r
        .mods
        .iter()
        .map(|m| (m.name.as_str(), m.covered, m.packed, m.missing))
        .collect();
    assert_eq!(plan, vec![("Mod A", 1, 1, 1), ("Mod B", 1, 1, 0)]);
    let inst = r.install.unwrap();
    assert!(inst.enabled_now);

    let pack = g.pack_dir();
    let filelist = std::fs::read_to_string(pack.join("filelist.xml")).unwrap();
    assert!(filelist.contains("Unilang 自动汉化"));
    let a = std::fs::read_to_string(pack.join("Texts/001_Mod_A/Texts_English.xml")).unwrap();
    assert!(a.contains("<a.power>能源核心</a.power>"));
    assert!(
        !a.contains("entityname.wrench"),
        "本体已有中文的 key 不进包"
    );
    let b = std::fs::read_to_string(pack.join("Texts/002_Mod_B/Loc_English.xml")).unwrap();
    assert!(
        b.contains("<b.two>二</b.two>") && !b.contains("b.one"),
        "别人汉化过的 b.one 不进包：{b}"
    );
    assert!(
        std::fs::read_to_string(d.path().join("config_player.xml"))
            .unwrap()
            .contains("LocalMods/UnilangAutoCN/filelist.xml")
    );
    // 原 mod 文件一个都没动。
    assert!(
        !d.path()
            .join("LocalMods/A/Texts/ChineseSimplified.xml")
            .exists()
    );

    // 汉化包作为「已发布」记录，mod 状态随之变化；B 全部有译文 → 已发布。
    let st = crate::status(&s).unwrap();
    let b_status = st.iter().find(|m| m.name == "Mod B").unwrap().status;
    assert_eq!(b_status, unilang_core::ModStatus::Published);

    // 再跑一次：不重复加入加载列表，结果一致。
    let r2 = sync(&mut s, &p, &g, &[], &[], &opts(d.path())).unwrap();
    assert!(!r2.install.unwrap().enabled_now);
    assert_eq!(
        std::fs::read_to_string(pack.join("Texts/001_Mod_A/Texts_English.xml")).unwrap(),
        a
    );

    // 卸载：加载列表逐字节恢复。
    assert!(remove(&g, &d.path().join("backups")).unwrap());
    assert_eq!(
        std::fs::read_to_string(d.path().join("config_player.xml")).unwrap(),
        CFG
    );
}

#[test]
fn nothing_to_pack_removes_existing_pack() {
    let d = tempfile::tempdir().unwrap();
    let g = game(d.path());
    let p = Registry::builtin()
        .unwrap()
        .get("barotrauma")
        .unwrap()
        .clone();
    let mut s = Store::open_in_memory().unwrap();
    let r = sync(&mut s, &p, &g, &[], &[], &opts(d.path())).unwrap();
    assert!(
        r.install.is_none() && !r.removed_pack,
        "TM 为空：没有译文可打包，也没有旧包"
    );
    assert!(!g.pack_dir().exists());
}
