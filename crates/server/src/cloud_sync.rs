//! 多端增量同步：
//! - 服务端接口（`/api/cloud/pull`、`/api/cloud/push`）：供本地客户端按时间戳推拉增量数据包。
//! - 本地客户端控制接口（`/api/sync/status|login|logout|now`）：本地不登录照常离线用，需要多端同步时再登录远端中转服务端。

use std::path::{Path, PathBuf};

use axum::Json;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use unilang_store::{SyncApplyStats, SyncBundle};

use crate::api::{ApiError, R, S, db, db_read};

#[derive(Deserialize)]
pub(crate) struct PullQuery {
    #[serde(default)]
    since: i64,
}

/// 服务端：导出 `since` 之后的增量同步包。
pub(crate) async fn cloud_pull(State(st): S, Query(q): Query<PullQuery>) -> R<SyncBundle> {
    let bundle = db_read(&st, move |s, _| Ok(s.export_sync_bundle(q.since)?)).await?;
    Ok(Json(bundle))
}

/// 服务端：接收客户端推送的增量同步包并按 LWW 合并。
pub(crate) async fn cloud_push(State(st): S, Json(bundle): Json<SyncBundle>) -> R<SyncApplyStats> {
    let stats = db(&st, move |s, _| Ok(s.apply_sync_bundle(&bundle)?)).await?;
    if stats.units_applied > 0
        || stats.notes_applied > 0
        || stats.terms_applied > 0
        || stats.mods_created > 0
    {
        st.runner.notify_changed(None);
    }
    Ok(Json(stats))
}

// ───────────────────────────── 本地客户端同步配置 ─────────────────────────────

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct SyncConfig {
    #[serde(default)]
    server_url: String,
    #[serde(default)]
    cookie: String,
    #[serde(default)]
    token: String,
    #[serde(default)]
    last_sync_at: i64,
    #[serde(default)]
    last_summary: String,
}

fn config_path(data_dir: &Path) -> PathBuf {
    data_dir.join("cloud_sync.json")
}

fn load_config(data_dir: &Path) -> SyncConfig {
    std::fs::read_to_string(config_path(data_dir))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_config(data_dir: &Path, cfg: &SyncConfig) -> Result<(), ApiError> {
    let json = serde_json::to_string_pretty(cfg)
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
    // 配置里有会话 cookie/token：先写同目录临时文件再 rename 替换，
    // 避免原地截断写到一半崩溃后配置损坏、被 load_config 当作未登录。
    let path = config_path(data_dir);
    let tmp = data_dir.join("cloud_sync.json.tmp");
    let fail = |e: std::io::Error| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("保存同步配置失败：{e}"),
        )
    };
    std::fs::write(&tmp, json).map_err(fail)?;
    if let Err(e) = std::fs::rename(&tmp, &path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(fail(e));
    }
    Ok(())
}

fn normalize_url(raw: &str) -> Result<String, ApiError> {
    let s = raw.trim().trim_end_matches('/');
    if !(s.starts_with("http://") || s.starts_with("https://")) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "服务端地址必须以 http:// 或 https:// 开头".into(),
        ));
    }
    Ok(s.to_owned())
}

fn http_client() -> Result<reqwest::Client, ApiError> {
    reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))
}

pub(crate) async fn sync_status(State(st): S) -> R<Value> {
    let cfg = load_config(&st.data_dir);
    let logged_in = !cfg.server_url.is_empty() && (!cfg.cookie.is_empty() || !cfg.token.is_empty());
    Ok(Json(json!({
        "logged_in": logged_in,
        "server_url": cfg.server_url,
        "last_sync_at": if cfg.last_sync_at > 0 { Some(cfg.last_sync_at) } else { None },
        "last_summary": cfg.last_summary,
    })))
}

#[derive(Deserialize)]
pub(crate) struct SyncLoginBody {
    server_url: String,
    #[serde(default)]
    password: String,
}

/// 本地客户端登录到远端中转服务端（获取并保存会话 Cookie）。
pub(crate) async fn sync_login(State(st): S, Json(b): Json<SyncLoginBody>) -> R<Value> {
    let url = normalize_url(&b.server_url)?;
    let client = http_client()?;
    let resp = client
        .post(format!("{url}/api/auth/login"))
        .json(&json!({ "password": b.password }))
        .send()
        .await
        .map_err(|e| ApiError(StatusCode::BAD_GATEWAY, format!("无法连接服务端：{e}")))?;

    let status = resp.status();
    let cookie = resp
        .headers()
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find_map(|s| {
            let first = s.split(';').next()?.trim();
            first
                .starts_with("unilang_session=")
                .then(|| first.to_owned())
        })
        .unwrap_or_default();
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        let msg = body["error"]
            .as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("登录失败（HTTP {}）", status.as_u16()));
        return Err(ApiError(
            StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY),
            msg,
        ));
    }
    let token = body["token"].as_str().unwrap_or("").to_owned();
    let mut cfg = load_config(&st.data_dir);
    let url_changed = cfg.server_url != url;
    cfg.server_url = url.clone();
    cfg.cookie = cookie;
    cfg.token = token;
    if url_changed {
        cfg.last_sync_at = 0;
        cfg.last_summary.clear();
    }
    save_config(&st.data_dir, &cfg)?;
    Ok(Json(json!({
        "ok": true,
        "server_url": url,
    })))
}

