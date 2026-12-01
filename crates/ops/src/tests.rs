use super::*;
use unilang_profiles::Registry;

const EN_V1: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<infotexts language="English">
  <a.one>Power &amp; Core</a.one>
  <a.two>Hello [name]</a.two>
  <a.three>Gone soon</a.three>
  <a.four>OK</a.four>
</infotexts>
"#;

const ZH_V1: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<infotexts language="Simplified Chinese" nowhitespace="true">
  <!-- 人工维护 -->
  <a.one>能源 &amp; 核心</a.one>
  <a.three>即将删除</a.three>
  <a.four>OK</a.four>
</infotexts>
"#;

const EN_V2: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<infotexts language="English">
  <a.one>Power &amp; Core v2</a.one>
  <a.two>Hello [name]</a.two>
  <a.four>OK</a.four>
  <a.five>Brand new</a.five>
</infotexts>
"#;

fn setup() -> (tempfile::TempDir, PathBuf, Profile) {
    let dir = tempfile::tempdir().unwrap();
    let m = dir.path().join("MyMod");
    std::fs::create_dir_all(m.join("Content/Texts")).unwrap();
    std::fs::write(m.join("Content/Texts/English.xml"), EN_V1).unwrap();
    std::fs::write(m.join("Content/Texts/ChineseSimplified.xml"), ZH_V1).unwrap();
    let p = Registry::builtin()
        .unwrap()
        .get("barotrauma")
        .unwrap()
        .clone();
    (dir, m, p)
}

#[test]
fn import_then_incremental_reimport() {
    let (_d, m, p) = setup();
    let mut store = Store::open_in_memory().unwrap();

    let r1 = import(&mut store, &p, &m, None).unwrap();
    assert_eq!((r1.added, r1.imported, r1.same_as_source), (4, 2, 1));
    let c = store.counts(r1.mod_id).unwrap();
    assert_eq!((c.translated, c.untranslated), (2, 2));

    // 同样的内容再导入一次：不应产生任何变化。
    let events = store.event_count().unwrap();
    let again = import(&mut store, &p, &m, None).unwrap();
    assert_eq!(
        (again.added, again.changed, again.removed, again.imported),
        (0, 0, 0, 0)
    );
    assert_eq!(store.event_count().unwrap(), events);

    // 原 mod 更新：a.one 改了、a.three 删了、a.five 新增。
    std::fs::write(m.join("Content/Texts/English.xml"), EN_V2).unwrap();
    let r2 = import(&mut store, &p, &m, None).unwrap();
    assert_eq!((r2.added, r2.changed, r2.removed), (1, 1, 1));
    let c = store.counts(r2.mod_id).unwrap();
    assert_eq!(c.needs_review, 1, "a.one 原文变了，旧译文待复核");
    assert_eq!(c.obsolete, 1, "a.three 已废弃");
    assert_eq!(c.untranslated, 3, "a.two、a.four、a.five");
    let st = status(&store).unwrap();
    assert_eq!(st[0].status, ModStatus::HasUpdate);
}

#[test]
fn export_to_out_dir_keeps_mod_untouched_and_is_lossless() {
    let (d, m, p) = setup();
    let mut store = Store::open_in_memory().unwrap();
    let r = import(&mut store, &p, &m, None).unwrap();

    let out = d.path().join("out");
    let files = export(&store, &p, r.mod_id, Some(&out)).unwrap();
    assert_eq!(files.len(), 1);
    let written = std::fs::read_to_string(out.join("Content/Texts/ChineseSimplified.xml")).unwrap();
    assert_eq!(written, ZH_V1, "库里的译文与文件一致时，导出结果逐字节相同");
    assert_eq!(
        std::fs::read_to_string(m.join("Content/Texts/ChineseSimplified.xml")).unwrap(),
        ZH_V1
    );

    // 原地导出：没有变化就不写文件。
    let files = export(&store, &p, r.mod_id, None).unwrap();
    assert!(!files[0].written);
}

#[test]
fn export_creates_target_from_template() {
    let (d, m, p) = setup();
    std::fs::remove_file(m.join("Content/Texts/ChineseSimplified.xml")).unwrap();
    let mut store = Store::open_in_memory().unwrap();
    let r = import(&mut store, &p, &m, None).unwrap();
    // 模拟一次人工翻译。
    let res = &store.resources(r.mod_id).unwrap()[0];
    let unit = store
        .units(res.id)
        .unwrap()
        .into_iter()
        .find(|u| u.key == "a.two")
        .unwrap();
    let st = Status::NEW.apply(Event::HumanEdit).unwrap();
    store
        .put_translation(
            unit.id,
            "zh-Hans",
            Some("你好 [name]"),
            st,
            Some(Origin::Human),
        )
        .unwrap();

    let out = d.path().join("out");
    let files = export(&store, &p, r.mod_id, Some(&out)).unwrap();
    assert!(files[0].created);
    assert!(
        files[0].note.is_some(),
        "Barotrauma 新建文件要提示改 filelist.xml"
    );
    let text = std::fs::read_to_string(out.join("Content/Texts/ChineseSimplified.xml")).unwrap();
    let parsed = unilang_formats::parse(FormatKind::XmlKeyed, &text).unwrap();
    assert_eq!(parsed.entries.len(), 1);
    assert_eq!(parsed.entries[0].value, "你好 [name]");
    assert!(text.contains("language=\"Simplified Chinese\""));
}

#[test]
fn check_reports_missing_and_placeholder() {
    let (_d, m, p) = setup();
    std::fs::write(
        m.join("Content/Texts/ChineseSimplified.xml"),
        ZH_V1.replace("<a.four>OK</a.four>", "<a.two>你好</a.two>"),
    )
    .unwrap();
    let res = check(&p, &m, QaOptions::default()).unwrap();
    let kinds: Vec<_> = res[0]
        .findings
        .iter()
        .map(|f| (f.kind, f.key.as_str()))
        .collect();
    assert!(kinds.contains(&(unilang_qa::Kind::PlaceholderMismatch, "a.two")));
    assert!(kinds.contains(&(unilang_qa::Kind::MissingKey, "a.four")));
}
