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
        port: 0,
        db: data.join("t.db"),
        engines: data.join("engines.toml"),
        data_dir: data,
        profiles: None,
        scheduler: false,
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
    let ids: Vec<&str> = adv["items"].as_array().unwrap().iter().map(|a| a["id"].as_str().unwrap()).collect();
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
        .send(reqwest::Method::PUT, "/api/games/barotrauma/exclude", json!({ "root": "C:\\Mods\\A", "exclude": true }))
        .await;
    assert_eq!((code, ex["exclude"][0].as_str()), (200, Some("C:\\Mods\\A")));
    let (_, s) = t
        .send(reqwest::Method::PUT, "/api/settings", json!({ "maintain_every_min": 0, "remote": false, "auto_play": [] }))
        .await;
    assert_eq!(s["play_exclude"]["barotrauma"][0], "C:\\Mods\\A");
    let (_, ex) = t
        .send(reqwest::Method::PUT, "/api/games/barotrauma/exclude", json!({ "root": "c:\\mods\\a", "exclude": false }))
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
    assert_eq!((list["configured"].as_bool(), list["items"].as_array().unwrap().len()), (Some(false), 0));

    for id in ["local", "local2"] {
        let (code, r) = t
            .send(reqwest::Method::PUT, &format!("/api/engines/{id}"), json!({ "kind": "openai", "base_url": "http://127.0.0.1:9/v1", "model": "m" }))
            .await;
        assert_eq!(code, 200, "{r}");
    }
    let (code, _) = t
        .send(reqwest::Method::PUT, "/api/engines/local", json!({ "enabled": false, "limit_set": true, "monthly_chars": 1000 }))
        .await;
    assert_eq!(code, 200);
    let (code, _) = t
        .send(reqwest::Method::POST, "/api/engines/order", json!({ "ids": ["local2", "local"] }))
        .await;
    assert_eq!(code, 200);
    let (_, list) = t.get("/api/engines").await;
    let items = list["items"].as_array().unwrap();
    assert_eq!(items[0]["id"], "local2");
    assert_eq!((items[1]["enabled"].as_bool(), items[1]["limit"].as_u64()), (Some(false), Some(1000)));
    assert_eq!(items[1]["kind"], "openai");

    // 连不上的地址：试一句返回失败原因，列表里记住。
    let (code, r) = t
        .send(reqwest::Method::POST, "/api/engines/test", json!({ "id": "local2", "text": "Hello" }))
        .await;
    assert_eq!((code, r["ok"].as_bool()), (200, Some(false)), "{r}");
    assert_eq!(r["error"]["code"], "network");
    let (_, list) = t.get("/api/engines").await;
    assert_eq!(list["items"][0]["error"]["label"], "连不上");

    let (code, _) = t.send(reqwest::Method::PUT, "/api/engines/bad%20id", json!({ "kind": "deepl" })).await;
    assert_eq!(code, 400);
    let (code, _) = t.send(reqwest::Method::DELETE, "/api/engines/local", json!({})).await;
    assert_eq!(code, 200);
    let (code, _) = t.send(reqwest::Method::DELETE, "/api/engines/local", json!({})).await;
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
    write(&other, "<infotexts language=\"Simplified Chinese\"><a.one>能源核心</a.one></infotexts>");
    let path = other.parent().unwrap().display().to_string();
    let (code, p) = t.send(reqwest::Method::POST, &format!("/api/mods/{m}/versions/preview"), json!({ "path": path })).await;
    assert_eq!((code, p["matched"].as_u64(), p["name"].as_str()), (200, Some(1), Some("Other")), "{p}");
    let (code, r) = t.send(reqwest::Method::POST, &format!("/api/mods/{m}/versions"), json!({ "path": path, "name": "小王版" })).await;
    assert_eq!(code, 200, "{r}");
    let vref = r["ref"].as_str().unwrap().to_owned();

    let (_, l) = t.get(&format!("/api/mods/{m}/versions")).await;
    assert_eq!(l["items"][0]["name"], "小王版");
    let (_, page) = t.get(&format!("/api/mods/{m}/units?limit=10&cols={vref}&cmp={vref}")).await;
    let one = page["items"].as_array().unwrap().iter().find(|u| u["key"] == "a.one").unwrap();
    assert_eq!(one["extra"][&vref], "能源核心");
    assert_eq!(one["baseline"], "能源核心", "对照对象换成了小王版");
    let (_, c) = t.get(&format!("/api/mods/{m}/compare?cmp={vref}")).await;
    assert_eq!(c["baseline_only"], 1);
    let (code, _) = t.get(&format!("/api/mods/{m}/units?cmp=v:999")).await;
    assert_eq!(code, 400);

    let (code, a) = t.send(reqwest::Method::POST, &format!("/api/mods/{m}/versions/activate"), json!({ "ref": vref })).await;
    assert_eq!((code, a["changed"].as_u64()), (200, Some(1)), "{a}");
    let (code, u) = t.send(reqwest::Method::POST, &format!("/api/undo/{}", a["batch"]), json!({})).await;
    assert_eq!((code, u["restored"].as_u64()), (200, Some(1)), "{u}");

    let vid = vref.trim_start_matches("v:");
    let (code, _) = t.send(reqwest::Method::PUT, &format!("/api/mods/{m}/versions/{vid}"), json!({ "name": "" })).await;
    assert_eq!(code, 400);
    let (code, _) = t.send(reqwest::Method::DELETE, &format!("/api/mods/{m}/versions/{vid}"), json!({})).await;
    assert_eq!(code, 200);
}
