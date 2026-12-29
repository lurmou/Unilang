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

/// 服务端基地址规范化：走 URL 解析而不是字符串前缀判断。
///
/// scheme 与 host 大小写不敏感、默认端口与 IDN 都有规范形（WHATWG URL），
/// 只认小写前缀会把 `HTTPS://…` 误拒，异写法的同一台服务端还会让
/// `url_changed` 误判、把同步水位线清零全量重推。反过来，带 query /
/// fragment 的地址拼上 `/api/…` 会落到错误端点，带 userinfo 的地址会把
/// 明文口令存进同步配置并在界面上显示——这两类必须在保存前拒绝，
/// 不能等请求失败时给一个看不懂的网关错误。
fn normalize_url(raw: &str) -> Result<String, ApiError> {
    let bad = |msg: &str| ApiError(StatusCode::BAD_REQUEST, msg.to_owned());
    let url = reqwest::Url::parse(raw.trim())
        .map_err(|_| bad("服务端地址不是有效的 URL，请填如 https://example.com 的完整地址"))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(bad("服务端地址必须以 http:// 或 https:// 开头"));
    }
    if url.host_str().is_none_or(str::is_empty) {
        return Err(bad("服务端地址缺少主机名"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(bad("服务端地址不能带用户名或口令，口令请填在下面的口令框"));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(bad("服务端地址不能带 ? 查询或 # 片段，只填服务端基地址"));
    }
    // 规范形带尾随 `/`（子路径部署时保留路径）；调用方拼 `/api/…`，
    // 统一剥掉尾随斜杠保持既有拼接口径。
    Ok(url.as_str().trim_end_matches('/').to_owned())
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

/// 下次同步的 `since`：水位线往回退 5 秒重叠，边界同秒的变更靠 LWW 幂等吸收。
fn since_for(last_sync_at: i64) -> i64 {
    if last_sync_at > 5 {
        last_sync_at - 5
    } else {
        0
    }
}

/// 同步成功后推进到的水位线：本地导出快照的时刻（`export_sync_bundle` 开头取的
/// 本机时间），不是同步完成时刻、更不是远端回的 `server_time`。
///
/// 下次 push 用 `since` 过滤本机 `updated_at`（本机时钟打的戳），水位线必须和它
/// 同一时钟域、且钉在快照开始：同步进行中途的本地编辑不在本次包里，若水位线取
/// 完成时刻（同步超过 5 秒重叠窗）或远端时钟（远端快几十秒），这些编辑的
/// `updated_at` 永远 `<= since`，之后再也不会被推送，且没有任何报错。
/// 取快照时刻则中途编辑 `updated_at` 必大于下次 `since`，下一轮必然带上；
/// 代价只是重叠窗内重复推送，LWW 应用幂等。
fn next_last_sync_at(local_export_server_time: i64) -> i64 {
    local_export_server_time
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
    let since = since_for(cfg.last_sync_at);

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
    // 水位线取本地导出快照时刻（见 next_last_sync_at），不用远端回的 server_time。
    let new_sync_at = next_last_sync_at(local_bundle.server_time);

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

    #[test]
    fn normalize_url_canonicalizes_and_rejects_non_base_forms() {
        let ok = |raw: &str| normalize_url(raw).ok();
        // 健康形态：原样保留（尾随斜杠剥掉，子路径部署保留路径）。
        assert_eq!(ok("https://example.com").as_deref(), Some("https://example.com"));
        assert_eq!(ok("https://example.com/").as_deref(), Some("https://example.com"));
        assert_eq!(
            ok(" https://example.com/sub/ ").as_deref(),
            Some("https://example.com/sub")
        );
        assert_eq!(
            ok("http://[::1]:8080/").as_deref(),
            Some("http://[::1]:8080")
        );
        assert_eq!(
            ok("https://example.com:8443").as_deref(),
            Some("https://example.com:8443")
        );
        // 异写法同一台服务端必须落到同一规范形，否则 url_changed 误判清零水位线。
        assert_eq!(ok("HTTPS://EXAMPLE.COM/").as_deref(), Some("https://example.com"));
        assert_eq!(ok("https://example.com:443/").as_deref(), Some("https://example.com"));
        assert_eq!(ok("http://example.com:80").as_deref(), Some("http://example.com"));
        assert_eq!(
            ok("https://bücher.example/").as_deref(),
            Some("https://xn--bcher-kva.example")
        );
        // 不是基地址的形态在保存前拒绝，而不是拼出错误端点或把口令落盘。
        for bad in [
            "example.com",
            "ftp://example.com",
            "http://",
            "http://host:99999",
            "http://ho st",
            "https://example.com/path?x=1",
            "https://example.com/path#frag",
            "https://user:pass@example.com",
            "https://user@example.com",
            "https://:pass@example.com",
        ] {
            assert!(normalize_url(bad).is_err(), "{bad} 应被拒绝");
        }
    }

    #[test]
    fn watermark_is_local_snapshot_time_not_completion_or_remote_clock() {
        let t = 1_700_000_000; // 本地导出快照时刻
        // 健康形态：无中途编辑、时钟一致，水位线推进到快照时刻，下次带 5 秒重叠。
        assert_eq!(next_last_sync_at(t), t);
        assert_eq!(since_for(t), t - 5);
        // 首次同步没有水位线：全量。
        assert_eq!(since_for(0), 0);
        // 同步耗时 30 秒、第 2 秒有本地编辑：编辑不在本次包里，
        // 下次 since 必须小于编辑时刻，否则永远推不出去。
        let edit_during_sync = t + 2;
        assert!(edit_during_sync > since_for(next_last_sync_at(t)));
        // 远端时钟快 60 秒也不影响：水位线只认本地快照时刻，
        // 同步后 10 秒的本地编辑下次仍会被推送。
        let edit_after_sync = t + 10;
        assert!(edit_after_sync > since_for(next_last_sync_at(t)));
    }
}
