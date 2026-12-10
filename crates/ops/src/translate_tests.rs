use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use async_trait::async_trait;
use serde_json::{Value, json};
use unilang_mt::config::Kind;
use unilang_mt::{Batch, Engine, EngineConfig, EngineError, EngineKind, MaskStyle};
use unilang_profiles::{Profile, Registry};
use unilang_store::Store;
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use super::*;
use crate::terms::{Langs, Scope};

const EN: &str = r#"<infotexts language="English">
  <a.one>Power Core</a.one>
  <a.two>Hello [name]</a.two>
  <a.three>Storage Bus online</a.three>
</infotexts>
"#;

type Script = Box<dyn Fn(&str) -> Result<String, EngineError>>;

/// 假机翻：把每段文本交给闭包处理，并记录调用次数。
struct Fake {
    id: String,
    style: MaskStyle,
    f: Script,
    calls: RefCell<usize>,
}

#[async_trait(?Send)]
impl Engine for Fake {
    fn id(&self) -> &str {
        &self.id
    }
    fn kind(&self) -> EngineKind {
        EngineKind::Mt
    }
    fn mask_style(&self) -> MaskStyle {
        self.style
    }
    fn fingerprint(&self) -> String {
        format!("fake:{}", self.id)
    }
    async fn translate(&self, b: &Batch) -> Result<Vec<String>, EngineError> {
        *self.calls.borrow_mut() += 1;
        b.texts.iter().map(|t| (self.f)(t)).collect()
    }
}

fn cfg(id: &str, monthly: Option<u64>) -> EngineConfig {
    EngineConfig {
        id: id.into(),
        kind: Kind::Deepl,
        enabled: true,
        monthly_chars: monthly,
        key: None,
        secret: None,
        base_url: None,
        region: None,
        model: None,
        temperature: None,
        json_mode: None,
        auth_header: None,
        thinking: None,
        system_prompt: None,
        min_interval_ms: None,
        max_batch: None,
    }
}

fn fake(
    id: &str,
    f: impl Fn(&str) -> Result<String, EngineError> + 'static,
) -> (MtEngine, Rc<Fake>) {
    let e = Rc::new(Fake {
        id: id.into(),
        style: MaskStyle::Brackets,
        f: Box::new(f),
        calls: RefCell::new(0),
    });
    (
        MtEngine {
            config: cfg(id, None),
            engine: e.clone(),
        },
        e,
    )
}

/// 「翻译」：已知词表替换，占位符原样保留。
fn dict(t: &str) -> Result<String, EngineError> {
    Ok(t.replace("Power Core", "动力核心")
        .replace("Hello", "你好")
        .replace("Storage Bus", "存储总线")
        .replace(" online", "在线"))
}

fn setup() -> (tempfile::TempDir, Store, Profile, i64) {
    let dir = tempfile::tempdir().unwrap();
    let m: PathBuf = dir.path().join("Mod");
    std::fs::create_dir_all(m.join("Content/Texts")).unwrap();
    std::fs::write(m.join("Content/Texts/English.xml"), EN).unwrap();
    let p = Registry::builtin()
        .unwrap()
        .get("barotrauma")
        .unwrap()
        .clone();
    let mut s = Store::open_in_memory().unwrap();
    let id = crate::import(&mut s, &p, &m, None).unwrap().mod_id;
    (dir, s, p, id)
}

fn texts(s: &Store, mod_id: i64) -> Vec<(String, Option<String>, State, bool)> {
    let r = &s.resources(mod_id).unwrap()[0];
    s.units_with_translation(r.id, &r.target_lang)
        .unwrap()
        .into_iter()
        .map(|u| {
            let t = u.tr.unwrap();
            (u.key, t.text, t.status.state, t.status.doubt)
        })
        .collect()
}

