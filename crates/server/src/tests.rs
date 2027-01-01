use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};

use super::*;

struct T {
    _dir: tempfile::TempDir,
    base: String,
    token: String,
    http: reqwest::Client,
    mod_root: std::path::PathBuf,
}

fn write(p: &Path, s: &str) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, s).unwrap();
}

async fn start() -> T {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let mod_root = dir.path().join("Mod");
    write(
        &mod_root.join("Texts/English.xml"),
        "<infotexts language=\"English\">\n  <a.one>Power Core</a.one>\n  <a.two>Hello [name]</a.two>\n</infotexts>\n",
    );
    let cfg = ServeConfig {
        host: "127.0.0.1".into(),
        port: 0,
        db: data.join("t.db"),
        engines: data.join("engines.toml"),
        data_dir: data,
        profiles: None,
        scheduler: false,
        password: None,
        idle_exit_min: None,
        register_ecosystem: false,
    };
    let (tx, rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move { serve(cfg, Some(tx)).await.unwrap() });
    let (addr, token) = rx.await.unwrap();
    T {
        _dir: dir,
        base: format!("http://{addr}"),
        token,
        http: reqwest::Client::new(),
        mod_root,
    }
}

impl T {
    async fn get(&self, path: &str) -> (u16, Value) {
        let r = self
            .http
            .get(format!("{}{path}", self.base))
            .bearer_auth(&self.token)
            .send()
            .await
            .unwrap();
        (r.status().as_u16(), r.json().await.unwrap_or(Value::Null))
    }
    async fn send(&self, method: reqwest::Method, path: &str, body: Value) -> (u16, Value) {
        let r = self
            .http
            .request(method, format!("{}{path}", self.base))
            .bearer_auth(&self.token)
            .json(&body)
            .send()
            .await
            .unwrap();
        (r.status().as_u16(), r.json().await.unwrap_or(Value::Null))
    }
    async fn wait_job(&self, id: u64) -> Value {
        for _ in 0..200 {
            let (_, j) = self.get(&format!("/api/jobs/{id}")).await;
            if j["state"] == "done" || j["state"] == "failed" {
                return j;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
        panic!("任务 {id} 没有结束");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn security_boundary() {
    let t = start().await;
    // 健康检查不要令牌。
    let r = t
        .http
        .get(format!("{}/api/health", t.base))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    // 其他接口没有令牌 → 401；令牌错 → 401。
    assert_eq!(
        t.http
            .get(format!("{}/api/overview", t.base))
            .send()
            .await
            .unwrap()
            .status(),
        401
    );
    let bad = t
        .http
        .get(format!("{}/api/overview", t.base))
        .bearer_auth("x".repeat(64))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), 401);
    // Host 头不是本机 → 403（防 DNS 重绑定）。
    let rebind = t
        .http
        .get(format!("{}/api/health", t.base))
        .header("Host", "evil.example:47821")
        .send()
        .await
        .unwrap();
    assert_eq!(rebind.status(), 403);
    // 跨站 Origin → 403，即使带了令牌。
    let cross = t
        .http
        .get(format!("{}/api/overview", t.base))
        .bearer_auth(&t.token)
        .header("Origin", "https://evil.example")
        .send()
        .await
        .unwrap();
    assert_eq!(cross.status(), 403);
    // 令牌只发给同源页面。
    assert_eq!(
        t.http
            .get(format!("{}/api/session", t.base))
            .send()
            .await
            .unwrap()
            .status(),
        403
    );
    let s: Value = t
        .http
        .get(format!("{}/api/session", t.base))
        .header("Sec-Fetch-Site", "same-origin")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(s["token"], t.token);
    // 首页带安全头。
    let page = t.http.get(format!("{}/", t.base)).send().await.unwrap();
    assert!(page.headers().get("content-security-policy").is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn import_browse_edit_and_terms() {
    let t = start().await;
    let (code, job) = t
        .send(reqwest::Method::POST, "/api/jobs", json!({ "kind": "import", "game": "barotrauma", "root": t.mod_root.display().to_string() }))
        .await;
    assert_eq!(code, 200, "{job}");
    let done = t.wait_job(job["id"].as_u64().unwrap()).await;
    assert_eq!(done["state"], "done", "{done}");

    let (_, ov) = t.get("/api/overview").await;
    assert_eq!(ov["mods"].as_array().unwrap().len(), 1);
    let mod_id = ov["mods"][0]["id"].as_i64().unwrap();
    assert_eq!(ov["mods"][0]["status"], "new");

    let (_, page) = t
        .get(&format!(
            "/api/mods/{mod_id}/units?state=untranslated&limit=10"
        ))
        .await;
    assert_eq!(page["total"], 2);
    let uid = page["items"][1]["id"].as_i64().unwrap();
    let (_, q) = t.get(&format!("/api/mods/{mod_id}/units?q=hello")).await;
    assert_eq!(q["total"], 1);
    let (code, _) = t.get(&format!("/api/mods/{mod_id}/units?state=nope")).await;
    assert_eq!(code, 400);

    // 改译文：丢了占位符照样保存，但返回问题。
    let (code, e) = t
        .send(
            reqwest::Method::PUT,
            &format!("/api/units/{uid}"),
            json!({ "text": "你好" }),
        )
        .await;
    assert_eq!(code, 200, "{e}");
    assert_eq!(e["unit"]["state"], "translated");
    assert_eq!(e["unit"]["locked"], true);
    assert_eq!(e["qa"][0]["kind"], "placeholder");
    let (_, e) = t
        .send(
            reqwest::Method::PUT,
            &format!("/api/units/{uid}"),
            json!({ "text": "你好 [name]" }),
        )
        .await;
    assert!(e["qa"].as_array().unwrap().is_empty());
    let (code, _) = t
        .send(
            reqwest::Method::POST,
            &format!("/api/units/{uid}/finalize"),
            json!({}),
        )
        .await;
    assert_eq!(code, 400, "没校对不能定稿");
    let (_, r) = t
        .send(
            reqwest::Method::POST,
            &format!("/api/units/{uid}/review"),
            json!({}),
        )
        .await;
    assert_eq!(r["unit"]["state"], "reviewed");

    // 术语：加一条后，详情里能看到命中。
    let (code, _) = t
        .send(reqwest::Method::POST, "/api/terms", json!({ "scope": "game:barotrauma", "source": "Power Core", "target": "能源核心", "forbidden": ["动力核心"] }))
        .await;
    assert_eq!(code, 200);
    let other = page["items"][0]["id"].as_i64().unwrap();
    let (_, d) = t.get(&format!("/api/units/{other}")).await;
    assert_eq!(d["terms"][0]["target"], "能源核心");
    assert_eq!(d["history"].as_array().unwrap()[0]["kind"], "unit_added");
    let (_, list) = t.get("/api/terms?scope=game:barotrauma").await;
    assert_eq!(list["items"].as_array().unwrap().len(), 1);
    let (code, _) = t.get("/api/terms?scope=bad").await;
    assert_eq!(code, 400);

    // 状态与设置。
    let (_, ov) = t.get("/api/overview").await;
    assert_eq!(ov["mods"][0]["percent"], 50.0);
    let chars = ov["mods"][0]["chars"].as_u64().unwrap();
    let todo = ov["mods"][0]["chars_todo"].as_u64().unwrap();
    assert!(chars > 0 && todo > 0 && todo < chars, "{chars} {todo}");
    // 建议：没有引擎；术语库已有一条，所以不提示导入官译。
    let (_, adv) = t.get("/api/advice").await;
    let ids: Vec<&str> = adv["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&"engines"), "{ids:?}");
    assert!(!ids.iter().any(|i| i.starts_with("terms:")), "{ids:?}");
    let (code, s) = t
        .send(
            reqwest::Method::PUT,
            "/api/settings",
            json!({ "maintain_every_min": 0, "remote": false, "auto_play": [] }),
        )
        .await;
    assert_eq!((code, s["maintain_every_min"].as_u64()), (200, Some(0)));
    // 个人模式排除列表：单独接口管理，保存普通设置时不会被清掉。
    let (code, ex) = t
        .send(
            reqwest::Method::PUT,
            "/api/games/barotrauma/exclude",
            json!({ "root": "C:\\Mods\\A", "exclude": true }),
        )
        .await;
    assert_eq!(
        (code, ex["exclude"][0].as_str()),
        (200, Some("C:\\Mods\\A"))
    );
    let (_, s) = t
        .send(
            reqwest::Method::PUT,
            "/api/settings",
            json!({ "maintain_every_min": 0, "remote": false, "auto_play": [] }),
        )
        .await;
    assert_eq!(s["play_exclude"]["barotrauma"][0], "C:\\Mods\\A");
    let (_, ex) = t
        .send(
            reqwest::Method::PUT,
            "/api/games/barotrauma/exclude",
            json!({ "root": "c:\\mods\\a", "exclude": false }),
        )
        .await;
    assert!(ex["exclude"].as_array().unwrap().is_empty());
    let (code, _) = t
        .send(
            reqwest::Method::PUT,
            "/api/settings",
            json!({ "maintain_every_min": 5, "auto_play": ["kenshi"] }),
        )
        .await;
    assert_eq!(code, 400);
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_job_reports_error_and_events_stream() {
    let t = start().await;
    let mut es = t
        .http
        .get(format!("{}/api/events?token={}", t.base, t.token))
        .send()
        .await
        .unwrap();
    assert_eq!(es.status(), 200);
    let (_, job) = t
        .send(
            reqwest::Method::POST,
            "/api/jobs",
            json!({ "kind": "translate", "mod_id": 999 }),
        )
        .await;
    let done = t.wait_job(job["id"].as_u64().unwrap()).await;
    assert_eq!(done["state"], "failed");
    assert!(done["summary"].as_str().unwrap().contains("999"));
    // 事件流至少推送了这个任务的状态变化。
    let mut got = String::new();
    while !got.contains("\"failed\"") {
        let chunk = tokio::time::timeout(Duration::from_secs(5), es.chunk())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        got.push_str(&String::from_utf8_lossy(&chunk));
    }
    assert!(got.contains("\"type\":\"job\""));
    // 未知游戏在提交时就拒绝。
    let (code, _) = t
        .send(
            reqwest::Method::POST,
            "/api/jobs",
            json!({ "kind": "play_sync", "game": "nope" }),
        )
        .await;
    assert_eq!(code, 400);
}

#[tokio::test(flavor = "multi_thread")]
async fn serves_embedded_ui_with_security_headers() {
    let t = start().await;
    let page = t.http.get(format!("{}/", t.base)).send().await.unwrap();
    assert_eq!(page.status(), 200);
    assert_eq!(page.headers()["cache-control"], "no-store");
    assert!(
        page.headers()["content-security-policy"]
            .to_str()
            .unwrap()
            .contains("frame-ancestors 'none'")
    );
    let html = page.text().await.unwrap();
    let js = html
        .split("src=\"")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap()
        .to_owned();
    assert!(js.starts_with("/assets/") && js.ends_with(".js"), "{js}");
    let r = t.http.get(format!("{}{js}", t.base)).send().await.unwrap();
    assert_eq!(r.status(), 200);
    assert!(
        r.headers()["content-type"]
            .to_str()
            .unwrap()
            .contains("javascript")
    );
    assert!(
        r.headers()["cache-control"]
            .to_str()
            .unwrap()
            .contains("immutable")
    );
    assert_eq!(
        t.http
            .get(format!("{}/assets/nope.js", t.base))
            .send()
            .await
            .unwrap()
            .status(),
        404
    );
}

/// 界面里管理引擎：新增、改、排序、删除；不需要密钥的本地大模型不碰钥匙串。
#[tokio::test(flavor = "multi_thread")]
async fn engines_crud_from_ui() {
    let t = start().await;
    let (_, list) = t.get("/api/engines").await;
    assert_eq!(
        (
            list["configured"].as_bool(),
            list["items"].as_array().unwrap().len()
        ),
        (Some(false), 0)
    );

    for id in ["local", "local2"] {
        let (code, r) = t
            .send(
                reqwest::Method::PUT,
                &format!("/api/engines/{id}"),
                json!({ "kind": "openai", "base_url": "http://127.0.0.1:9/v1", "model": "m" }),
            )
            .await;
        assert_eq!(code, 200, "{r}");
    }
    let (code, _) = t
        .send(
            reqwest::Method::PUT,
            "/api/engines/local",
            json!({ "enabled": false, "limit_set": true, "monthly_chars": 1000 }),
        )
        .await;
    assert_eq!(code, 200);
    let (code, _) = t
        .send(
            reqwest::Method::POST,
            "/api/engines/order",
            json!({ "ids": ["local2", "local"] }),
        )
        .await;
    assert_eq!(code, 200);
    let (_, list) = t.get("/api/engines").await;
    let items = list["items"].as_array().unwrap();
    assert_eq!(items[0]["id"], "local2");
    assert_eq!(
        (items[1]["enabled"].as_bool(), items[1]["limit"].as_u64()),
        (Some(false), Some(1000))
    );
    assert_eq!(items[1]["kind"], "openai");

    // 连不上的地址：试一句返回失败原因，列表里记住。
    let (code, r) = t
        .send(
            reqwest::Method::POST,
            "/api/engines/test",
            json!({ "id": "local2", "text": "Hello" }),
        )
        .await;
    assert_eq!((code, r["ok"].as_bool()), (200, Some(false)), "{r}");
    assert_eq!(r["error"]["code"], "network");
    let (_, list) = t.get("/api/engines").await;
    assert_eq!(list["items"][0]["error"]["label"], "连不上");

    let (code, _) = t
        .send(
            reqwest::Method::PUT,
            "/api/engines/bad%20id",
            json!({ "kind": "deepl" }),
        )
        .await;
    assert_eq!(code, 400);
    let (code, _) = t
        .send(reqwest::Method::DELETE, "/api/engines/local", json!({}))
        .await;
    assert_eq!(code, 200);
    let (code, _) = t
        .send(reqwest::Method::DELETE, "/api/engines/local", json!({}))
        .await;
    assert_eq!(code, 404);
}

/// 多版本：导入别人的译文、作为列和对照对象、设为当前再撤销。
#[tokio::test(flavor = "multi_thread")]
async fn versions_flow() {
    let t = start().await;
    let (_, job) = t
        .send(reqwest::Method::POST, "/api/jobs", json!({ "kind": "import", "game": "barotrauma", "root": t.mod_root.display().to_string() }))
        .await;
    t.wait_job(job["id"].as_u64().unwrap()).await;
    let (_, ov) = t.get("/api/overview").await;
    let m = ov["mods"][0]["id"].as_i64().unwrap();

    let other = t.mod_root.parent().unwrap().join("Other/zh.xml");
    write(
        &other,
        "<infotexts language=\"Simplified Chinese\"><a.one>能源核心</a.one></infotexts>",
    );
    let path = other.parent().unwrap().display().to_string();
    let (code, p) = t
        .send(
            reqwest::Method::POST,
            &format!("/api/mods/{m}/versions/preview"),
            json!({ "path": path }),
        )
        .await;
    assert_eq!(
        (code, p["matched"].as_u64(), p["name"].as_str()),
        (200, Some(1), Some("Other")),
        "{p}"
    );
    let (code, r) = t
        .send(
            reqwest::Method::POST,
            &format!("/api/mods/{m}/versions"),
            json!({ "path": path, "name": "小王版" }),
        )
        .await;
    assert_eq!(code, 200, "{r}");
    let vref = r["ref"].as_str().unwrap().to_owned();

    let (_, l) = t.get(&format!("/api/mods/{m}/versions")).await;
    assert_eq!(l["items"][0]["name"], "小王版");
    let (_, page) = t
        .get(&format!(
            "/api/mods/{m}/units?limit=10&cols={vref}&cmp={vref}"
        ))
        .await;
    let one = page["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|u| u["key"] == "a.one")
        .unwrap();
    assert_eq!(one["extra"][&vref], "能源核心");
    assert_eq!(one["baseline"], "能源核心", "对照对象换成了小王版");
    let (_, c) = t.get(&format!("/api/mods/{m}/compare?cmp={vref}")).await;
    assert_eq!(c["baseline_only"], 1);
    let (code, _) = t.get(&format!("/api/mods/{m}/units?cmp=v:999")).await;
    assert_eq!(code, 400);

    let (code, a) = t
        .send(
            reqwest::Method::POST,
            &format!("/api/mods/{m}/versions/activate"),
            json!({ "ref": vref }),
        )
        .await;
    assert_eq!((code, a["changed"].as_u64()), (200, Some(1)), "{a}");
    let (code, u) = t
        .send(
            reqwest::Method::POST,
            &format!("/api/undo/{}", a["batch"]),
            json!({}),
        )
        .await;
    assert_eq!((code, u["restored"].as_u64()), (200, Some(1)), "{u}");

    let vid = vref.trim_start_matches("v:");
    let (code, _) = t
        .send(
            reqwest::Method::PUT,
            &format!("/api/mods/{m}/versions/{vid}"),
            json!({ "name": "" }),
        )
        .await;
    assert_eq!(code, 400);
    let (code, _) = t
        .send(
            reqwest::Method::DELETE,
            &format!("/api/mods/{m}/versions/{vid}"),
            json!({}),
        )
        .await;
    assert_eq!(code, 200);
}

/// 本地检测、/models 探测、单/批量测活，以及带 `{0}` / `<color>` 占位符的试翻校验。
#[tokio::test(flavor = "multi_thread")]
async fn engines_probe_ping_and_placeholder_test() {
    use axum::{
        Json, Router,
        routing::{get, post},
    };

    let mock_app = Router::new()
        .route(
            "/v1/models",
            get(|| async {
                Json(json!({
                    "data": [
                        {"id": "deepseek-chat", "owned_by": "deepseek"},
                        {"id": "deepseek-reasoner", "owned_by": "deepseek"},
                        {"id": "BAAI/bge-m3", "owned_by": "baai"}
                    ]
                }))
            }),
        )
        .route(
            "/v1/chat/completions",
            post(|Json(body): Json<serde_json::Value>| async move {
                let model = body["model"].as_str().unwrap_or("");
                if model == "forbidden-model" {
                    return (
                        axum::http::StatusCode::UNAUTHORIZED,
                        Json(json!({"error": {"message": "no permission"}})),
                    );
                }
                let user_msg = body["messages"]
                    .as_array()
                    .and_then(|a| a.last())
                    .and_then(|m| m["content"].as_str())
                    .unwrap_or("");
                let reply = if user_msg.contains("⟦0⟧") {
                    // 试翻校验：完整保留 ⟦0⟧ ⟦1⟧ ⟦2⟧
                    "{\"translations\":[{\"id\":\"0\",\"text\":\"对反应堆外壳造成 ⟦0⟧⟦1⟧⟦2⟧ 点伤害。\"}]}"
                } else {
                    "OK"
                };
                (
                    axum::http::StatusCode::OK,
                    Json(json!({"choices": [{"message": {"role": "assistant", "content": reply}}]})),
                )
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let mock_addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, mock_app).await;
    });
    let base_raw = format!("http://{mock_addr}/chat/completions");
    let base_v1 = format!("http://{mock_addr}/v1");

    let t = start().await;
    let (code, local) = t.get("/api/engines/local-status").await;
    assert_eq!(code, 200);
    assert!(local["ollama"].is_boolean());
    assert!(local["lmstudio"].is_boolean());

    // 探测 /models：自动剥离 /chat/completions 并补探 /v1，过滤 bge-m3，标出 deepseek-reasoner
    let (code, probed) = t
        .send(
            reqwest::Method::POST,
            "/api/engines/models",
            json!({ "base_url": base_raw }),
        )
        .await;
    assert_eq!(
        (code, probed["ok"].as_bool()),
        (200, Some(true)),
        "{probed}"
    );
    assert_eq!(probed["resolved_base_url"], base_v1);
    assert_eq!(probed["filtered_out"], 1);
    let models = probed["models"].as_array().unwrap();
    assert_eq!(models.len(), 2);
    assert_eq!(models[1]["id"], "deepseek-reasoner");
    assert_eq!(models[1]["reasoning"], true);

    // 批量测活：验证真实权限与延迟 ms
    let (code, pinged) = t
        .send(
            reqwest::Method::POST,
            "/api/engines/ping",
            json!({ "base_url": format!("http://{mock_addr}"), "models": ["deepseek-chat", "forbidden-model"] }),
        )
        .await;
    assert_eq!(
        (code, pinged["ok"].as_bool()),
        (200, Some(true)),
        "{pinged}"
    );
    let results = pinged["results"].as_array().unwrap();
    assert_eq!(results[0]["ok"], true);
    assert!(results[0]["ms"].is_u64());
    assert_eq!(results[1]["ok"], false);
    assert_eq!(results[1]["error"]["code"], "auth");
    assert!(
        results[1]["error"]["advice"]
            .as_str()
            .unwrap()
            .contains("401")
    );

    // 试翻校验：带 {0} / <color> 占位符
    let (code, tested) = t
        .send(
            reqwest::Method::POST,
            "/api/engines/test",
            json!({
                "id": "mock-llm",
                "kind": "openai",
                "base_url": base_raw,
                "model": "deepseek-chat",
                "text": "Deals <color=#ff5555>{0}</color> damage to the reactor hull."
            }),
        )
        .await;
    assert_eq!(
        (code, tested["ok"].as_bool()),
        (200, Some(true)),
        "{tested}"
    );
    assert_eq!(tested["placeholders_checked"], 3);
    assert_eq!(tested["placeholders_ok"], true);
    assert_eq!(
        tested["text"],
        "对反应堆外壳造成 <color=#ff5555>{0}</color> 点伤害。"
    );
}

#[tokio::test]
async fn phase1_to_4_api_endpoints_work() {
    let t = start().await;
    let mdir = t._dir.path().join("ModQa");
    std::fs::create_dir_all(mdir.join("Texts")).unwrap();
    std::fs::write(
        mdir.join("Texts/English.xml"),
        "<infotexts language=\"English\">\n  <a.k>Damage: </a.k>\n  <b.k>Power Core</b.k>\n</infotexts>\n",
    )
    .unwrap();
    std::fs::write(
        mdir.join("Texts/ChineseSimplified.xml"),
        "<infotexts language=\"Simplified Chinese\">\n  <a.k>伤\u{200B}害：</a.k>\n  <b.k>能源核心</b.k>\n</infotexts>\n",
    )
    .unwrap();

    let (code, job) = t
        .send(
            reqwest::Method::POST,
            "/api/jobs",
            json!({ "kind": "import", "game": "barotrauma", "root": mdir.to_string_lossy() }),
        )
        .await;
    assert_eq!(code, 200, "{job}");
    let done = t.wait_job(job["id"].as_u64().unwrap()).await;
    assert_eq!(done["state"], "done", "{done}");

    let (_, ov) = t.get("/api/overview").await;
    let mod_id = ov["mods"][0]["id"].as_i64().unwrap();

    // 1) lint-summary 检出零宽字符与尾部空格缺失
    let (code, sum) = t.get(&format!("/api/mods/{mod_id}/lint-summary")).await;
    assert_eq!(code, 200, "{sum}");
    assert_eq!(sum["total"], 1, "{sum}");

    // 2) autofix 一键修整 + 撤销验证
    let (code, fix) = t
        .send(
            reqwest::Method::POST,
            &format!("/api/mods/{mod_id}/bulk"),
            json!({ "action": "autofix", "query": { "lint": true } }),
        )
        .await;
    assert_eq!((code, fix["done"].as_u64()), (200, Some(1)), "{fix}");
    let (_, sum2) = t.get(&format!("/api/mods/{mod_id}/lint-summary")).await;
    assert_eq!(sum2["total"], 0, "自动修整后告警应清零: {sum2}");

    // 3) 语料库反查
    let (code, conc) = t
        .get(&format!("/api/concordance?q=Power&mod_id={mod_id}"))
        .await;
    assert_eq!(code, 200, "{conc}");
    assert_eq!(conc["items"][0]["target"], "能源核心");
    assert_eq!(conc["items"][0]["origin"], "current_mod");

    // 4) 术语表多格式导入 + 导出
    let (code, imp) = t
        .send(
            reqwest::Method::POST,
            "/api/terms/import",
            json!({
                "scope": "global",
                "text": "原文\t译文\nHusk\t画皮\n"
            }),
        )
        .await;
    assert_eq!((code, imp["imported"].as_u64()), (200, Some(1)), "{imp}");
    let (code, exp) = t.get("/api/terms/export?scope=global").await;
    assert_eq!((code, exp["count"].as_u64()), (200, Some(1)), "{exp}");
    assert!(exp["csv"].as_str().unwrap().contains("画皮"));

    // 5) 设置页非法保护正则会被拒绝并返回 400
    let (code, bad_cfg) = t
        .send(
            reqwest::Method::PUT,
            "/api/settings",
            json!({
                "maintain_every_min": 30,
                "remote": true,
                "auto_play": [],
                "protect_patterns": ["[unclosed"]
            }),
        )
        .await;
    assert_eq!(code, 400, "{bad_cfg}");
    assert_eq!(bad_cfg["code"], "VALIDATION", "{bad_cfg}");
    assert_eq!(bad_cfg["retryable"], false, "{bad_cfg}");

    // 6) 系统诊断包（脱敏）与手动数据库快照备份
    let (code, diag) = t.get("/api/system/diagnostics").await;
    assert_eq!(code, 200, "{diag}");
    assert!(diag["database"]["schema_version"].as_i64().unwrap() >= 1);
    assert_eq!(diag["database"]["mods"].as_i64(), Some(1));

    let (code, bak) = t
        .send(reqwest::Method::POST, "/api/system/backup", json!({}))
        .await;
    assert_eq!(code, 200, "{bak}");
    assert!(bak["name"].as_str().unwrap().starts_with("unilang-manual-"));
    assert!(bak["size_bytes"].as_u64().unwrap() > 0);
}

#[tokio::test]
async fn auth_per_ip_ratelimit_and_per_device_sessions() {
    use sha2::{Digest, Sha256};

    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    let hash = format!("sha256:{}", hex::encode(Sha256::digest(b"my-pass")));
    let cfg = ServeConfig {
        host: "127.0.0.1".into(),
        port: 0,
        db: data.join("t.db"),
        engines: data.join("engines.toml"),
        data_dir: data,
        profiles: None,
        scheduler: false,
        password: Some(hash),
        idle_exit_min: None,
        register_ecosystem: false,
    };
    let (tx, rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move { serve(cfg, Some(tx)).await.unwrap() });
    let (addr, _token) = rx.await.unwrap();
    let base = format!("http://{addr}");
    let http = reqwest::Client::new();

    // 未登录访问 /api/overview 必须 401
    let r = http
        .get(format!("{base}/api/overview"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 401);

    // 攻击者 IP 连续错 10 次触发 429
    for _ in 0..10 {
        let r = http
            .post(format!("{base}/api/auth/login"))
            .header("x-forwarded-for", "198.51.100.9")
            .json(&json!({ "password": "wrong" }))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status().as_u16(), 401);
    }
    let blocked = http
        .post(format!("{base}/api/auth/login"))
        .header("x-forwarded-for", "198.51.100.9")
        .json(&json!({ "password": "my-pass" }))
        .send()
        .await
        .unwrap();
    assert_eq!(blocked.status().as_u16(), 429);

    // 正常用户 IP（不同 IP）不受影响，两台设备分别登录拿各自独立 Cookie
    let login_dev = |ip: &'static str| {
        let http = http.clone();
        let base = base.clone();
        async move {
            let r = http
                .post(format!("{base}/api/auth/login"))
                .header("x-forwarded-for", ip)
                .json(&json!({ "password": "my-pass" }))
                .send()
                .await
                .unwrap();
            assert_eq!(r.status().as_u16(), 200);
            r.headers()
                .get("set-cookie")
                .unwrap()
                .to_str()
                .unwrap()
                .split(';')
                .next()
                .unwrap()
                .to_owned()
        }
    };
    let c1 = login_dev("203.0.113.1").await;
    let c2 = login_dev("203.0.113.2").await;
    assert_ne!(c1, c2);

    // 两台设备均可访问 /api/overview
    assert_eq!(
        http.get(format!("{base}/api/overview"))
            .header("cookie", &c1)
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        200
    );
    assert_eq!(
        http.get(format!("{base}/api/overview"))
            .header("cookie", &c2)
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        200
    );

    // 设备 1 登出后，服务端立刻吊销 c1，但 c2 仍然有效
    http.post(format!("{base}/api/auth/logout"))
        .header("cookie", &c1)
        .send()
        .await
        .unwrap();
    assert_eq!(
        http.get(format!("{base}/api/overview"))
            .header("cookie", &c1)
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        401
    );
    assert_eq!(
        http.get(format!("{base}/api/overview"))
            .header("cookie", &c2)
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        200
    );

    // logout-all 吊销剩余全部设备
    let r = http
        .post(format!("{base}/api/auth/logout-all"))
        .header("cookie", &c2)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status().as_u16(), 200);
    assert_eq!(
        http.get(format!("{base}/api/overview"))
            .header("cookie", &c2)
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        401
    );
}

#[tokio::test]
async fn local_client_bidirectional_cloud_sync() {
    // 1) 启动远端中转服务端（启用密码）
    let rdir = tempfile::tempdir().unwrap();
    let rdata = rdir.path().join("data");
    std::fs::create_dir_all(&rdata).unwrap();
    let rcfg = ServeConfig {
        host: "127.0.0.1".into(),
        port: 0,
        db: rdata.join("remote.db"),
        engines: rdata.join("engines.toml"),
        data_dir: rdata,
        profiles: None,
        scheduler: false,
        password: Some("sync-secret".into()),
        idle_exit_min: None,
        register_ecosystem: false,
    };
    let (rtx, rrx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move { serve(rcfg, Some(rtx)).await.unwrap() });
    let (raddr, rtoken) = rrx.await.unwrap();
    let rbase = format!("http://{raddr}");

    // 2) 启动本地客户端并导入一个 Mod + 修改 1 条译文 + 添加 1 条术语
    let local = start().await;
    let (_, job) = local
        .send(
            reqwest::Method::POST,
            "/api/jobs",
            json!({ "kind": "import", "game": "barotrauma", "root": local.mod_root }),
        )
        .await;
    let jid = job["id"].as_i64().unwrap();
    for _ in 0..50 {
        let (_, j) = local.get(&format!("/api/jobs/{jid}")).await;
        if j["state"] == "done" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let (_, units) = local.get("/api/mods/1/units?limit=10").await;
    let uid = units["items"][0]["id"].as_i64().unwrap();
    let (code, _) = local
        .send(
            reqwest::Method::PUT,
            &format!("/api/units/{uid}"),
            json!({ "text": "本地译文核心" }),
        )
        .await;
    assert_eq!(code, 200);
    let (code, _) = local
        .send(
            reqwest::Method::POST,
            "/api/terms",
            json!({ "scope": "global", "source": "Power Core", "target": "能源核心", "forbidden": [] }),
        )
        .await;
    assert_eq!(code, 200);

    // 3) 本地客户端登录远端并同步
    let (code, st) = local.get("/api/sync/status").await;
    assert_eq!(code, 200);
    assert_eq!(st["logged_in"], false);

    let (code, _) = local
        .send(
            reqwest::Method::POST,
            "/api/sync/login",
            json!({ "server_url": rbase, "password": "sync-secret" }),
        )
        .await;
    assert_eq!(code, 200);

    let (code, res) = local
        .send(reqwest::Method::POST, "/api/sync/now", json!({}))
        .await;
    assert_eq!(code, 200, "{res}");
    assert!(res["pushed_units"].as_u64().unwrap() >= 1, "{res}");
    assert_eq!(res["pushed_terms"].as_u64(), Some(1), "{res}");

    // 4) 模拟手机 PWA 在远端中转服务端修改该条译文
    tokio::time::sleep(Duration::from_secs(1)).await;
    let r_units: Value = local
        .http
        .get(format!("{rbase}/api/mods/1/units?limit=10"))
        .bearer_auth(&rtoken)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let r_uid = r_units["items"][0]["id"].as_i64().unwrap();
    assert_eq!(r_units["items"][0]["text"], "本地译文核心");
    let edit_r = local
        .http
        .put(format!("{rbase}/api/units/{r_uid}"))
        .bearer_auth(&rtoken)
        .json(&json!({ "text": "手机端修改后的译文" }))
        .send()
        .await
        .unwrap();
    assert_eq!(edit_r.status().as_u16(), 200);

    // 5) 本地客户端再次点击同步，拉回手机端的修改
    let (code, res2) = local
        .send(reqwest::Method::POST, "/api/sync/now", json!({}))
        .await;
    assert_eq!(code, 200, "{res2}");
    assert_eq!(res2["pulled_units"].as_u64(), Some(1), "{res2}");

    let (_, units_after) = local.get("/api/mods/1/units?limit=10").await;
    assert_eq!(units_after["items"][0]["text"], "手机端修改后的译文");

    // 6) 退出同步后本地数据依然完好
    let (code, _) = local
        .send(reqwest::Method::POST, "/api/sync/logout", json!({}))
        .await;
    assert_eq!(code, 200);
    let (_, st2) = local.get("/api/sync/status").await;
    assert_eq!(st2["logged_in"], false);
}

#[tokio::test]
async fn units_translate_v1_ssot_preserves_human_edits() {
    let t = start().await;

    // 1) 外部管理器通过条目流模式提交 2 条 Kenshi 条目（含 1 条自带译文）
    let (code, res) = t
        .send(
            reqwest::Method::POST,
            "/api/v1/units/translate",
            json!({
                "game": "kenshi",
                "modKey": "DemoMod.mod",
                "modName": "Demo Mod",
                "targetLang": "zh-CN",
                "units": [
                    { "key": "ITEM:1:name", "source": "Iron Katana", "existingTarget": "铁太刀" },
                    { "key": "ITEM:2:desc", "source": "Forged by /FACTION/" }
                ],
                "options": { "useMt": false }
            }),
        )
        .await;
    assert_eq!(code, 200, "{res}");
    let mod_id = res["modId"].as_i64().unwrap();
    assert_eq!(res["units"][0]["target"], "铁太刀");
    assert_eq!(res["stats"]["fromStore"], 1);
    assert_eq!(res["stats"]["untranslated"], 1);

    // 2) 用户在 Unilang 主编辑器里人工精修了第 1 条
    let (_, units) = t.get(&format!("/api/mods/{mod_id}/units?limit=10")).await;
    let uid = units["items"][0]["id"].as_i64().unwrap();
    let (code, _) = t
        .send(
            reqwest::Method::PUT,
            &format!("/api/units/{uid}"),
            json!({ "text": "精工铁太刀" }),
        )
        .await;
    assert_eq!(code, 200);

    // 3) 外部管理器再次调用条目流同步，必须返回 Unilang 主库里的人工精修定稿（SSOT）
    let (code, res2) = t
        .send(
            reqwest::Method::POST,
            "/api/v1/units/translate",
            json!({
                "game": "kenshi",
                "modKey": "DemoMod.mod",
                "modName": "Demo Mod",
                "targetLang": "zh-CN",
                "units": [
                    { "key": "ITEM:1:name", "source": "Iron Katana", "existingTarget": "铁太刀" }
                ],
                "options": { "useMt": false }
            }),
        )
        .await;
    assert_eq!(code, 200, "{res2}");
    assert_eq!(res2["units"][0]["target"], "精工铁太刀");
    assert_eq!(res2["stats"]["fromStore"], 1);
}

#[tokio::test]
async fn units_translate_v1_glossary_exact_short_circuit_and_no_tm_pollution() {
    let t = start().await;

    // 1) Seed global & game:kenshi approved terms (narrower scope must win).
    for (scope, src, tgt) in [
        ("global", "Katana", "全局武士刀"),
        ("game:kenshi", "Katana", "武士刀"),
        ("game:kenshi", "Holy Nation", "圣国"),
        ("game:kenshi", "HUD", "界面"),
    ] {
        let (code, r) = t
            .send(
                reqwest::Method::POST,
                "/api/terms",
                json!({
                    "scope": scope,
                    "source": src,
                    "target": tgt,
                    "source_lang": "en",
                    "target_lang": "zh-Hans"
                }),
            )
            .await;
        assert_eq!(code, 200, "{r}");
    }

    // 2) Call units.translate.v1 with useMt=false:
    //    - weapon.name "Katana" -> exact hit from game:kenshi ("武士刀")
    //    - faction.name "holy nation" -> case-insensitive hit ("圣国")
    //    - dialogue.line "Katana" -> excluded by fieldType
    //    - item.description "Katana" -> excluded by fieldType
    //    - ui.label "HUD" -> excluded (all-caps acronym)
    //    - item.name "Katana /YOURNAME/" -> excluded (placeholder)
    let (code, res) = t
        .send(
            reqwest::Method::POST,
            "/api/v1/units/translate",
            json!({
                "game": "kenshi",
                "modKey": "GlossaryTest.mod",
                "modName": "Glossary Test",
                "targetLang": "zh-CN",
                "units": [
                    { "key": "W:1:name", "source": "Katana", "fieldType": "weapon.name" },
                    { "key": "F:1:name", "source": "holy nation", "fieldType": "faction.name" },
                    { "key": "D:1:line", "source": "Katana", "fieldType": "dialogue.line" },
                    { "key": "I:1:desc", "source": "Katana", "fieldType": "item.description" },
                    { "key": "U:1:hud",  "source": "HUD", "fieldType": "ui.label" },
                    { "key": "I:2:ph",   "source": "Katana /YOURNAME/", "fieldType": "item.name" }
                ],
                "options": { "useMt": false }
            }),
        )
        .await;
    assert_eq!(code, 200, "{res}");
    assert_eq!(res["stats"]["fromGlossary"], 2, "{res}");
    assert_eq!(res["stats"]["untranslated"], 4, "{res}");
    assert_eq!(res["units"][0]["target"], "武士刀");
    assert_eq!(res["units"][0]["origin"], "glossary");
    assert_eq!(res["units"][0]["state"], "translated");
    assert_eq!(res["units"][1]["target"], "圣国");
    assert_eq!(res["units"][1]["origin"], "glossary");
    assert!(res["units"][2]["target"].is_null());
    assert!(res["units"][3]["target"].is_null());
    assert!(res["units"][4]["target"].is_null());
    assert!(res["units"][5]["target"].is_null());

    // 3) Verify glossary hits did NOT pollute tm_entry.
    let (_, ov) = t.get("/api/overview").await;
    assert_eq!(
        ov["tm_count"], 0,
        "glossary short-circuit must not write tm_entry"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn import_and_export_mod_zip_roundtrip() {
    let t = start().await;

    // 1) Build an in-memory .zip archive with a single outer folder and a Zip-Slip entry.
    let mut raw = std::io::Cursor::new(Vec::<u8>::new());
    {
        let mut zw = zip::ZipWriter::new(&mut raw);
        let opts = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        zw.start_file("OuterMod/Texts/English.xml", opts).unwrap();
        std::io::Write::write_all(
            &mut zw,
            b"<infotexts language=\"English\">\n  <a.one>Power Core</a.one>\n  <a.two>Hello [name]</a.two>\n</infotexts>\n",
        )
        .unwrap();
        zw.start_file("../../escape.txt", opts).unwrap();
        std::io::Write::write_all(&mut zw, b"should not escape").unwrap();
        zw.finish().unwrap();
    }
    let zip_bytes = raw.into_inner();

    // 2) Upload via POST /api/mods/import-zip (multipart/form-data).
    let boundary = "----UnilangZipTestBoundary7f2a";
    let mut body = Vec::new();
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"name\"\r\n\r\nZipDemo\r\n--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"ZipDemo.zip\"\r\nContent-Type: application/zip\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(&zip_bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

    let resp = t
        .http
        .post(format!("{}/api/mods/import-zip", t.base))
        .bearer_auth(&t.token)
        .header(
            reqwest::header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(body)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), 200);
    let up: Value = resp.json().await.unwrap();
    assert_eq!(up["game_id"], "barotrauma", "{up}");
    let done = t.wait_job(up["job"]["id"].as_u64().unwrap()).await;
    assert_eq!(done["state"], "done", "{done}");
    assert!(!t._dir.path().join("escape.txt").exists());

    // 3) Edit one unit so export-zip writes a mirrored translation file.
    let (_, ov) = t.get("/api/overview").await;
    let mod_id = ov["mods"][0]["id"].as_i64().unwrap();
    assert_eq!(ov["mods"][0]["name"], "ZipDemo");
    let (_, page) = t.get(&format!("/api/mods/{mod_id}/units?limit=10")).await;
    let uid = page["items"][0]["id"].as_i64().unwrap();
    let (code, _) = t
        .send(
            reqwest::Method::PUT,
            &format!("/api/units/{uid}"),
            json!({ "text": "能源核心" }),
        )
        .await;
    assert_eq!(code, 200);

    // 4) Download via GET /api/mods/{id}/export-zip and verify the archive contents.
    let exp = t
        .http
        .get(format!("{}/api/mods/{mod_id}/export-zip", t.base))
        .bearer_auth(&t.token)
        .send()
        .await
        .unwrap();
    assert_eq!(exp.status(), 200);
    assert_eq!(exp.headers()["content-type"], "application/zip");
    let exported_bytes = exp.bytes().await.unwrap();
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(exported_bytes)).unwrap();
    assert!(!archive.is_empty());
    let mut found_translation = false;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).unwrap();
        if entry
            .enclosed_name()
            .is_some_and(|p| p.extension().is_some_and(|e| e == "xml"))
        {
            let mut xml = String::new();
            std::io::Read::read_to_string(&mut entry, &mut xml).unwrap();
            if xml.contains("能源核心") {
                found_translation = true;
            }
        }
    }
    assert!(
        found_translation,
        "exported zip should contain translated XML"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn v1_tm_import_idempotent_priority_and_fuzzy_fewshot_recall() {
    let t = start().await;

    // 1) Import vanilla + upstream reference TM entries ordered high-priority first.
    let payload = json!({
        "game": "kenshi",
        "targetLang": "zh-Hans",
        "sourceKey": "kenshi:vanilla:zh-Hans",
        "contentHash": "sha256:abc123",
        "entries": [
            {
                "source": "2000 'cats per day. 1 day minimum charge. No refunds.",
                "target": "每天 2000 开币。最少雇佣 1 天。概不退款。",
                "modName": "gamedata.base",
                "quality": "final"
            },
            {
                // Duplicate normalized source later in same batch -> lower priority, must be skipped.
                "source": "2000 'cats per day. 1 day minimum charge. No refunds.",
                "target": "每天 2000 猫咪。",
                "modName": "lower_priority_mod",
                "quality": "reviewed"
            },
            {
                "source": "1000 'cats per day. 1 day minimum charge. No refunds.",
                "target": "每天 1000 开币。最少雇佣 1 天。概不退款。",
                "modName": "gamedata.base"
            }
        ]
    });
    let (code, res) = t
        .send(reqwest::Method::POST, "/api/v1/tm/import", payload.clone())
        .await;
    assert_eq!(code, 200, "{res}");
    assert_eq!(res["skippedSource"], false, "{res}");
    assert_eq!(res["inserted"], 2, "{res}");
    assert_eq!(res["skipped"], 1, "{res}");

    // 2) Repeat with same sourceKey + contentHash -> idempotently skipped.
    let (code, res2) = t
        .send(reqwest::Method::POST, "/api/v1/tm/import", payload)
        .await;
    assert_eq!(code, 200, "{res2}");
    assert_eq!(res2["skippedSource"], true, "{res2}");
    assert_eq!(res2["inserted"], 0, "{res2}");

    // 3) Verify exact TM hit via v1/units/translate and presence of reviewUrl + qaSummary.
    let (code, tr) = t
        .send(
            reqwest::Method::POST,
            "/api/v1/units/translate",
            json!({
                "game": "kenshi",
                "modKey": "merc_ext",
                "modName": "Mercenary Expansion",
                "targetLang": "zh-Hans",
                "units": [
                    {
                        "key": "D:1:exact",
                        "source": "2000 'cats per day. 1 day minimum charge. No refunds.",
                        "fieldType": "dialogue.text"
                    },
                    {
                        "key": "D:2:paraphrase",
                        "source": "2000 'cats per day. 60 days has a long term bonus markdown, you get 14 days free protection, 30 days is also marked down, you get 7 free days for that, 1 day minimum charge. No refunds.",
                        "fieldType": "dialogue.text"
                    }
                ],
                "options": { "useMt": false }
            }),
        )
        .await;
    assert_eq!(code, 200, "{tr}");
    assert_eq!(tr["stats"]["fromTm"], 1, "{tr}");
    assert_eq!(
        tr["units"][0]["target"],
        "每天 2000 开币。最少雇佣 1 天。概不退款。"
    );
    assert_eq!(tr["units"][0]["doubt"], false);
    assert_eq!(tr["qaSummary"]["doubtCount"], 0, "{tr}");
    assert!(
        tr["reviewUrl"]
            .as_str()
            .is_some_and(|u| u.starts_with("/#/mod/") && u.ends_with("?f=doubt")),
        "{tr}"
    );

    // 4) Verify fuzzy TM recall matches the vanilla mercenary line and quality was clamped from "final" -> "reviewed".
    let (_, tm_hits) = t
        .get("/api/tm/search?q=2000%20%27cats%20per%20day.%201%20day%20minimum%20charge.%20No%20refunds.&source_lang=en&target_lang=zh-Hans&game_id=kenshi")
        .await;
    let items = tm_hits["items"].as_array().expect("items array");
    assert!(!items.is_empty(), "{tm_hits}");
    assert_eq!(items[0]["quality"], "reviewed", "{tm_hits}");

    // 5) Verify POST /api/v1/terms/import persists forbidden on insert and backfills when empty.
    let (code, r1) = t
        .send(
            reqwest::Method::POST,
            "/api/v1/terms/import",
            json!({
                "game": "kenshi",
                "targetLang": "zh-Hans",
                "terms": [
                    { "source": "cats", "target": "凯特币" },
                    { "source": "Skeletons", "target": "骨人", "forbidden": ["骷髅"] }
                ]
            }),
        )
        .await;
    assert_eq!(code, 200, "{r1}");
    assert_eq!(r1["inserted"], 2, "{r1}");

    // Re-import `cats` with forbidden list -> must backfill forbidden without overwriting target.
    let (code, r2) = t
        .send(
            reqwest::Method::POST,
            "/api/v1/terms/import",
            json!({
                "game": "kenshi",
                "targetLang": "zh-Hans",
                "terms": [
                    { "source": "cats", "target": "开币", "forbidden": ["猫", "猫咪", "小猫"] }
                ]
            }),
        )
        .await;
    assert_eq!(code, 200, "{r2}");
    assert_eq!(r2["skipped"], 1, "{r2}");

    let (_, terms_list) = t
        .get("/api/terms?scope=game:kenshi&source_lang=en&target_lang=zh-Hans")
        .await;
    let cats_row = terms_list["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|x| x["source"] == "cats")
        .expect("cats term should exist");
    assert_eq!(cats_row["target"], "凯特币");
    assert_eq!(cats_row["forbidden"], json!(["猫", "猫咪", "小猫"]));
}

#[tokio::test(flavor = "multi_thread")]
async fn qa_rescan_tm_purge_brief_default_and_retranslate_doubt() {
    let t = start().await;

    // 1) Seed a Kenshi term with forbidden translations ("cats" -> "凯特币", forbidden: ["猫咪", "猫"]).
    let (code, _) = t
        .send(
            reqwest::Method::POST,
            "/api/v1/terms/import",
            json!({
                "game": "kenshi",
                "targetLang": "zh-Hans",
                "terms": [
                    { "source": "cats", "target": "凯特币", "forbidden": ["猫咪", "猫"] }
                ]
            }),
        )
        .await;
    assert_eq!(code, 200);

    // 2) Seed a poisoned TM entry and a clean TM entry via /api/v1/tm/import.
    let (code, _) = t
        .send(
            reqwest::Method::POST,
            "/api/v1/tm/import",
            json!({
                "game": "kenshi",
                "targetLang": "zh-Hans",
                "entries": [
                    {
                        "source": "2000 'cats per day.",
                        "target": "每天 2000 猫咪。",
                        "quality": "reviewed"
                    },
                    {
                        "source": "Safe sword.",
                        "target": "安全之剑。",
                        "quality": "reviewed"
                    }
                ]
            }),
        )
        .await;
    assert_eq!(code, 200);

    // 3) Create a Kenshi mod via /api/v1/units/translate with one poisoned unit & one clean unit.
    let (code, tr) = t
        .send(
            reqwest::Method::POST,
            "/api/v1/units/translate",
            json!({
                "game": "kenshi",
                "modKey": "merc_poison",
                "modName": "Merc Poison Demo",
                "targetLang": "zh-Hans",
                "units": [
                    {
                        "key": "D:1:bad",
                        "source": "2000 'cats per day.",
                        "existingTarget": "每天 2000 猫咪。"
                    },
                    {
                        "key": "D:2:ok",
                        "source": "Safe sword.",
                        "existingTarget": "安全之剑。"
                    }
                ],
                "options": { "useMt": false }
            }),
        )
        .await;
    assert_eq!(code, 200, "{tr}");
    let mod_id = tr["modId"].as_i64().unwrap();

    // 4) Verify GET /api/mods/{id}/brief returns default_game_brief from profiles/kenshi.toml.
    let (code, br) = t.get(&format!("/api/mods/{mod_id}/brief")).await;
    assert_eq!(code, 200, "{br}");
    assert!(
        br["default_game_brief"]
            .as_str()
            .is_some_and(|s| s.contains("Kenshi") && s.contains("currency")),
        "{br}"
    );
    assert_eq!(br["game_brief"], "");

    // 5) Run POST /api/qa/rescan for game=kenshi with purge_tm=true.
    let (code, scan) = t
        .send(
            reqwest::Method::POST,
            "/api/qa/rescan",
            json!({
                "game_id": "kenshi",
                "purge_tm": true
            }),
        )
        .await;
    assert_eq!(code, 200, "{scan}");
    assert_eq!(scan["scannedMods"], 1, "{scan}");
    assert_eq!(scan["scannedUnits"], 2, "{scan}");
    assert_eq!(scan["flaggedUnits"], 1, "{scan}");
    assert_eq!(scan["tmPurged"], 1, "{scan}");
    assert_eq!(scan["byMod"][0]["modId"], mod_id);
    assert_eq!(scan["byMod"][0]["flagged"], 1);

    // 6) Verify POST /api/games/kenshi/retranslate-doubt queues 1 mod with 1 doubtful unit.
    let (code, q) = t
        .send(
            reqwest::Method::POST,
            "/api/games/kenshi/retranslate-doubt",
            json!({}),
        )
        .await;
    assert_eq!(code, 200, "{q}");
    assert_eq!(q["queuedMods"], 1, "{q}");
    assert_eq!(q["doubtUnits"], 1, "{q}");
    assert_eq!(q["jobIds"].as_array().unwrap().len(), 1);
}