/// 退出远端同步账号（不影响任何本机数据）。
pub(crate) async fn sync_logout(State(st): S) -> R<Value> {
    let cfg = load_config(&st.data_dir);
    if !cfg.server_url.is_empty()
        && !cfg.cookie.is_empty()
        && let Ok(client) = http_client()
    {
        let _ = client
            .post(format!("{}/api/auth/logout", cfg.server_url))
            .header(reqwest::header::COOKIE, &cfg.cookie)
            .send()
            .await;
    }
    let cleared = SyncConfig {
        server_url: cfg.server_url,
        ..Default::default()
    };
    save_config(&st.data_dir, &cleared)?;
    Ok(Json(json!({ "ok": true })))
}

fn attach_auth(req: reqwest::RequestBuilder, cfg: &SyncConfig) -> reqwest::RequestBuilder {
    let req = if !cfg.cookie.is_empty() {
        req.header(reqwest::header::COOKIE, &cfg.cookie)
    } else {
        req
    };
    if !cfg.token.is_empty() {
        req.bearer_auth(&cfg.token)
    } else {
        req
    }
}

/// 双向增量同步：先把本地变更 push 到中转服务端，再 pull 远端变更合并回本地。
pub(crate) async fn sync_now(State(st): S) -> R<Value> {
    let mut cfg = load_config(&st.data_dir);
    if cfg.server_url.is_empty() || (cfg.cookie.is_empty() && cfg.token.is_empty()) {
        return Err(ApiError(
            StatusCode::UNAUTHORIZED,
            "请先登录同步服务端".into(),
        ));
    }
    let since = if cfg.last_sync_at > 5 {
        cfg.last_sync_at - 5
    } else {
        0
    };

    // 1. 导出本地增量
    let local_bundle = db_read(&st, move |s, _| Ok(s.export_sync_bundle(since)?)).await?;
    let client = http_client()?;

    // 2. Push 到远端
    let push_resp = attach_auth(
        client
            .post(format!("{}/api/cloud/push", cfg.server_url))
            .json(&local_bundle),
        &cfg,
    )
    .send()
    .await
    .map_err(|e| ApiError(StatusCode::BAD_GATEWAY, format!("推送失败：{e}")))?;
    if push_resp.status() == reqwest::StatusCode::UNAUTHORIZED {
        return Err(ApiError(
            StatusCode::UNAUTHORIZED,
            "同步登录已过期，请重新登录".into(),
        ));
    }
    if !push_resp.status().is_success() {
        let code = push_resp.status().as_u16();
        let body: Value = push_resp.json().await.unwrap_or(Value::Null);
        return Err(ApiError(
            StatusCode::BAD_GATEWAY,
            body["error"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| format!("推送失败（HTTP {code}）")),
        ));
    }
    let push_stats: SyncApplyStats = push_resp
        .json()
        .await
        .map_err(|e| ApiError(StatusCode::BAD_GATEWAY, format!("解析推送结果失败：{e}")))?;

    // 3. Pull 远端增量
    let pull_resp = attach_auth(
        client.get(format!("{}/api/cloud/pull?since={since}", cfg.server_url)),
        &cfg,
    )
    .send()
    .await
    .map_err(|e| ApiError(StatusCode::BAD_GATEWAY, format!("拉取失败：{e}")))?;
    if !pull_resp.status().is_success() {
        let code = pull_resp.status().as_u16();
        return Err(ApiError(
            StatusCode::BAD_GATEWAY,
            format!("拉取失败（HTTP {code}）"),
        ));
    }
    let remote_bundle: SyncBundle = pull_resp
        .json()
        .await
        .map_err(|e| ApiError(StatusCode::BAD_GATEWAY, format!("解析拉取数据失败：{e}")))?;
    let new_sync_at = remote_bundle.server_time.max(push_stats.server_time);

    // 4. 合并回本地
    let pull_stats = db(&st, move |s, _| Ok(s.apply_sync_bundle(&remote_bundle)?)).await?;
    if pull_stats.units_applied > 0
        || pull_stats.notes_applied > 0
        || pull_stats.terms_applied > 0
        || pull_stats.mods_created > 0
    {
        st.runner.notify_changed(None);
    }

    let summary = format!(
        "上传 {} 条译文 / {} 条术语 · 拉取 {} 条译文 / {} 条术语",
        push_stats.units_applied,
        push_stats.terms_applied,
        pull_stats.units_applied,
        pull_stats.terms_applied
    );
    cfg.last_sync_at = new_sync_at;
    cfg.last_summary = summary.clone();
    save_config(&st.data_dir, &cfg)?;

    Ok(Json(json!({
        "ok": true,
        "pushed_units": push_stats.units_applied,
        "pushed_terms": push_stats.terms_applied,
        "pulled_units": pull_stats.units_applied,
        "pulled_terms": pull_stats.terms_applied,
        "last_sync_at": new_sync_at,
        "summary": summary,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_config_replaces_existing_and_keeps_old_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = SyncConfig {
            server_url: "https://example.invalid".into(),
            cookie: "unilang_session=abc".into(),
            last_sync_at: 42,
            ..Default::default()
        };
        assert!(save_config(dir.path(), &cfg).is_ok()); // ApiError 无 Debug，不能 unwrap
        let loaded = load_config(dir.path());
        assert_eq!(loaded.cookie, "unilang_session=abc");
        assert_eq!(loaded.last_sync_at, 42);
        assert!(!dir.path().join("cloud_sync.json.tmp").exists());

        // 临时路径被目录占用时保存失败，已有配置（含凭据）必须原样保留，
        // 不能被截断成损坏 JSON 后被当作未登录。
        std::fs::create_dir(dir.path().join("cloud_sync.json.tmp")).unwrap();
        let newer = SyncConfig {
            last_sync_at: 99,
            ..cfg.clone()
        };
        assert!(save_config(dir.path(), &newer).is_err());
        assert_eq!(load_config(dir.path()).last_sync_at, 42);
    }
}