#[test]
fn mt_fills_drafts_and_second_run_is_noop() {
    let (_d, mut s, p, id) = setup();
    let (e, raw) = fake("a", dict);
    let rep = translate(&mut s, &p, id, &[e], &[], &Options::default()).unwrap();
    assert_eq!((rep.considered, rep.mt_filled, rep.failed.len()), (3, 3, 0));
    let t = texts(&s, id);
    assert_eq!(
        t[1].1.as_deref(),
        Some("你好 [name]"),
        "占位符经遮罩后原样还原"
    );
    assert!(t.iter().all(|x| x.2 == State::Draft));
    assert_eq!(*raw.calls.borrow(), 1);

    let (e2, raw2) = fake("a", dict);
    let rep2 = translate(&mut s, &p, id, &[e2], &[], &Options::default()).unwrap();
    assert_eq!(rep2.considered, 0, "草稿不再重复翻译");
    assert_eq!(*raw2.calls.borrow(), 0);
}

#[test]
fn cache_avoids_second_call_for_same_text() {
    let (_d, mut s, p, id) = setup();
    let (e, _) = fake("a", dict);
    translate(&mut s, &p, id, &[e], &[], &Options::default()).unwrap();
    // 把译文清回未翻译，模拟另一个 mod 有同样的原文。
    let r = &s.resources(id).unwrap()[0];
    for u in s.units(r.id).unwrap() {
        s.put_translation(u.id, &r.target_lang, None, unilang_core::Status::NEW, None)
            .unwrap();
    }
    let (e2, raw2) = fake("a", dict);
    let rep = translate(&mut s, &p, id, &[e2], &[], &Options::default()).unwrap();
    assert_eq!((rep.mt_filled, rep.cache_hits), (3, 3));
    assert_eq!(*raw2.calls.borrow(), 0);
}

#[test]
fn quota_error_falls_through_and_is_remembered() {
    let (_d, mut s, p, id) = setup();
    let (a, _) = fake("a", |_| Err(EngineError::Quota("456".into())));
    let (b, _) = fake("b", dict);
    let rep = translate(&mut s, &p, id, &[a, b], &[], &Options::default()).unwrap();
    assert_eq!(rep.mt_filled, 3);
    assert!(
        rep.skipped
            .iter()
            .any(|(e, why)| e == "a" && why.contains("额度"))
    );
    let month = unilang_mt::engines::utc_month_now();
    assert!(s.usage("a", &month).unwrap().exhausted);
    assert_eq!(s.usage("b", &month).unwrap().chars, rep.sent["b"]);
}

#[test]
fn monthly_limit_skips_engine() {
    let (_d, mut s, p, id) = setup();
    let (mut a, raw) = fake("a", dict);
    a.config.monthly_chars = Some(5);
    let (b, _) = fake("b", dict);
    let rep = translate(&mut s, &p, id, &[a, b], &[], &Options::default()).unwrap();
    assert_eq!(*raw.calls.borrow(), 0);
    assert_eq!(rep.mt_filled, 3);
}

#[test]
fn lost_placeholder_is_failure_without_llm() {
    let (_d, mut s, p, id) = setup();
    let (e, _) = fake("a", |t| dict(&t.replace("⟦0⟧", "")));
    let rep = translate(&mut s, &p, id, &[e], &[], &Options::default()).unwrap();
    assert_eq!(rep.mt_filled, 2);
    assert_eq!(rep.failed.len(), 1);
    assert_eq!(rep.failed[0].0, "a.two");
}

#[test]
fn term_violation_marks_doubt_without_llm() {
    let (_d, mut s, p, id) = setup();
    // Sub-term inside "Storage Bus online" (not an exact whole-unit match).
    crate::terms::put(
        &s,
        &Scope::Game("barotrauma".into()),
        &Langs::new("en", "zh-Hans"),
        &unilang_termbase::Term::new("Storage Bus", "储物总线"),
    )
    .unwrap();
    let (e, _) = fake("a", dict);
    let rep = translate(&mut s, &p, id, &[e], &[], &Options::default()).unwrap();
    assert_eq!(rep.doubtful, 1);
    let t = texts(&s, id);
    assert!(t[2].3, "a.three 没用规定译法：标有疑问");
}

