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

#[test]
fn existing_target_follows_game_override_rules() {
    let d = tempfile::tempdir().unwrap();
    // A 在前、B 在后（加载顺序）。每个 key 一种形态，互不干扰。
    w(
        d.path(),
        "A/zh.xml",
        "<infotexts language=\"Simplified Chinese\">\
         <k1>甲普通</k1>\
         <Override><k2>甲覆盖</k2><k3>甲覆盖</k3><k6/></Override>\
         <k4>甲普通</k4><k5>甲普通</k5><k7/><k8>甲普通</k8>\
         <Override><k8>甲覆盖</k8></Override><k9/>\
         </infotexts>",
    );
    w(
        d.path(),
        "B/zh.xml",
        "<infotexts language=\"Simplified Chinese\">\
         <Override><k1>乙覆盖</k1><k5/></Override>\
         <k2>乙普通</k2>\
         <Override><k3>乙覆盖</k3><k6>乙覆盖</k6></Override>\
         <k4>乙普通</k4><k7>乙普通</k7>\
         </infotexts>",
    );
    let mk = |name: &str, order: usize| EnabledMod {
        name: name.into(),
        root: d.path().join(name),
        workshop_id: None,
        order,
        core: false,
        texts: vec![unilang_games::TextFile {
            rel: "zh.xml".into(),
            lang: "zh-Hans".into(),
        }],
    };
    let got = existing_target(&[mk("A", 0), mk("B", 1)], "zh-Hans");
    let pick = |k: &str| {
        got.get(k)
            .map(|e| (e.text.as_str(), e.provider.as_str(), e.is_override))
    };
    // 普通在前、Override 在后：游戏显示 Override，不能先到先得。
    assert_eq!(pick("k1"), Some(("乙覆盖", "B", true)));
    // Override 在前、普通在后：仍是 Override（健康路径）。
    assert_eq!(pick("k2"), Some(("甲覆盖", "A", true)));
    // 两个 Override：第一个定义 Override 的包胜出。
    assert_eq!(pick("k3"), Some(("甲覆盖", "A", true)));
    // 两个普通：游戏随机取，这里取第一个（确定性代表）。
    assert_eq!(pick("k4"), Some(("甲普通", "A", false)));
    // 空 Override 胜过非空普通：游戏显示空白，算已覆盖。
    assert_eq!(pick("k5"), Some(("", "B", true)));
    // 空 Override 在前：后面的非空 Override 也顶不掉。
    assert_eq!(pick("k6"), Some(("", "A", true)));
    // 空普通不算覆盖，后面的非空普通可用。
    assert_eq!(pick("k7"), Some(("乙普通", "B", false)));
    // 同一文件内普通在前、Override 在后：Override 胜。
    assert_eq!(pick("k8"), Some(("甲覆盖", "A", true)));
    // 只有空普通：不算覆盖。
    assert_eq!(pick("k9"), None);
}

#[test]
fn late_override_pack_wins_over_vanilla_plain() {
    let d = tempfile::tempdir().unwrap();
    let g = game(d.path());
    // B-CN 改成：b.one 普通中文 + Override 覆盖本体的 wrench + 空 Override 覆盖 a.power。
    w(
        d.path(),
        "LocalMods/B-CN/SimplifiedChinese.xml",
        "<infotexts language=\"Simplified Chinese\">\n  <b.one>一</b.one>\n  <Override>\n    <entityname.wrench>汉化扳手</entityname.wrench>\n    <a.power/>\n  </Override>\n</infotexts>\n",
    );
    let p = Registry::builtin()
        .unwrap()
        .get("barotrauma")
        .unwrap()
        .clone();
    let mut s = Store::open_in_memory().unwrap();
    // 试跑：A 的 wrench 与 a.power 都算已覆盖（提供者是 B-CN，不是本体），只剩 a.hello。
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
    let a = r.mods.iter().find(|m| m.name == "Mod A").unwrap();
    assert_eq!((a.covered, a.missing), (2, 1));
    assert_eq!(a.provider.as_deref(), Some("Mod B 汉化"));

    // 同步：导入库里的是游戏实际显示的「汉化扳手」，不是本体的「扳手」；
    // 空 Override 的 a.power 不导入空译文、也不进汉化包。
    let r = sync(&mut s, &p, &g, &[], &[], &opts(d.path())).unwrap();
    let a = r.mods.iter().find(|m| m.name == "Mod A").unwrap();
    assert_eq!((a.covered, a.packed), (2, 0));
    let a_id = a.mod_id.unwrap();
    let mut texts = std::collections::HashMap::new();
    for res in s.resources(a_id).unwrap() {
        for u in s.units_with_translation(res.id, &res.target_lang).unwrap() {
            texts.insert(u.key, u.tr.and_then(|t| t.text));
        }
    }
    assert_eq!(
        texts.get("entityname.wrench").cloned().flatten().as_deref(),
        Some("汉化扳手")
    );
    assert_eq!(
        texts.get("a.power").cloned().flatten(),
        None,
        "空 Override 不导入空译文"
    );
    assert!(
        !g.pack_dir().join("Texts/001_Mod_A/Texts_English.xml").exists(),
        "A 没有可打包条目时不生成 A 的文本文件"
    );
}