#[test]
fn glossary_exact_short_circuits_before_mt_and_llm() {
    let (_d, mut s, p, id) = setup();
    crate::terms::put(
        &s,
        &Scope::Game("barotrauma".into()),
        &Langs::new("en", "zh-Hans"),
        &unilang_termbase::Term::new("Power Core", "能源核心"),
    )
    .unwrap();
    let (e, _) = fake("a", dict);
    let rep = translate(&mut s, &p, id, &[e], &[], &Options::default()).unwrap();
    assert_eq!(rep.glossary_filled, 1);
    assert_eq!(rep.mt_filled, 2);
    let t = texts(&s, id);
    assert_eq!(t[0].1.as_deref(), Some("能源核心"));
    assert_eq!(t[0].2, State::Translated);
    assert!(!t[0].3);
}

#[test]
fn dry_run_and_limit() {
    let (_d, mut s, p, id) = setup();
    let (e, raw) = fake("a", dict);
    let rep = translate(
        &mut s,
        &p,
        id,
        &[e],
        &[],
        &Options {
            dry_run: true,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        (rep.considered, rep.mt_filled, *raw.calls.borrow()),
        (3, 0, 0)
    );
    let (e, _) = fake("a", dict);
    let rep = translate(
        &mut s,
        &p,
        id,
        &[e],
        &[],
        &Options {
            limit: Some(2),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(rep.mt_filled, 2);
}

/// 大模型：用 wiremock 模拟 OpenAI 兼容接口。第一轮故意漏占位符、违反术语，第二轮按 problem 修正。
#[test]
fn llm_refines_with_terms_and_retries_problems() {
    let (_d, mut s, p, id) = setup();
    crate::terms::put(
        &s,
        &Scope::Game("barotrauma".into()),
        &Langs::new("en", "zh-Hans"),
        &unilang_termbase::Term::new("Storage Bus", "储物总线"),
    )
    .unwrap();

    let rt = tokio::runtime::Runtime::new().unwrap();
    let server = rt.block_on(MockServer::start());
    let calls = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Value>::new()));
    let seen = calls.clone();
    rt.block_on(
        Mock::given(wiremock::matchers::method("POST"))
            .respond_with(move |r: &Request| {
                let v: Value = serde_json::from_slice(&r.body).unwrap();
                seen.lock().unwrap().push(v.clone());
                let user: Value =
                    serde_json::from_str(v["messages"][1]["content"].as_str().unwrap()).unwrap();
                let out: Vec<Value> = user["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|it| {
                        let src = it["source"].as_str().unwrap();
                        let has_problem = it.get("problem").is_some();
                        let text = match (src, has_problem) {
                            ("Storage Bus online", false) => "存储总线在线".to_owned(),
                            ("Storage Bus online", true) => "储物总线在线".to_owned(),
                            ("Hello ⟦0⟧", false) => "你好".to_owned(),
                            ("Hello ⟦0⟧", true) => "你好，⟦0⟧".to_owned(),
                            (other, _) => format!("译 {other}"),
                        };
                        json!({"id": it["id"], "text": text})
                    })
                    .collect();
                let content = json!({ "translations": out }).to_string();
                ResponseTemplate::new(200)
                    .set_body_json(json!({"choices": [{"message": {"content": content}}]}))
            })
            .mount(&server),
    );

    let llm = LlmEngine {
        config: EngineConfig {
            kind: Kind::Openai,
            ..cfg("llm", None)
        },
        engine: Rc::new(unilang_mt::llm::OpenAiCompat::new(
            "llm",
            server.uri(),
            "m".into(),
            None,
        )),
    };
    let (mt_e, _) = fake("a", dict);
    let rep = translate(
        &mut s,
        &p,
        id,
        &[mt_e],
        std::slice::from_ref(&llm),
        &Options::default(),
    )
    .unwrap();
    assert_eq!(
        (rep.llm_filled, rep.mt_filled, rep.doubtful),
        (3, 0, 0),
        "{rep:?}"
    );
    let t = texts(&s, id);
    assert_eq!(t[2].1.as_deref(), Some("储物总线在线"));
    assert_eq!(t[1].1.as_deref(), Some("你好，[name]"));

    let reqs = calls.lock().unwrap();
    assert_eq!(reqs.len(), 2, "第一轮 + 针对问题条目的重试");
    let first: Value =
        serde_json::from_str(reqs[0]["messages"][1]["content"].as_str().unwrap()).unwrap();
    assert!(
        first["terms"]
            .as_array()
            .unwrap()
            .iter()
            .any(|pair| pair == &json!(["Storage Bus", "储物总线"])),
        "命中的术语注入 user payload: {first}"
    );
    assert_eq!(
        first["items"][0]["candidates"][0], "动力核心",
        "机翻结果作为候选"
    );
    assert!(
        first["items"][2]["problem"]
            .as_str()
            .unwrap()
            .contains("储物总线"),
        "机翻的术语问题一并告诉模型"
    );
    // 相邻条目：第一条只有后一条，第二条前后都有。
    assert_eq!(first["items"][0]["nearby"].as_array().unwrap().len(), 1);
    assert_eq!(first["items"][0]["nearby"][0], "Hello [name]");
    assert_eq!(first["items"][1]["nearby"].as_array().unwrap().len(), 2);
    let second: Value =
        serde_json::from_str(reqs[1]["messages"][1]["content"].as_str().unwrap()).unwrap();
    let retried = second["items"].as_array().unwrap();
    assert_eq!(
        retried.len(),
        1,
        "a.one 第一轮已按 problem 修正；只重试丢了占位符的那条"
    );
    assert_eq!(retried[0]["source"], "Hello ⟦0⟧");
    assert!(retried[0]["problem"].as_str().unwrap().contains("[name]"));
}

/// 大模型主用出错（401）后，同一批交给备用。
#[test]
fn llm_falls_back_to_next() {
    let (_d, mut s, p, id) = setup();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let bad = rt.block_on(MockServer::start());
    let good = rt.block_on(MockServer::start());
    rt.block_on(
        Mock::given(wiremock::matchers::method("POST"))
            .respond_with(ResponseTemplate::new(401).set_body_string("bad key"))
            .mount(&bad),
    );
    rt.block_on(
        Mock::given(wiremock::matchers::method("POST"))
            .respond_with(|r: &Request| {
                let v: Value = serde_json::from_slice(&r.body).unwrap();
                let user: Value =
                    serde_json::from_str(v["messages"][1]["content"].as_str().unwrap()).unwrap();
                let out: Vec<Value> = user["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|it| json!({"id": it["id"], "text": format!("备 {}", it["source"].as_str().unwrap())}))
                    .collect();
                let content = json!({ "translations": out }).to_string();
                ResponseTemplate::new(200)
                    .set_body_json(json!({"choices": [{"message": {"content": content}}]}))
            })
            .mount(&good),
    );
    let mk = |name: &str, uri: String| LlmEngine {
        config: EngineConfig {
            kind: Kind::Openai,
            ..cfg(name, None)
        },
        engine: Rc::new(unilang_mt::llm::OpenAiCompat::new(
            name,
            uri,
            "m".into(),
            None,
        )),
    };
    let llms = [mk("main", bad.uri()), mk("backup", good.uri())];
    let rep = translate(&mut s, &p, id, &[], &llms, &Options::default()).unwrap();
    assert!(rep.skipped.iter().any(|(e, _)| e == "main"), "{rep:?}");
    assert!(rep.llm_filled > 0, "{rep:?}");
    assert_eq!(rep.sent.get("main"), None);
    assert!(rep.sent.get("backup").is_some_and(|n| *n > 0));
}

/// 大模型整批返回残缺 JSON 时自动对半拆批，拆小后全部成功译出。
#[test]
fn llm_splits_batch_on_bad_json() {
    let (_d, mut s, p, id) = setup();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let srv = rt.block_on(MockServer::start());
    rt.block_on(
        Mock::given(wiremock::matchers::method("POST"))
            .respond_with(|r: &Request| {
                let v: Value = serde_json::from_slice(&r.body).unwrap();
                let user: Value =
                    serde_json::from_str(v["messages"][1]["content"].as_str().unwrap()).unwrap();
                let items = user["items"].as_array().unwrap();
                if items.len() > 1 {
                    // 模拟批量过大时模型截断 JSON
                    return ResponseTemplate::new(200).set_body_json(json!({
                        "choices": [{"message": {"content": "{\"translations\":[{\"id\":\"0\",\"text\":\"截断"}}]
                    }));
                }
                let out: Vec<Value> = items
                    .iter()
                    .map(|it| json!({"id": it["id"], "text": format!("拆批 {}", it["source"].as_str().unwrap())}))
                    .collect();
                let content = json!({ "translations": out }).to_string();
                ResponseTemplate::new(200)
                    .set_body_json(json!({"choices": [{"message": {"content": content}}]}))
            })
            .mount(&srv),
    );
    let llm = LlmEngine {
        config: EngineConfig {
            kind: Kind::Openai,
            ..cfg("split", None)
        },
        engine: Rc::new(unilang_mt::llm::OpenAiCompat::new(
            "split",
            srv.uri(),
            "m".into(),
            None,
        )),
    };
    let rep = translate(&mut s, &p, id, &[], &[llm], &Options::default()).unwrap();
    assert_eq!(rep.llm_filled, 3, "{rep:?}");
    assert!(rep.failed.is_empty(), "{rep:?}");
}

/// 大模型仅对单条触发安全过滤时，自动拆批隔离该条，其余条目正常完成且不停用引擎。
#[test]
fn llm_isolates_refused_item_without_stopping_engine() {
    let (_d, mut s, p, id) = setup();
    let rt = tokio::runtime::Runtime::new().unwrap();
    let srv = rt.block_on(MockServer::start());
    rt.block_on(
        Mock::given(wiremock::matchers::method("POST"))
            .respond_with(|r: &Request| {
                let v: Value = serde_json::from_slice(&r.body).unwrap();
                let user: Value =
                    serde_json::from_str(v["messages"][1]["content"].as_str().unwrap()).unwrap();
                let items = user["items"].as_array().unwrap();
                if items
                    .iter()
                    .any(|it| it["source"].as_str().unwrap_or("").contains("Power Core"))
                {
                    return ResponseTemplate::new(200).set_body_json(json!({
                        "choices": [{"finish_reason": "content_filter", "message": {"content": ""}}]
                    }));
                }
                let out: Vec<Value> = items
                    .iter()
                    .map(|it| json!({"id": it["id"], "text": format!("译 {}", it["source"].as_str().unwrap())}))
                    .collect();
                let content = json!({ "translations": out }).to_string();
                ResponseTemplate::new(200)
                    .set_body_json(json!({"choices": [{"finish_reason": "stop", "message": {"content": content}}]}))
            })
            .mount(&srv),
    );
    let llm = LlmEngine {
        config: EngineConfig {
            kind: Kind::Openai,
            ..cfg("safe", None)
        },
        engine: Rc::new(unilang_mt::llm::OpenAiCompat::new(
            "safe",
            srv.uri(),
            "m".into(),
            None,
        )),
    };
    let rep = translate(&mut s, &p, id, &[], &[llm], &Options::default()).unwrap();
    assert_eq!(rep.llm_filled, 2, "{rep:?}");
    assert_eq!(rep.refused, 1, "{rep:?}");
    assert!(rep.skipped.is_empty(), "安全拒答不应停用整个引擎: {rep:?}");
}

/// 自定义文本保护正则 + 译前/译后替换规则在流水线中端到端生效。
#[test]
fn protect_and_pre_post_replace_rules_work() {
    let re = compile_protect(&["@[a-zA-Z0-9_]+@".into()]).unwrap();
    assert_eq!(re.len(), 1);
    assert!(compile_protect(&["[invalid".into()]).is_err());

    let pre = vec![ReplaceRule {
        pattern: "HP".into(),
        replace: "Health".into(),
        regex: false,
    }];
    let post = vec![ReplaceRule {
        pattern: "　".into(),
        replace: " ".into(),
        regex: false,
    }];
    assert_eq!(apply_rules("Restore HP", &pre), "Restore Health");
    assert_eq!(apply_rules("恢复　生命", &post), "恢复 生命");
}

#[test]
fn only_doubt_retranslates_unlocked_doubt_clears_flag_and_purges_conflicting_tm() {
    let (_d, mut s, p, id) = setup();
    let res = s.resources(id).unwrap();
    let units = s.units(res[0].id).unwrap();
    let u0 = &units[0];
    let u1 = &units[1];

    // u0: translated + doubt=true + unlocked (SHOULD be retranslated and doubt cleared)
    s.put_translation(
        u0.id,
        "zh-Hans",
        Some("旧毒译文"),
        Status {
            state: State::Translated,
            locked: false,
            doubt: true,
            has_text: true,
        },
        Some(Origin::Mt),
    )
    .unwrap();
    // Seed a conflicting low-quality TM row for u0 that must be purged after clean retranslate.
    let nh0 = unilang_tm::norm_hash(&u0.source);
    let norm0 = unilang_tm::normalize(&u0.source);
    s.tm_upsert(&unilang_store::TmNew {
        source_lang: "en",
        target_lang: "zh-Hans",
        source: &u0.source,
        norm: &norm0,
        norm_hash: &nh0,
        target: "旧毒译文",
        game_id: &p.id,
        mod_name: Some("m"),
        key: Some(&u0.key),
        quality: "translated",
        origin: "units-stream",
    })
    .unwrap();

    // u1: translated + doubt=true + locked (MUST NOT be touched)
    s.put_translation(
        u1.id,
        "zh-Hans",
        Some("人工锁定译文"),
        Status {
            state: State::Translated,
            locked: true,
            doubt: true,
            has_text: true,
        },
        Some(Origin::Human),
    )
    .unwrap();

    let mt = vec![MtEngine {
        config: cfg("m1", None),
        engine: Rc::new(Fake {
            id: "m1".into(),
            style: MaskStyle::Brackets,
            f: Box::new(|x| Ok(format!("新译:{x}"))),
            calls: RefCell::new(0),
        }),
    }];
    let opts = Options {
        only_doubt: true,
        ..Default::default()
    };
    let rep = translate(&mut s, &p, id, &mt, &[], &opts).unwrap();
    assert_eq!(rep.considered, 1, "{rep:?}");
    assert_eq!(rep.mt_filled, 1, "{rep:?}");

    let tr0 = s.translation(u0.id, "zh-Hans").unwrap().unwrap();
    assert_eq!(
        tr0.text.as_deref(),
        Some(format!("新译:{}", u0.source).as_str())
    );
    assert!(
        !tr0.status.doubt,
        "doubt should be cleared on clean retranslate"
    );

    let tr1 = s.translation(u1.id, "zh-Hans").unwrap().unwrap();
    assert_eq!(tr1.text.as_deref(), Some("人工锁定译文"));

    // Conflicting old TM row should be purged and replaced with the clean one.
    let hits = s.tm_exact(&nh0, "en", "zh-Hans", &p.id).unwrap();
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(hits[0].target, format!("新译:{}", u0.source));
}

#[test]
fn sanitize_key_strips_kenshi_mod_filename() {
    assert_eq!(
        sanitize_key_for_llm("kenshi", "7:1535793-NPC enjoys more shopping.mod:name"),
        "race:name"
    );
    assert_eq!(
        sanitize_key_for_llm("kenshi", "2:100-DesertWeapons.mod:description"),
        "weapon:description"
    );
    assert_eq!(
        sanitize_key_for_llm("kenshi", "999:42-Foo.mod:text0"),
        "type_999:text0"
    );
    assert_eq!(
        sanitize_key_for_llm("barotrauma", "entityname.bandage"),
        "entityname.bandage"
    );
}

#[test]
fn sanity_check_catches_low_end_model_failures_without_false_positives() {
    // 1. Metadata leak
    assert!(
        sanity_check(
            "@raid Skeleton",
            "NPC enjoys more shopping.mod",
            "en",
            "zh-Hans",
            "NPC enjoys more shopping"
        )
        .is_some()
    );
    assert!(
        sanity_check(
            "@raid Skeleton",
            "NPC enjoys more shopping",
            "en",
            "zh-Hans",
            "NPC enjoys more shopping"
        )
        .is_some()
    );
    // 2. Untranslated English echo
    assert!(
        sanity_check(
            "Heavy Desert Armor",
            "Heavy Desert Armor",
            "en",
            "zh-Hans",
            "TestMod"
        )
        .is_some()
    );
    // Short all-caps / single code token should NOT be flagged
    assert!(sanity_check("HP", "HP", "en", "zh-Hans", "TestMod").is_none());
    // 3. Length explosion & truncation
    assert!(
        sanity_check(
            "@raid Skeleton",
            &"这是一段模型发散输出的超长解释说明文字".repeat(5),
            "en",
            "zh-Hans",
            "TestMod"
        )
        .is_some()
    );
    assert!(sanity_check(&"This is a very long description of a legendary katana forged in the ancient Ashlands. ".repeat(2), "好", "en", "zh-Hans", "TestMod").is_some());
    // 4. Severe repetition
    assert!(
        sanity_check(
            "Hello world",
            "啊啊啊啊啊啊啊啊",
            "en",
            "zh-Hans",
            "TestMod"
        )
        .is_some()
    );
    assert!(
        sanity_check(
            "Hello world",
            "你好你好你好你好你好",
            "en",
            "zh-Hans",
            "TestMod"
        )
        .is_some()
    );
    // Normal valid translations pass cleanly
    assert!(
        sanity_check(
            "@raid Skeleton",
            "袭击骨人",
            "en",
            "zh-Hans",
            "NPC enjoys more shopping"
        )
        .is_none()
    );
    assert!(sanity_check("Wait...", "等等……", "en", "zh-Hans", "TestMod").is_none());
}

#[test]
fn tm_exact_short_circuits_and_emits_progress() {
    let (_d, mut s, p, id) = setup();
    let res = s.resources(id).unwrap();
    let units = s.units(res[0].id).unwrap();
    let u0 = &units[0];
    let nh0 = unilang_tm::norm_hash(&u0.source);
    let norm0 = unilang_tm::normalize(&u0.source);
    s.tm_upsert(&unilang_store::TmNew {
        source_lang: "en",
        target_lang: "zh-Hans",
        source: &u0.source,
        norm: &norm0,
        norm_hash: &nh0,
        target: "记忆精确译文",
        game_id: &p.id,
        mod_name: Some("DemoMod"),
        key: Some(&u0.key),
        quality: "reviewed",
        origin: "human",
    })
    .unwrap();

    let calls = Rc::new(RefCell::new(0usize));
    let calls_ref = calls.clone();
    let mt = vec![MtEngine {
        config: cfg("m1", None),
        engine: Rc::new(Fake {
            id: "m1".into(),
            style: MaskStyle::Brackets,
            f: Box::new(move |x| {
                *calls_ref.borrow_mut() += 1;
                Ok(format!("机翻:{x}"))
            }),
            calls: RefCell::new(0),
        }),
    }];
    let events = Arc::new(std::sync::Mutex::new(Vec::<(usize, usize, String)>::new()));
    let events_ref = events.clone();
    let opts = Options {
        on_progress: Some(ProgressHook(Arc::new(move |done, total, detail| {
            events_ref.lock().unwrap().push((done, total, detail));
        }))),
        ..Default::default()
    };
    let rep = translate(&mut s, &p, id, &mt, &[], &opts).unwrap();
    assert_eq!(rep.tm_filled, 1, "{rep:?}");
    assert_eq!(rep.mt_filled, units.len() - 1, "{rep:?}");
    assert_eq!(*calls.borrow(), units.len() - 1);
    let tr0 = s.translation(u0.id, "zh-Hans").unwrap().unwrap();
    assert_eq!(tr0.text.as_deref(), Some("记忆精确译文"));
    assert_eq!(tr0.origin.as_deref(), Some("tm"));
    let prog = events.lock().unwrap();
    assert!(!prog.is_empty(), "progress hook should fire");
    assert_eq!(prog.last().unwrap().0, units.len());
    assert_eq!(prog.last().unwrap().1, units.len());
}
