//! HTTP 接口。所有响应都是 JSON；错误统一为 `{"error": "..."}`。

use std::convert::Infallible;
use std::sync::Arc;

use axum::extract::{DefaultBodyLimit, Multipart, Path, Query, Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::Stream;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_stream::StreamExt;
use tokio_stream::wrappers::BroadcastStream;
use unilang_core::{ModStatus, State as UState, StateCounts};
use unilang_store::{Store, UnitFilter, UnitView};

use crate::api_ai::{
    concordance_search, detect_mod_folder, game_brief_fetch_steam, game_brief_put,
    game_retranslate_doubt, mod_brief_fetch_steam, mod_brief_get, mod_brief_put,
    mod_terms_ai_extract, mod_terms_frequent, mod_translate_submit, qa_rescan, quick_translate,
    related_for_unit, unit_assist, unit_prompt,
};
use crate::cloud_sync::{cloud_pull, cloud_push, sync_login, sync_logout, sync_now, sync_status};
use crate::feedback::{feedback_status, feedback_submit};
use crate::jobs::JobKind;
use crate::{AppState, Settings};

pub(crate) type S = State<Arc<AppState>>;

pub(crate) struct ApiError(pub(crate) StatusCode, pub(crate) String);

/// 消息里是否独立出现某个状态码数字（前后都不是数字）。
/// 裸子串会把任务 id `eco-1429`、版本号 `1429` 里的 `429` 误认成限流。
fn contains_status_code(lower: &str, code: &str) -> bool {
    let bytes = lower.as_bytes();
    lower.match_indices(code).any(|(i, _)| {
        let prev_ok = i == 0 || !bytes[i - 1].is_ascii_digit();
        let end = i + code.len();
        let next_ok = end == bytes.len() || !bytes[end].is_ascii_digit();
        prev_ok && next_ok
    })
}

fn classify_error(status: StatusCode, msg: &str) -> (&'static str, bool) {
    // 处理器明确给出的状态优先于消息嗅探：404「没有任务 eco-1429」是确定性的
    // 不存在，不能被 id 里的数字串改判成可重试的限流。消息嗅探只服务于
    // anyhow 包装成 400、StoreError 包装成 500 的上游错误。
    match status {
        StatusCode::NOT_FOUND => return ("NOT_FOUND", false),
        StatusCode::UNAUTHORIZED => return ("UNAUTHORIZED", false),
        StatusCode::TOO_MANY_REQUESTS => return ("RATE_LIMITED", true),
        StatusCode::REQUEST_TIMEOUT | StatusCode::GATEWAY_TIMEOUT => {
            return ("TIMEOUT", true);
        }
        _ => {}
    }
    let lower = msg.to_ascii_lowercase();
    if contains_status_code(&lower, "429")
        || lower.contains("rate limit")
        || msg.contains("限流")
        || msg.contains("过于频繁")
    {
        return ("RATE_LIMITED", true);
    }
    if lower.contains("timed out") || lower.contains("timeout") || msg.contains("超时") {
        return ("TIMEOUT", true);
    }
    if contains_status_code(&lower, "401") || msg.contains("令牌") {
        return ("UNAUTHORIZED", false);
    }
    if lower.contains("api key") || lower.contains("invalid_api_key") || msg.contains("密钥") {
        return ("AUTH_INVALID", false);
    }
    if lower.contains("sqlite_busy")
        || lower.contains("database is locked")
        || msg.contains("被占用")
        || msg.contains("正在运行")
    {
        return ("FILE_LOCKED", true);
    }
    if status.is_server_error() {
        return ("INTERNAL", true);
    }
    ("VALIDATION", false)
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (code, retryable) = classify_error(self.0, &self.1);
        if self.0.is_server_error() {
            crate::diag::log_error(&format!("API {} [{}]: {}", self.0.as_u16(), code, self.1));
        }
        (
            self.0,
            Json(json!({
                "error": self.1,
                "code": code,
                "retryable": retryable,
            })),
        )
            .into_response()
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> Self {
        ApiError(StatusCode::BAD_REQUEST, format!("{e:#}"))
    }
}

impl From<unilang_store::StoreError> for ApiError {
    fn from(e: unilang_store::StoreError) -> Self {
        ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
    }
}

pub(crate) fn not_found(what: &str) -> ApiError {
    ApiError(StatusCode::NOT_FOUND, format!("没有这个{what}"))
}

pub(crate) type R<T> = Result<Json<T>, ApiError>;

/// 在阻塞线程里用写连接做一件事（修改/事务）。
pub(crate) async fn db<T: Send + 'static>(
    st: &Arc<AppState>,
    f: impl FnOnce(&mut Store, &AppState) -> Result<T, ApiError> + Send + 'static,
) -> Result<T, ApiError> {
    let st = st.clone();
    tokio::task::spawn_blocking(move || {
        let mut store = st
            .db
            .lock()
            .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "数据库锁损坏".into()))?;
        f(&mut store, &st)
    })
    .await
    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
}

/// 在阻塞线程里从 WAL 只读连接池取一个连接做只读查询（不与写操作抢锁）。
pub(crate) async fn db_read<T: Send + 'static>(
    st: &Arc<AppState>,
    f: impl FnOnce(&Store, &AppState) -> Result<T, ApiError> + Send + 'static,
) -> Result<T, ApiError> {
    let st = st.clone();
    tokio::task::spawn_blocking(move || {
        let idx = st
            .read_rr
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            % st.read_pool.len();
        let store = st.read_pool[idx]
            .lock()
            .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "只读数据库锁损坏".into()))?;
        f(&store, &st)
    })
    .await
    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
}

// ───────────────────────────── 安全边界 ─────────────────────────────

/// 本地模式的 authority（Host 头 / Origin 的 host:port 部分）只认回环：
/// localhost（大小写不敏感）或回环 IP 字面量（127.0.0.0/8、::1 含展开与
/// IPv4-mapped 形态），端口必须与监听端口一致。域名一律拒绝——重绑定
/// 域名解析到回环时 Host 里仍是域名，这是防线所在。
fn loopback_authority_ok(authority: &str, port: u16) -> bool {
    let authority = authority.trim();
    let (host, port_str) = if let Some(rest) = authority.strip_prefix('[') {
        let Some((host, rest)) = rest.split_once(']') else {
            return false;
        };
        let Some(port_str) = rest.strip_prefix(':') else {
            return false;
        };
        (host, port_str)
    } else {
        let Some((host, port_str)) = authority.rsplit_once(':') else {
            return false;
        };
        // 未加方括号的 IPv6 不是合法 authority，不靠 rsplit 猜端口。
        if host.contains(':') {
            return false;
        }
        (host, port_str)
    };
    if port_str.parse::<u16>() != Ok(port) {
        return false;
    }
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(crate::is_loopback_ip)
}

fn host_ok(headers: &HeaderMap, port: u16, server_mode: bool) -> bool {
    let Some(h) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    if server_mode {
        return !h.trim().is_empty();
    }
    loopback_authority_ok(h, port)
}

fn origin_ok(headers: &HeaderMap, port: u16, server_mode: bool) -> bool {
    let Some(o) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else {
        return true;
    };
    if !server_mode {
        return o
            .strip_prefix("http://")
            .is_some_and(|authority| loopback_authority_ok(authority, port));
    }
    let expected_host = headers
        .get("x-forwarded-host")
        .or_else(|| headers.get(header::HOST))
        .and_then(|v| v.to_str().ok())
        .map(|s| s.split(',').next().unwrap_or(s).trim());
    let origin_host = o
        .strip_prefix("https://")
        .or_else(|| o.strip_prefix("http://"))
        .map(|s| s.split('/').next().unwrap_or(s));
    matches!((expected_host, origin_host), (Some(eh), Some(oh)) if eh.eq_ignore_ascii_case(oh))
}

fn cookie_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    for part in raw.split(';') {
        let trimmed = part.trim();
        if let Some((k, v)) = trimmed.split_once('=')
            && k.trim() == name
        {
            return Some(v.trim());
        }
    }
    None
}

fn session_cookie_ok(headers: &HeaderMap, st: &AppState) -> bool {
    let Some(v) = cookie_value(headers, "unilang_session") else {
        return false;
    };
    st.sessions.lock().map(|s| s.is_valid(v)).unwrap_or(false)
}

fn client_ip(headers: &HeaderMap) -> String {
    if let Some(xff) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok())
        && let Some(first) = xff
            .split(',')
            .next()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        return first.to_owned();
    }
    if let Some(rip) = headers.get("x-real-ip").and_then(|v| v.to_str().ok()) {
        let t = rip.trim();
        if !t.is_empty() {
            return t.to_owned();
        }
    }
    "direct".into()
}

fn verify_password(input: &str, expected: &str) -> bool {
    if let Some(hex_hash) = expected.strip_prefix("sha256:") {
        use sha2::{Digest, Sha256};
        let digest = hex::encode(Sha256::digest(input.as_bytes()));
        constant_eq(&digest, &hex_hash.trim().to_ascii_lowercase())
    } else {
        constant_eq(input, expected)
    }
}

fn token_ok(req: &Request, st: &AppState) -> bool {
    if session_cookie_ok(req.headers(), st) {
        return true;
    }
    let bearer = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    if bearer.is_some_and(|b| constant_eq(b, &st.token)) {
        return true;
    }
    let x_token = req
        .headers()
        .get("x-unilang-token")
        .and_then(|v| v.to_str().ok());
    if x_token.is_some_and(|t| constant_eq(t, &st.token)) {
        return true;
    }
    // EventSource 与浏览器文件下载不能带自定义请求头：允许用查询参数传令牌。
    let path = req.uri().path();
    (path == "/api/events" || path.ends_with("/events") || path.ends_with("/export-zip"))
        && req
            .uri()
            .query()
            .and_then(|q| q.split('&').find_map(|kv| kv.strip_prefix("token=")))
            .is_some_and(|t| constant_eq(t, &st.token))
}

fn constant_eq(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |acc, (x, y)| acc | (x ^ y))
            == 0
}

async fn guard(State(st): S, req: Request, next: Next) -> Response {
    st.last_activity
        .store(crate::now(), std::sync::atomic::Ordering::Relaxed);
    if !host_ok(req.headers(), st.port, st.server_mode) {
        return ApiError(
            StatusCode::FORBIDDEN,
            "只接受 127.0.0.1 / localhost 访问".into(),
        )
        .into_response();
    }
    if !origin_ok(req.headers(), st.port, st.server_mode) {
        return ApiError(StatusCode::FORBIDDEN, "跨站请求被拒绝".into()).into_response();
    }
    let path = req.uri().path();
    if path == "/api/health" || path == "/api/auth/login" || path == "/api/auth/logout" {
        return next.run(req).await;
    }
    if path == "/api/session" {
        // 本机无密码模式只给同源页面发令牌；启用了密码保护时需先通过 /api/auth/login 验证。
        if st.password.is_none() {
            let same = req
                .headers()
                .get("sec-fetch-site")
                .and_then(|v| v.to_str().ok())
                == Some("same-origin");
            if !same {
                return ApiError(
                    StatusCode::FORBIDDEN,
                    "令牌只发给本服务自己的页面；本机工具请读 server.json".into(),
                )
                .into_response();
            }
        }
        return next.run(req).await;
    }
    if !token_ok(&req, &st) {
        return ApiError(StatusCode::UNAUTHORIZED, "缺少或错误的令牌".into()).into_response();
    }
    next.run(req).await
}

pub(crate) fn router(st: Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/health", get(health))
        .route("/api/session", get(session))
        .route("/api/auth/login", post(auth_login))
        .route("/api/auth/logout", post(auth_logout))
        .route("/api/auth/logout-all", post(auth_logout_all))
        .route("/api/cloud/pull", get(cloud_pull))
        .route(
            "/api/cloud/push",
            post(cloud_push).layer(DefaultBodyLimit::max(50 * 1024 * 1024)),
        )
        .route("/api/sync/status", get(sync_status))
        .route("/api/sync/login", post(sync_login))
        .route("/api/sync/logout", post(sync_logout))
        .route("/api/sync/now", post(sync_now))
        .route(
            "/api/feedback/submit",
            post(feedback_submit).layer(DefaultBodyLimit::max(8 * 1024 * 1024)),
        )
        .route("/api/feedback/status/{id}", get(feedback_status))
        .route("/api/overview", get(overview))
        .route("/api/mods/detect-folder", post(detect_mod_folder))
        .route(
            "/api/mods/import-zip",
            post(import_mod_zip).layer(DefaultBodyLimit::max(100 * 1024 * 1024)),
        )
        .route("/api/mods/{id}/export-zip", get(export_mod_zip))
        .route("/api/mods/{id}", get(mod_detail))
        .route(
            "/api/mods/{id}/brief",
            get(mod_brief_get).put(mod_brief_put),
        )
        .route(
            "/api/mods/{id}/brief/fetch-steam",
            post(mod_brief_fetch_steam),
        )
        .route("/api/games/{id}/brief", axum::routing::put(game_brief_put))
        .route(
            "/api/games/{id}/brief/fetch-steam",
            post(game_brief_fetch_steam),
        )
        .route("/api/mods/{id}/units", get(units))
        .route("/api/units/{id}", get(unit_detail).put(unit_edit))
        .route("/api/units/{id}/review", post(unit_review))
        .route("/api/units/{id}/finalize", post(unit_finalize))
        .route("/api/units/{id}/doubt", post(unit_doubt))
        .route("/api/units/{id}/check", post(unit_check))
        .route("/api/units/{id}/adopt-baseline", post(unit_adopt_baseline))
        .route("/api/units/{id}/ignore", post(unit_ignore))
        .route("/api/units/{id}/sync-siblings", post(unit_sync_siblings))
        .route("/api/units/{id}/prompt", get(unit_prompt))
        .route("/api/units/{id}/assist", post(unit_assist))
        .route("/api/units/{id}/note", axum::routing::put(unit_note_put))
        .route("/api/concordance", get(concordance_search))
        .route("/api/quick-translate", post(quick_translate))
        .route("/api/global/replace/preview", post(global_replace_preview))
        .route("/api/global/replace/apply", post(global_replace_apply))
        .route("/api/mods/{id}/compare", get(mod_compare))
        .route("/api/mods/{id}/lint-summary", get(mod_lint_summary))
        .route("/api/mods/{id}/unit-ids", get(units_ids))
        .route("/api/mods/{id}/bulk", post(mod_bulk))
        .route("/api/mods/{id}/replace/preview", post(mod_replace_preview))
        .route("/api/mods/{id}/replace/apply", post(mod_replace_apply))
        .route("/api/undo/{id}", post(undo_batch))
        .route("/api/mods/{id}/paratranz/import", post(paratranz_import))
        .route(
            "/api/mods/{id}/versions",
            get(versions_list).post(version_add),
        )
        .route("/api/mods/{id}/versions/preview", post(version_preview))
        .route("/api/mods/{id}/versions/activate", post(version_activate))
        .route(
            "/api/mods/{id}/versions/{vid}",
            axum::routing::put(version_rename).delete(version_delete),
        )
        .route("/api/mods/{id}/versions/{vid}/reload", post(version_reload))
        .route("/api/mods/{id}/changelog", get(mod_changelog))
        .route("/api/terms", get(terms_list).post(terms_put))
        .route("/api/terms/import", post(terms_import))
        .route("/api/terms/export", get(terms_export))
        .route("/api/terms/{id}", axum::routing::delete(terms_delete))
        .route("/api/terms/{id}/approve", post(terms_approve))
        .route(
            "/api/mods/{id}/terms/ai-extract",
            post(mod_terms_ai_extract),
        )
        .route("/api/mods/{id}/terms/frequent", get(mod_terms_frequent))
        .route("/api/tm/search", get(tm_search))
        .route("/api/jobs", get(jobs_list).post(jobs_submit))
        .route("/api/jobs/{id}", get(job_get))
        .route("/api/jobs/{id}/cancel", post(job_cancel))
        .route("/api/events", get(events))
        .route("/api/games", get(games))
        .route("/api/games/{id}/mods", get(game_mods))
        .route("/api/games/{id}/exclude", axum::routing::put(game_exclude))
        .route("/api/games/{id}/play/preview", get(play_preview))
        .route(
            "/api/games/{id}/retranslate-doubt",
            post(game_retranslate_doubt),
        )
        .route("/api/qa/rescan", post(qa_rescan))
        .route("/api/mods/{id}/translate", post(mod_translate_submit))
        .route("/api/engines", get(engines))
        .route("/api/engines/local-status", get(engines_local))
        .route("/api/engines/models", post(engines_models))
        .route("/api/engines/ping", post(engines_ping))
        .route("/api/engines/order", post(engines_order))
        .route("/api/engines/test", post(engine_test))
        .route(
            "/api/engines/{id}",
            axum::routing::put(engine_put).delete(engine_delete),
        )
        .route("/api/advice", get(advice))
        .route(
            "/api/mods/{id}/translate/estimate",
            post(translate_estimate),
        )
        .route("/api/settings", get(settings_get).put(settings_put))
        .route("/api/system/diagnostics", get(system_diagnostics))
        .route("/api/system/backup", post(system_backup))
        .route("/api/system/pick-path", post(system_pick_path))
        .route(
            "/api/v1/translate/preview",
            post(crate::ecosystem::v1_translate_preview),
        )
        .route(
            "/api/v1/translate/sync",
            post(crate::ecosystem::v1_translate_sync),
        )
        .route(
            "/api/v1/units/translate",
            post(crate::ecosystem::v1_units_translate)
                .layer(DefaultBodyLimit::max(32 * 1024 * 1024)),
        )
        .route(
            "/api/v1/terms/import",
            post(crate::ecosystem::v1_terms_import).layer(DefaultBodyLimit::max(8 * 1024 * 1024)),
        )
        .route(
            "/api/v1/tm/import",
            post(crate::ecosystem::v1_tm_import).layer(DefaultBodyLimit::max(32 * 1024 * 1024)),
        )
        .route("/api/v1/jobs/{jobId}", get(crate::ecosystem::v1_job_get))
        .route(
            "/api/v1/jobs/{jobId}/events",
            get(crate::ecosystem::v1_job_events),
        )
        .route(
            "/api/v1/jobs/{jobId}/cancel",
            post(crate::ecosystem::v1_job_cancel),
        )
        .route_layer(middleware::from_fn_with_state(st, guard))
        .fallback(|| async { ApiError(StatusCode::NOT_FOUND, "没有这个接口".into()) })
}

// ───────────────────────────── 基础 ─────────────────────────────

async fn health() -> Json<Value> {
    Json(json!({ "ok": true, "version": env!("CARGO_PKG_VERSION") }))
}

async fn system_diagnostics(State(st): S) -> R<Value> {
    let v = db_read(&st, move |s, app| {
        Ok(crate::diag::build_diagnostics(
            s,
            &app.db_path,
            &app.engines_path,
            &app.data_dir,
        ))
    })
    .await?;
    Ok(Json(v))
}

async fn system_backup(State(st): S) -> R<Value> {
    let v = db(&st, move |s, app| {
        Ok(crate::diag::create_manual_backup(s, &app.data_dir)?)
    })
    .await?;
    Ok(Json(v))
}

#[derive(Deserialize)]
#[cfg_attr(not(feature = "desktop-dialogs"), allow(dead_code))]
struct PickPathBody {
    /// `"folder"` 或 `"file"`（默认 `"folder"`）。
    #[serde(default)]
    kind: String,
    title: Option<String>,
    #[serde(default)]
    extensions: Vec<String>,
}

async fn system_pick_path(Json(b): Json<PickPathBody>) -> R<Value> {
    #[cfg(feature = "desktop-dialogs")]
    {
        let path = tokio::task::spawn_blocking(move || {
            let mut dlg = rfd::FileDialog::new();
            if let Some(t) = b.title.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                dlg = dlg.set_title(t);
            }
            if b.kind == "file" {
                if !b.extensions.is_empty() {
                    let refs: Vec<&str> = b.extensions.iter().map(String::as_str).collect();
                    dlg = dlg.add_filter("支持的文件", &refs);
                }
                dlg.pick_file()
            } else {
                dlg.pick_folder()
            }
        })
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        Ok(Json(json!({
            "path": path.map(|p| p.to_string_lossy().into_owned())
        })))
    }
    #[cfg(not(feature = "desktop-dialogs"))]
    {
        let _ = b;
        Ok(Json(json!({ "path": Value::Null, "unsupported": true })))
    }
}

async fn session(State(st): S, headers: HeaderMap) -> Json<Value> {
    let auth_required = st.password.is_some();
    let authenticated = !auth_required || session_cookie_ok(&headers, &st);
    let can_pick_path = cfg!(feature = "desktop-dialogs") && !st.server_mode;
    if authenticated {
        Json(json!({
            "token": st.token,
            "auth_required": auth_required,
            "authenticated": true,
            "server_mode": st.server_mode,
            "can_pick_path": can_pick_path,
        }))
    } else {
        Json(json!({
            "auth_required": true,
            "authenticated": false,
            "server_mode": st.server_mode,
            "can_pick_path": false,
        }))
    }
}

#[derive(Deserialize)]
struct LoginBody {
    password: String,
}

async fn auth_login(
    State(st): S,
    headers: HeaderMap,
    Json(b): Json<LoginBody>,
) -> Result<Response, ApiError> {
    let Some(expected) = st.password.as_deref() else {
        return Ok(Json(json!({ "ok": true, "token": st.token })).into_response());
    };
    let ip = client_ip(&headers);
    let now_ts = crate::now();
    {
        let mut map = st
            .login_fails
            .lock()
            .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "锁异常".into()))?;
        map.retain(|_, v| {
            v.retain(|&t| now_ts - t < 300);
            !v.is_empty()
        });
        if map.get(&ip).is_some_and(|v| v.len() >= 10) {
            return Err(ApiError(
                StatusCode::TOO_MANY_REQUESTS,
                "当前 IP 登录尝试过于频繁，请 5 分钟后再试".into(),
            ));
        }
    }
    if !verify_password(b.password.trim(), expected) {
        if let Ok(mut map) = st.login_fails.lock() {
            map.entry(ip).or_default().push(now_ts);
        }
        return Err(ApiError(StatusCode::UNAUTHORIZED, "密码错误".into()));
    }
    if let Ok(mut map) = st.login_fails.lock() {
        map.remove(&ip);
    }
    let ua = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_owned();
    let sid = st
        .sessions
        .lock()
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "会话锁异常".into()))?
        .create(ua)
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let is_https = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|p| p.eq_ignore_ascii_case("https"));
    let cookie = format!(
        "unilang_session={sid}; Path=/; HttpOnly; SameSite=Lax; Max-Age=2592000{}",
        if is_https { "; Secure" } else { "" }
    );
    let mut resp = Json(json!({ "ok": true, "token": st.token })).into_response();
    if let Ok(v) = HeaderValue::from_str(&cookie) {
        resp.headers_mut().insert(header::SET_COOKIE, v);
    }
    Ok(resp)
}

async fn auth_logout(State(st): S, headers: HeaderMap) -> Response {
    if let Some(sid) = cookie_value(&headers, "unilang_session")
        && let Ok(mut sessions) = st.sessions.lock()
    {
        sessions.revoke(sid);
    }
    let mut resp = Json(json!({ "ok": true })).into_response();
    resp.headers_mut().insert(
        header::SET_COOKIE,
        HeaderValue::from_static("unilang_session=; Path=/; HttpOnly; SameSite=Lax; Max-Age=0"),
    );
    resp
}

async fn auth_logout_all(State(st): S) -> R<Value> {
    let revoked = st
        .sessions
        .lock()
        .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "会话锁异常".into()))?
        .revoke_all();
    Ok(Json(json!({ "ok": true, "revoked": revoked })))
}

fn safe_slug(raw: &str) -> String {
    let s: String = raw
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .take(48)
        .collect();
    if s.trim_matches('_').is_empty() {
        "mod".into()
    } else {
        s
    }
}

/// 浏览器上传 Mod 压缩包（ZIP）：防 Zip Slip / Zip Bomb 解压到 data_dir/uploads 后提交导入任务。
async fn import_mod_zip(State(st): S, mut mp: Multipart) -> R<Value> {
    let mut zip_bytes: Option<Vec<u8>> = None;
    let mut file_name = String::from("mod.zip");
    let mut game_opt: Option<String> = None;
    let mut name_opt: Option<String> = None;

    while let Some(field) = mp
        .next_field()
        .await
        .map_err(|e| ApiError(StatusCode::BAD_REQUEST, format!("读取上传数据失败：{e}")))?
    {
        let fname = field.name().unwrap_or("").to_owned();
        match fname.as_str() {
            "file" => {
                if let Some(n) = field.file_name() {
                    file_name = n.to_owned();
                }
                let bytes = field.bytes().await.map_err(|e| {
                    ApiError(StatusCode::BAD_REQUEST, format!("读取压缩包失败：{e}"))
                })?;
                zip_bytes = Some(bytes.to_vec());
            }
            "game" => {
                if let Ok(s) = field.text().await {
                    let t = s.trim();
                    if !t.is_empty() {
                        game_opt = Some(t.to_owned());
                    }
                }
            }
            "name" => {
                if let Ok(s) = field.text().await {
                    let t = s.trim();
                    if !t.is_empty() {
                        name_opt = Some(t.to_owned());
                    }
                }
            }
            _ => {}
        }
    }

    let bytes = zip_bytes.filter(|b| !b.is_empty()).ok_or_else(|| {
        ApiError(
            StatusCode::BAD_REQUEST,
            "请先选择要上传的 .zip 压缩包".into(),
        )
    })?;
    let data_dir = st.data_dir.clone();
    let reg = st.reg.clone();
    let stem = std::path::Path::new(&file_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("mod")
        .to_owned();
    let mod_name = name_opt.unwrap_or_else(|| stem.clone());

    let (root, game_id, game_name) = tokio::task::spawn_blocking(move || -> Result<_, ApiError> {
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes))
            .map_err(|e| ApiError(StatusCode::BAD_REQUEST, format!("无法解析 ZIP 文件：{e}")))?;
        const MAX_FILES: usize = 2000;
        const MAX_UNCOMPRESSED: u64 = 200 * 1024 * 1024;
        if archive.len() > MAX_FILES {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                format!("压缩包内文件过多（上限 {MAX_FILES} 个）"),
            ));
        }
        let dest = data_dir
            .join("uploads")
            .join(format!("{}_{}", crate::now(), safe_slug(&stem)));
        std::fs::create_dir_all(&dest).map_err(|e| {
            ApiError(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("创建上传目录失败：{e}"),
            )
        })?;

        let mut total_written: u64 = 0;
        for i in 0..archive.len() {
            let mut entry = archive.by_index(i).map_err(|e| {
                ApiError(StatusCode::BAD_REQUEST, format!("读取压缩包条目失败：{e}"))
            })?;
            let Some(rel) = entry.enclosed_name() else {
                continue;
            };
            let out_path = dest.join(&rel);
            if entry.is_dir() {
                std::fs::create_dir_all(&out_path).ok();
                continue;
            }
            if let Some(p) = out_path.parent() {
                std::fs::create_dir_all(p).ok();
            }
            let mut out = std::fs::File::create(&out_path).map_err(|e| {
                ApiError(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("解压写入失败：{e}"),
                )
            })?;
            let mut limited = std::io::Read::take(&mut entry, MAX_UNCOMPRESSED - total_written + 1);
            let n = std::io::copy(&mut limited, &mut out).map_err(|e| {
                ApiError(StatusCode::INTERNAL_SERVER_ERROR, format!("解压失败：{e}"))
            })?;
            total_written += n;
            if total_written > MAX_UNCOMPRESSED {
                let _ = std::fs::remove_dir_all(&dest);
                return Err(ApiError(
                    StatusCode::BAD_REQUEST,
                    "解压体积超过 200 MB 上限，已中止".into(),
                ));
            }
        }

        // 若压缩包最外层只有单个目录，自动解包一层作为 Mod 根目录。
        let mut root = dest.clone();
        if let Ok(rd) = std::fs::read_dir(&dest) {
            let entries: Vec<_> = rd.filter_map(Result::ok).collect();
            if entries.len() == 1 && entries[0].path().is_dir() {
                root = entries[0].path();
            }
        }

        let (gid, gname) = if let Some(g) = game_opt {
            let prof = reg
                .get(&g)
                .map_err(|e| ApiError(StatusCode::BAD_REQUEST, e.to_string()))?;
            (prof.id.clone(), prof.name.clone())
        } else {
            let mut best: Option<(String, String, usize)> = None;
            for prof in reg.all() {
                if let Ok(found) = prof.discover(&root)
                    && !found.is_empty()
                {
                    let n = found.len();
                    if best.as_ref().is_none_or(|b| n > b.2) {
                        best = Some((prof.id.clone(), prof.name.clone(), n));
                    }
                }
            }
            best.map(|(id, name, _)| (id, name)).ok_or_else(|| {
                let _ = std::fs::remove_dir_all(&dest);
                ApiError(
                    StatusCode::BAD_REQUEST,
                    "未能从压缩包内识别出可翻译的 Mod 文本，请手动选择游戏后重试".into(),
                )
            })?
        };
        Ok((root, gid, gname))
    })
    .await
    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;

    let root_str = root.to_string_lossy().into_owned();
    let job = st.runner.submit(
        JobKind::Import {
            game: game_id.clone(),
            root: root_str.clone(),
            name: Some(mod_name),
        },
        false,
    );
    Ok(Json(json!({
        "job": job,
        "game_id": game_id,
        "game_name": game_name,
        "root": root_str,
    })))
}

#[derive(Deserialize)]
struct ExportZipQuery {
    #[serde(default)]
    keep_newlines: bool,
}

/// 打包下载某个 Mod 的全部中文译文（ZIP）。
async fn export_mod_zip(
    State(st): S,
    Path(mod_id): Path<i64>,
    Query(q): Query<ExportZipQuery>,
) -> Result<Response, ApiError> {
    let (filename, zip_bytes) = db(&st, move |store, app| {
        let m = store.get_mod(mod_id)?.ok_or_else(|| not_found("mod"))?;
        unilang_ops::deliver::ensure_has_text(store, mod_id)?;
        let tmp = tempfile::tempdir()
            .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        let opts = unilang_ops::deliver::MirrorOptions {
            out: unilang_ops::deliver::MirrorOut::Dir(tmp.path().to_path_buf()),
            escape_newlines: !q.keep_newlines,
            deliver: false,
            note: None,
        };
        let prof = app
            .reg
            .get(&m.game_id)
            .map_err(|e| ApiError(StatusCode::BAD_REQUEST, e.to_string()))?;
        unilang_ops::deliver::export_mirror(store, prof, mod_id, &opts)?;

        let mut buf = std::io::Cursor::new(Vec::<u8>::new());
        {
            let mut zw = zip::ZipWriter::new(&mut buf);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            fn walk_zip(
                base: &std::path::Path,
                dir: &std::path::Path,
                zw: &mut zip::ZipWriter<&mut std::io::Cursor<Vec<u8>>>,
                options: zip::write::SimpleFileOptions,
            ) -> Result<(), ApiError> {
                for entry in std::fs::read_dir(dir)
                    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?
                {
                    let entry = entry
                        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
                    let p = entry.path();
                    if p.is_dir() {
                        walk_zip(base, &p, zw, options)?;
                    } else if p.is_file() {
                        let rel = p
                            .strip_prefix(base)
                            .unwrap_or(&p)
                            .to_string_lossy()
                            .replace('\\', "/");
                        zw.start_file(&rel, options).map_err(|e| {
                            ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
                        })?;
                        let data = std::fs::read(&p).map_err(|e| {
                            ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
                        })?;
                        std::io::Write::write_all(zw, &data).map_err(|e| {
                            ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
                        })?;
                    }
                }
                Ok(())
            }
            walk_zip(tmp.path(), tmp.path(), &mut zw, options)?;
            zw.finish()
                .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
        }
        let fname = format!("{}_zh.zip", safe_slug(&m.name));
        Ok((fname, buf.into_inner()))
    })
    .await?;

    let mut resp = zip_bytes.into_response();
    let h = resp.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/zip"),
    );
    if let Ok(v) = HeaderValue::from_str(&format!("attachment; filename=\"{filename}\"")) {
        h.insert(header::CONTENT_DISPOSITION, v);
    }
    Ok(resp)
}

#[derive(Serialize)]
struct ModRowDto {
    id: i64,
    game_id: String,
    name: String,
    root: String,
    counts: StateCounts,
    status: ModStatus,
    percent: f64,
    doubt: u64,
    /// 原文字符数：全部 / 还要翻的。
    chars: u64,
    chars_todo: u64,
    workshop_id: Option<u64>,
    title: Option<String>,
    remote_time_updated: Option<i64>,
    last_checked: Option<i64>,
}

fn mod_rows(store: &Store) -> Result<Vec<ModRowDto>, ApiError> {
    let mut out = Vec::new();
    for m in unilang_ops::status(store)? {
        let src = store.mod_source(m.id)?;
        let active = m.counts.active().max(1) as f64;
        // 草稿也算「有译文」：进度条反映可用程度，状态字段反映审校程度。
        let with_text = (m.counts.active() - m.counts.untranslated) as f64;
        let (chars, chars_todo) = store.char_counts(m.id)?;
        out.push(ModRowDto {
            chars,
            chars_todo,
            id: m.id,
            game_id: m.game_id,
            name: m.name,
            root: m.root,
            percent: (with_text * 1000.0 / active).round() / 10.0,
            counts: m.counts,
            status: m.status,
            doubt: store.doubt_count(m.id)?,
            workshop_id: src.as_ref().and_then(|s| s.workshop_id),
            title: src.as_ref().and_then(|s| s.title.clone()),
            remote_time_updated: src.as_ref().and_then(|s| s.remote_time_updated),
            last_checked: src.as_ref().and_then(|s| s.last_checked),
        });
    }
    Ok(out)
}

async fn overview(State(st): S) -> R<Value> {
    let v = db_read(&st, |s, app| {
        let mods = mod_rows(s)?;
        let jobs = app.runner.jobs.lock().expect("任务表锁").all();
        let running = jobs
            .iter()
            .filter(|j| {
                matches!(
                    j.state,
                    crate::jobs::JobState::Queued | crate::jobs::JobState::Running
                )
            })
            .count();
        let games: Vec<Value> = app
            .reg
            .all()
            .map(|p| json!({ "id": p.id, "name": p.name }))
            .collect();
        Ok(json!({
            "mods": mods,
            "tm_count": s.tm_count()?,
            "jobs_active": running,
            "recent_jobs": jobs.iter().rev().take(10).collect::<Vec<_>>(),
            "games": games,
        }))
    })
    .await?;
    Ok(Json(v))
}

// ───────────────────────────── mod 与条目 ─────────────────────────────

async fn mod_detail(State(st): S, Path(id): Path<i64>) -> R<Value> {
    let v = db_read(&st, move |s, _| {
        let m = s.get_mod(id)?.ok_or_else(|| not_found("mod"))?;
        let row = mod_rows(s)?.into_iter().find(|r| r.id == id);
        let resources: Vec<Value> = s
            .resources(id)?
            .into_iter()
            .map(|r| json!({ "id": r.id, "source": r.source_path, "target": r.target_path, "format": r.format, "target_lang": r.target_lang, "working_path": r.working_path, "baseline": s.baseline_count(r.id).unwrap_or(0) }))
            .collect();
        let versions: Vec<Value> = s
            .mod_versions(id)?
            .into_iter()
            .rev()
            .take(20)
            .map(|v| json!({ "id": v.id, "detected_at": v.detected_at, "time_updated": v.time_updated, "added": v.added, "changed": v.changed, "removed": v.removed }))
            .collect();
        let brief = s.mod_brief(id)?;
        let workshop_id = s.mod_source(id)?.and_then(|ms| ms.workshop_id);
        Ok(json!({ "mod": { "id": m.id, "game_id": m.game_id, "name": m.name, "root": m.root, "brief": brief, "workshop_id": workshop_id }, "summary": row, "resources": resources, "versions": versions }))
    })
    .await?;
    Ok(Json(v))
}

#[derive(Serialize)]
struct UnitDto {
    id: i64,
    resource: String,
    key: String,
    source: String,
    text: Option<String>,
    state: UState,
    locked: bool,
    doubt: bool,
    origin: Option<String>,
    updated_at: Option<i64>,
    baseline: Option<String>,
    /// 和基线比：same / modified / no_baseline / baseline_only。
    diff: Option<&'static str>,
    /// 告警条数（只在列表里算）。
    lint: usize,
    /// 额外版本列：版本 → 译文。
    #[serde(skip_serializing_if = "Option::is_none")]
    extra: Option<std::collections::BTreeMap<String, Option<String>>>,
}

impl From<UnitView> for UnitDto {
    fn from(v: UnitView) -> Self {
        let diff = unilang_ops::layers::diff(v.text.as_deref(), v.baseline.as_deref(), true)
            .map(|d| d.as_str());
        UnitDto {
            id: v.unit_id,
            resource: v.resource,
            key: v.key,
            source: v.source,
            text: v.text,
            state: v.status.state,
            locked: v.status.locked,
            doubt: v.status.doubt,
            origin: v.origin,
            updated_at: v.updated_at,
            diff,
            baseline: v.baseline,
            lint: 0,
            extra: None,
        }
    }
}

#[derive(Deserialize, Clone, Default)]
struct UnitsQuery {
    /// 逗号分隔的状态。
    state: Option<String>,
    q: Option<String>,
    doubt: Option<bool>,
    resource: Option<i64>,
    offset: Option<usize>,
    limit: Option<usize>,
    /// 游标分页锚点（优先于 offset，大 Mod 深分页恒定 O(log N)）。
    cursor: Option<String>,
    /// 和基线的差异：modified / no_baseline / baseline_only / same。
    diff: Option<String>,
    /// 只看有告警的。
    lint: Option<bool>,
    /// 标点和空白差异也算修订。
    strict: Option<bool>,
    /// 和哪个版本比：base（默认）/ d:last / v:<id>。
    cmp: Option<String>,
    /// 额外返回哪些版本的译文（逗号分隔），给列表多出的列用。
    cols: Option<String>,
    /// 仅看指定告警类型（逗号分隔）。
    lint_kinds: Option<String>,
}

fn parse_ref(s: Option<&str>) -> Result<Option<unilang_ops::versions::Ref>, ApiError> {
    match s.map(str::trim).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(s) => unilang_ops::versions::Ref::parse(s)
            .map(Some)
            .ok_or_else(|| ApiError(StatusCode::BAD_REQUEST, format!("未知版本 `{s}`"))),
    }
}

/// 列表查询参数 → 筛选条件（列表、批量操作、查找替换共用同一套筛选语义）。
fn review_filter(q: &UnitsQuery) -> Result<unilang_ops::layers::ReviewFilter, ApiError> {
    let mut states = Vec::new();
    for part in q
        .state
        .as_deref()
        .unwrap_or("")
        .split(',')
        .map(str::trim)
        .filter(|p| !p.is_empty())
    {
        states.push(
            UState::parse(part)
                .ok_or_else(|| ApiError(StatusCode::BAD_REQUEST, format!("未知状态 `{part}`")))?,
        );
    }
    let diff = match q.diff.as_deref().filter(|d| !d.is_empty()) {
        Some(d) => Some(
            unilang_ops::layers::Diff::parse(d)
                .ok_or_else(|| ApiError(StatusCode::BAD_REQUEST, format!("未知差异类型 `{d}`")))?,
        ),
        None => None,
    };
    Ok(unilang_ops::layers::ReviewFilter {
        base: UnitFilter {
            states,
            doubt_only: q.doubt.unwrap_or(false),
            query: q.q.clone(),
            resource_id: q.resource,
            offset: q.offset.unwrap_or(0),
            limit: q.limit.unwrap_or(100),
            after: q
                .cursor
                .as_deref()
                .and_then(unilang_store::UnitCursor::decode),
        },
        diff,
        lint: q.lint.unwrap_or(false),
        lint_kinds: q
            .lint_kinds
            .as_deref()
            .unwrap_or("")
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect(),
        loose: !q.strict.unwrap_or(false),
        against: parse_ref(q.cmp.as_deref())?,
    })
}

/// 筛选条件命中的全部条目 id（不分页）。
fn filter_ids(
    s: &Store,
    app: &AppState,
    mod_id: i64,
    q: &UnitsQuery,
) -> Result<Vec<i64>, ApiError> {
    let mut rf = review_filter(q)?;
    rf.base.offset = 0;
    rf.base.limit = 0;
    Ok(unilang_ops::layers::browse(s, &app.reg, mod_id, &rf)?
        .items
        .into_iter()
        .map(|i| i.unit.unit_id)
        .collect())
}

/// 批量操作的目标：显式勾选的 id，或「当前筛选的全部」。
#[derive(Deserialize)]
struct Target {
    ids: Option<Vec<i64>>,
    query: Option<UnitsQuery>,
}

fn target_ids(s: &Store, app: &AppState, mod_id: i64, t: &Target) -> Result<Vec<i64>, ApiError> {
    match (&t.ids, &t.query) {
        (Some(ids), _) => Ok(ids.clone()),
        (None, Some(q)) => filter_ids(s, app, mod_id, q),
        (None, None) => Err(ApiError(
            StatusCode::BAD_REQUEST,
            "要给出 ids 或 query".into(),
        )),
    }
}

fn bulk_json(r: &unilang_ops::bulk::BulkReport) -> Value {
    let skipped: Vec<Value> = r
        .skipped
        .iter()
        .take(50)
        .map(|(id, why)| json!({ "id": id, "reason": why }))
        .collect();
    json!({ "done": r.done, "skipped": r.skipped.len(), "skipped_items": skipped, "batch": r.batch })
}

#[derive(Deserialize)]
struct BulkBody {
    /// review / finalize / doubt / undoubt / adopt_baseline
    action: String,
    #[serde(flatten)]
    target: Target,
}

async fn mod_bulk(State(st): S, Path(id): Path<i64>, Json(b): Json<BulkBody>) -> R<Value> {
    use unilang_ops::bulk::Action;
    let action = match b.action.as_str() {
        "review" => Action::Review,
        "finalize" => Action::Finalize,
        "doubt" => Action::Doubt(true),
        "undoubt" => Action::Doubt(false),
        "adopt_baseline" => Action::AdoptBaseline,
        "autofix" => Action::Autofix,
        "format_cjk" => Action::FormatCjk,
        "to_hans" => Action::ConvertZh { traditional: false },
        "to_hant" => Action::ConvertZh { traditional: true },
        other => {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                format!("未知操作 `{other}`"),
            ));
        }
    };
    let v = db(&st, move |s, app| {
        let ids = target_ids(s, app, id, &b.target)?;
        let r = unilang_ops::bulk::apply(s, &app.reg, id, &ids, action)?;
        Ok(bulk_json(&r))
    })
    .await?;
    st.runner.notify_changed(Some(id));
    Ok(Json(v))
}

#[derive(Deserialize)]
struct PathBody {
    path: String,
}

/// 从 ParaTranz 下载的 JSON（文件或文件夹）导入译文。整次是一个撤销批次。
async fn paratranz_import(State(st): S, Path(id): Path<i64>, Json(b): Json<PathBody>) -> R<Value> {
    let v = db(&st, move |s, app| {
        s.get_mod(id)?.ok_or_else(|| not_found("mod"))?;
        let path = b.path.trim().trim_matches('"').to_owned();
        let r = unilang_ops::paratranz::import(s, &app.reg, id, std::path::Path::new(&path))?;
        let failed: Vec<Value> = r.failed.iter().take(20).map(|(k, e)| json!({ "key": k, "error": e })).collect();
        Ok(json!({ "files": r.files, "updated": r.updated, "reviewed": r.reviewed, "unchanged": r.unchanged, "stale": r.stale, "unknown": r.unknown, "failed": failed, "batch": r.batch }))
    })
    .await?;
    st.runner.notify_changed(Some(id));
    Ok(Json(v))
}

#[derive(Deserialize)]
struct ReplaceBody {
    find: String,
    #[serde(default)]
    replace: String,
    #[serde(default)]
    regex: bool,
    #[serde(default)]
    ignore_case: bool,
    #[serde(flatten)]
    target: Target,
}

impl ReplaceBody {
    fn spec(&self) -> unilang_ops::bulk::ReplaceSpec {
        unilang_ops::bulk::ReplaceSpec {
            find: self.find.clone(),
            replace: self.replace.clone(),
            regex: self.regex,
            ignore_case: self.ignore_case,
        }
    }
}

async fn mod_replace_preview(
    State(st): S,
    Path(id): Path<i64>,
    Json(b): Json<ReplaceBody>,
) -> R<Value> {
    let v = db_read(&st, move |s, app| {
        let ids = target_ids(s, app, id, &b.target)?;
        let (total, hits) = unilang_ops::bulk::replace_preview(s, &ids, &b.spec(), 500)?;
        let items: Vec<Value> = hits
            .into_iter()
            .map(|h| json!({ "id": h.unit_id, "key": h.key, "old": h.old, "new": h.new, "locked": h.locked }))
            .collect();
        Ok(json!({ "total": total, "items": items }))
    })
    .await?;
    Ok(Json(v))
}

#[derive(Deserialize)]
struct GlobalReplacePreviewBody {
    find: String,
    #[serde(default)]
    replace: String,
    #[serde(default)]
    regex: bool,
    #[serde(default)]
    ignore_case: bool,
}

#[derive(Deserialize)]
struct GlobalReplaceItem {
    mod_id: i64,
    unit_id: i64,
}

#[derive(Deserialize)]
struct GlobalReplaceApplyBody {
    find: String,
    #[serde(default)]
    replace: String,
    #[serde(default)]
    regex: bool,
    #[serde(default)]
    ignore_case: bool,
    items: Vec<GlobalReplaceItem>,
}

async fn global_replace_preview(State(st): S, Json(b): Json<GlobalReplacePreviewBody>) -> R<Value> {
    let v = db_read(&st, move |s, _| {
        let spec = unilang_ops::bulk::ReplaceSpec {
            find: b.find,
            replace: b.replace,
            regex: b.regex,
            ignore_case: b.ignore_case,
        };
        let (total, hits) = unilang_ops::bulk::global_replace_preview(s, &spec, 500)?;
        let items: Vec<Value> = hits
            .into_iter()
            .map(|h| {
                json!({
                    "mod_id": h.mod_id,
                    "mod_name": h.mod_name,
                    "id": h.unit_id,
                    "key": h.key,
                    "old": h.old,
                    "new": h.new,
                    "locked": h.locked,
                })
            })
            .collect();
        Ok(json!({ "total": total, "items": items }))
    })
    .await?;
    Ok(Json(v))
}

async fn global_replace_apply(State(st): S, Json(b): Json<GlobalReplaceApplyBody>) -> R<Value> {
    let v = db(&st, move |s, app| {
        let spec = unilang_ops::bulk::ReplaceSpec {
            find: b.find,
            replace: b.replace,
            regex: b.regex,
            ignore_case: b.ignore_case,
        };
        let pairs: Vec<(i64, i64)> = b.items.into_iter().map(|i| (i.mod_id, i.unit_id)).collect();
        let reports = unilang_ops::bulk::global_replace_apply(s, &app.reg, &pairs, &spec)?;
        let done: usize = reports.iter().map(|(_, r)| r.done).sum();
        let batches: Vec<i64> = reports.iter().filter_map(|(_, r)| r.batch).collect();
        Ok(json!({ "done": done, "mods": reports.len(), "batches": batches }))
    })
    .await?;
    st.runner.notify_changed(None);
    Ok(Json(v))
}

#[derive(Deserialize)]
struct NoteBody {
    note: String,
}

async fn unit_note_put(State(st): S, Path(id): Path<i64>, Json(b): Json<NoteBody>) -> R<Value> {
    db(&st, move |s, _| {
        s.unit_view(id)?.ok_or_else(|| not_found("条目"))?;
        s.set_unit_note(id, &b.note)?;
        Ok(())
    })
    .await?;
    Ok(Json(json!({ "ok": true })))
}

async fn mod_replace_apply(
    State(st): S,
    Path(id): Path<i64>,
    Json(b): Json<ReplaceBody>,
) -> R<Value> {
    let v = db(&st, move |s, app| {
        let ids = b
            .target
            .ids
            .clone()
            .ok_or_else(|| ApiError(StatusCode::BAD_REQUEST, "替换要给出勾选的 ids".into()))?;
        let r = unilang_ops::bulk::replace_apply(s, &app.reg, id, &ids, &b.spec())?;
        Ok(bulk_json(&r))
    })
    .await?;
    st.runner.notify_changed(Some(id));
    Ok(Json(v))
}

async fn undo_batch(State(st): S, Path(batch): Path<i64>) -> R<Value> {
    let (n, mod_id) = db(&st, move |s, _| {
        let b = s.undo_batch(batch)?.ok_or_else(|| not_found("撤销记录"))?;
        if b.undone {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                "这一批已经撤销过了".into(),
            ));
        }
        Ok((s.undo_apply(batch, "ui-undo")?, b.mod_id))
    })
    .await?;
    st.runner.notify_changed(Some(mod_id));
    Ok(Json(json!({ "restored": n })))
}

fn lint_kind_label(kind: &str) -> &'static str {
    match kind {
        "placeholder" => "占位符不匹配",
        "term-forbidden" => "禁用术语",
        "term-missing" => "缺少规定术语",
        "real-newline" => "误用真换行",
        "newline-count" => "换行数量不一致",
        "repetition" => "疑似退化复读",
        "foreign-residual" => "残留未翻外文",
        "invisible-char" => "零宽/控制字符",
        "edge-whitespace" => "首尾空格缺失",
        "empty" => "译文为空",
        "same-as-source" => "与原文相同",
        _ => "其他告警",
    }
}

async fn mod_lint_summary(State(st): S, Path(id): Path<i64>) -> R<Value> {
    let v = db_read(&st, move |s, app| {
        s.get_mod(id)?.ok_or_else(|| not_found("mod"))?;
        let groups = unilang_ops::layers::lint_summary(s, &app.reg, id)?;
        let mut all_ids = std::collections::HashSet::new();
        let kinds: Vec<Value> = groups
            .into_iter()
            .map(|(kind, ids)| {
                for &u in &ids {
                    all_ids.insert(u);
                }
                let count = ids.len();
                json!({
                    "kind": kind,
                    "label": lint_kind_label(&kind),
                    "count": count,
                    "ids": ids,
                })
            })
            .collect();
        Ok(json!({ "total": all_ids.len(), "kinds": kinds }))
    })
    .await?;
    Ok(Json(v))
}

/// 选中条目的 id：「全选当前筛选」时界面要先知道有哪些。
async fn units_ids(State(st): S, Path(id): Path<i64>, Query(q): Query<UnitsQuery>) -> R<Value> {
    let v = db_read(&st, move |s, app| {
        Ok(json!({ "ids": filter_ids(s, app, id, &q)? }))
    })
    .await?;
    Ok(Json(v))
}

async fn units(State(st): S, Path(id): Path<i64>, Query(q): Query<UnitsQuery>) -> R<Value> {
    let v = db_read(&st, move |s, app| {
        let rf = review_filter(&q)?;
        let offset = rf.base.offset;
        let page = unilang_ops::layers::browse(s, &app.reg, id, &rf)?;
        // 多出的版本列：每个版本读一次全部译文。
        let mut cols: Vec<(String, std::collections::HashMap<i64, String>)> = Vec::new();
        for c in q
            .cols
            .as_deref()
            .unwrap_or("")
            .split(',')
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .take(8)
        {
            if let Some(r) = parse_ref(Some(c))? {
                cols.push((r.as_string(), unilang_ops::versions::texts(s, id, &r)?));
            }
        }
        let items: Vec<UnitDto> = page
            .items
            .into_iter()
            .map(|i| {
                let uid = i.unit.unit_id;
                let mut d = UnitDto::from(i.unit);
                d.diff = i.diff.map(|x| x.as_str());
                d.lint = i.lint.len();
                if !cols.is_empty() {
                    d.extra = Some(
                        cols.iter()
                            .map(|(k, m)| (k.clone(), m.get(&uid).cloned()))
                            .collect(),
                    );
                }
                d
            })
            .collect();
        Ok(json!({
            "total": page.total,
            "offset": offset,
            "next_cursor": page.next_cursor,
            "items": items
        }))
    })
    .await?;
    Ok(Json(v))
}

async fn unit_detail(State(st): S, Path(id): Path<i64>) -> R<Value> {
    let v = db_read(&st, move |s, app| {
        let (mod_id, _lang, view) = s.unit_view(id)?.ok_or_else(|| not_found("条目"))?;
        let m = s.get_mod(mod_id)?.ok_or_else(|| not_found("mod"))?;
        let r = s.resources(mod_id)?.into_iter().find(|r| r.id == view.resource_id).ok_or_else(|| not_found("资源"))?;
        let langs = unilang_ops::terms::Langs::new(&r.source_lang, &r.target_lang);
        let matcher = unilang_ops::terms::matcher(s, &m.game_id, Some(mod_id), &langs)?;
        let terms: Vec<Value> = matcher
            .relevant(&view.source)
            .into_iter()
            .map(|t| json!({ "source": t.source, "target": t.target, "forbidden": t.forbidden, "note": t.note }))
            .collect();
        let q = unilang_ops::tm::Query {
            source: &view.source,
            source_lang: &r.source_lang,
            target_lang: &r.target_lang,
            game_id: &m.game_id,
            key: Some(&view.key),
        };
        let tm: Vec<Value> = unilang_ops::tm::lookup(s, q, 60, 6)?
            .into_iter()
            .filter(|h| view.text.as_deref() != Some(h.hit.target.as_str()) || h.score < 100)
            .map(|h| json!({ "score": h.score, "source": h.hit.source, "target": h.hit.target, "quality": h.hit.quality, "game": h.hit.game_id, "mod": h.hit.mod_name }))
            .collect();
        let history: Vec<Value> = s
            .unit_history(id, 30)?
            .into_iter()
            .map(|(at, kind, actor, old, new)| json!({ "at": at, "kind": kind, "actor": actor, "old": old, "new": new }))
            .collect();
        let qa = match &view.text {
            Some(t) => findings_json(&unilang_ops::edit::preview(s, &app.reg, id, t)?),
            None => Vec::new(),
        };
        let source_change = s.last_source_change(id)?.filter(|_| view.status.state == unilang_core::State::NeedsReview).map(|(old, new)| json!({ "old": old, "new": new }));
        let siblings: Vec<Value> = s
            .siblings(id, 30)?
            .into_iter()
            .map(|x| json!({ "id": x.unit_id, "mod_id": x.mod_id, "mod": x.mod_name, "key": x.key, "text": x.text, "locked": x.locked }))
            .collect();
        let mut versions: Vec<Value> = s
            .unit_versions(id)?
            .into_iter()
            .map(|(vid, name, text)| json!({ "ref": format!("v:{vid}"), "name": name, "text": text }))
            .collect();
        if let Some(d) = s.last_delivery(mod_id)?
            && let Some(t) = d.units.into_iter().find(|u| u.unit_id == id).and_then(|u| u.text)
        {
            versions.insert(0, json!({ "ref": "d:last", "name": "上次交稿", "text": t }));
        }
        let related: Vec<Value> = related_for_unit(s, mod_id, &m.game_id, id, &view.key)?
            .into_iter()
            .map(|(u, er)| {
                json!({
                    "id": u.unit_id,
                    "key": u.key,
                    "role": er.role.as_str(),
                    "label": er.label,
                    "source": u.source,
                    "text": u.text,
                    "resource": u.resource,
                })
            })
            .collect();
        let neighbors: Vec<Value> = s
            .unit_neighbors(id, 2)?
            .into_iter()
            .map(|n| {
                json!({
                    "id": n.unit_id,
                    "seq": n.seq,
                    "key": n.key,
                    "source": n.source,
                    "text": n.text,
                    "dir": if n.is_before { "prev" } else { "next" },
                })
            })
            .collect();
        Ok(json!({ "unit": UnitDto::from(view), "mod_id": mod_id, "versions": versions, "terms": terms, "tm": tm, "history": history, "qa": qa, "source_change": source_change, "siblings": siblings, "related": related, "neighbors": neighbors, "placeholders": unilang_ops::edit::placeholders(s, &app.reg, id)?, "note": s.unit_note(id)? }))
    })
    .await?;
    Ok(Json(v))
}

fn findings_json(f: &[unilang_qa::Finding]) -> Vec<Value> {
    f.iter()
        .map(|x| json!({ "kind": x.kind.as_str(), "severity": x.severity.as_str(), "detail": x.detail }))
        .collect()
}

#[derive(Deserialize)]
struct EditBody {
    text: String,
}

async fn unit_edit(State(st): S, Path(id): Path<i64>, Json(b): Json<EditBody>) -> R<Value> {
    let (v, mod_id) = db(&st, move |s, app| {
        let out = unilang_ops::edit::set_text(s, &app.reg, id, &b.text, "ui")?;
        let mod_id = s.unit_view(id)?.map(|x| x.0);
        Ok((
            json!({ "unit": UnitDto::from(out.unit), "qa": findings_json(&out.findings) }),
            mod_id,
        ))
    })
    .await?;
    st.runner.notify_changed(mod_id);
    Ok(Json(v))
}

#[derive(Deserialize)]
struct IgnoreBody {
    kind: String,
    #[serde(default = "default_true")]
    on: bool,
}

fn default_true() -> bool {
    true
}

/// 忽略（或恢复）这条的某个检查项。原文变了忽略会自动失效。
async fn unit_ignore(State(st): S, Path(id): Path<i64>, Json(b): Json<IgnoreBody>) -> R<Value> {
    let (v, mod_id) = db(&st, move |s, app| {
        let (mod_id, _, view) = s.unit_view(id)?.ok_or_else(|| not_found("条目"))?;
        s.set_qa_ignored(id, &b.kind, b.on)?;
        let qa = match &view.text {
            Some(t) => findings_json(&unilang_ops::edit::preview(s, &app.reg, id, t)?),
            None => Vec::new(),
        };
        Ok((json!({ "qa": qa }), Some(mod_id)))
    })
    .await?;
    st.runner.notify_changed(mod_id);
    Ok(Json(v))
}

/// 把译文改成基线（mod 自带的旧译）。走人工编辑流程，会加锁。
async fn unit_adopt_baseline(State(st): S, Path(id): Path<i64>) -> R<Value> {
    let (v, mod_id) = db(&st, move |s, app| {
        let (mod_id, _, view) = s.unit_view(id)?.ok_or_else(|| not_found("条目"))?;
        let b = view
            .baseline
            .ok_or_else(|| ApiError(StatusCode::BAD_REQUEST, "这条没有自带译文".into()))?;
        let out = unilang_ops::edit::set_text(s, &app.reg, id, &b, "ui")?;
        Ok((
            json!({ "unit": UnitDto::from(out.unit), "qa": findings_json(&out.findings) }),
            Some(mod_id),
        ))
    })
    .await?;
    st.runner.notify_changed(mod_id);
    Ok(Json(v))
}

#[derive(Deserialize)]
struct SyncBody {
    text: String,
    /// 只同步这些条目；不给就同步全部同原文条目。
    ids: Option<Vec<i64>>,
}

/// 把同一译文写到原文完全相同的其他条目（只改译文不同的）。
async fn unit_sync_siblings(
    State(st): S,
    Path(id): Path<i64>,
    Json(b): Json<SyncBody>,
) -> R<Value> {
    let n = db(&st, move |s, app| {
        let mut n = 0;
        for sib in s.siblings(id, 200)? {
            if b.ids
                .as_ref()
                .is_some_and(|ids| !ids.contains(&sib.unit_id))
                || sib.text.as_deref() == Some(b.text.as_str())
            {
                continue;
            }
            unilang_ops::edit::set_text(s, &app.reg, sib.unit_id, &b.text, "ui-sync")?;
            n += 1;
        }
        Ok(n)
    })
    .await?;
    st.runner.notify_changed(None);
    Ok(Json(json!({ "updated": n })))
}

#[derive(Deserialize)]
struct StrictQuery {
    strict: Option<bool>,
    since_delivery: Option<bool>,
    cmp: Option<String>,
}

async fn mod_compare(State(st): S, Path(id): Path<i64>, Query(q): Query<StrictQuery>) -> R<Value> {
    let v = db_read(&st, move |s, app| {
        let against = parse_ref(q.cmp.as_deref())?;
        let c = unilang_ops::layers::counts(s, &app.reg, id, !q.strict.unwrap_or(false), against.as_ref())?;
        let working: Vec<Value> = s
            .resources(id)?
            .into_iter()
            .map(|r| json!({ "id": r.id, "source": r.source_path, "target": r.target_path, "working_path": r.working_path }))
            .collect();
        let last = s.last_delivery(id)?.map(|d| json!({ "at": d.at, "note": d.note }));
        Ok(json!({
            "same": c.same, "modified": c.modified, "no_baseline": c.no_baseline,
            "baseline_only": c.baseline_only, "lint": c.lint, "with_baseline": c.with_baseline,
            "resources": working, "last_delivery": last,
        }))
    })
    .await?;
    Ok(Json(v))
}

// ───────────────────────────── 多版本 ─────────────────────────────

async fn versions_list(
    State(st): S,
    Path(id): Path<i64>,
    Query(q): Query<StrictQuery>,
) -> R<Value> {
    let v = db_read(&st, move |s, _| {
        s.get_mod(id)?.ok_or_else(|| not_found("mod"))?;
        let items: Vec<Value> = unilang_ops::versions::list(s, id, !q.strict.unwrap_or(false))?
            .into_iter()
            .map(|v| json!({
                "ref": v.r.as_string(), "name": v.name, "kind": v.kind, "count": v.count,
                "differs": v.differs, "source_path": v.source_path, "at": v.at, "stale": v.stale,
            }))
            .collect();
        let c = s.counts(id)?;
        let mine = c.active() - c.untranslated;
        let working: Vec<Value> = s
            .resources(id)?
            .into_iter()
            .map(|r| json!({ "id": r.id, "source": r.source_path, "target": r.target_path, "working_path": r.working_path }))
            .collect();
        Ok(json!({ "items": items, "mine": { "count": mine, "reviewed": c.reviewed + c.final_, "resources": working } }))
    })
    .await?;
    Ok(Json(v))
}

#[derive(Deserialize)]
struct VersionBody {
    path: Option<String>,
    name: Option<String>,
}

fn clean_path(p: &Option<String>) -> Result<std::path::PathBuf, ApiError> {
    let p = p
        .as_deref()
        .map(|s| s.trim().trim_matches('"'))
        .filter(|s| !s.is_empty());
    p.map(std::path::PathBuf::from)
        .ok_or_else(|| ApiError(StatusCode::BAD_REQUEST, "要给出文件或文件夹路径".into()))
}

async fn version_preview(
    State(st): S,
    Path(id): Path<i64>,
    Json(b): Json<VersionBody>,
) -> R<Value> {
    let path = clean_path(&b.path)?;
    let v = db_read(&st, move |s, app| {
        let p = unilang_ops::versions::preview(s, &app.reg, id, &path)?;
        let files: Vec<String> = p.files.iter().map(|f| f.display().to_string()).collect();
        // 建议的名字：文件夹名或上一级文件夹名。
        let name = path
            .file_stem()
            .filter(|_| path.is_dir())
            .or_else(|| path.parent().and_then(|d| d.file_name()))
            .map(|n| n.to_string_lossy().chars().take(40).collect::<String>());
        Ok(json!({ "recognized": p.recognized, "matched": p.matched, "unknown": p.unknown, "differs": p.differs, "files": files, "name": name }))
    })
    .await?;
    Ok(Json(v))
}

async fn version_add(State(st): S, Path(id): Path<i64>, Json(b): Json<VersionBody>) -> R<Value> {
    let path = clean_path(&b.path)?;
    let name = b.name.clone().unwrap_or_default();
    let v = db(&st, move |s, app| {
        let vid = unilang_ops::versions::import(s, &app.reg, id, &path, &name)?;
        Ok(json!({ "ref": format!("v:{vid}") }))
    })
    .await?;
    st.runner.notify_changed(Some(id));
    Ok(Json(v))
}

async fn version_reload(State(st): S, Path((id, vid)): Path<(i64, i64)>) -> R<Value> {
    let v = db(&st, move |s, app| {
        if s.version(vid)?.is_none_or(|v| v.mod_id != id) {
            return Err(not_found("版本"));
        }
        let n = unilang_ops::versions::reload(s, &app.reg, vid)?;
        Ok(json!({ "count": n }))
    })
    .await?;
    st.runner.notify_changed(Some(id));
    Ok(Json(v))
}

async fn version_rename(
    State(st): S,
    Path((id, vid)): Path<(i64, i64)>,
    Json(b): Json<VersionBody>,
) -> R<Value> {
    let name = b.name.unwrap_or_default();
    db(&st, move |s, _| {
        Ok(unilang_ops::versions::rename(s, id, vid, &name)?)
    })
    .await?;
    st.runner.notify_changed(Some(id));
    Ok(Json(json!({ "ok": true })))
}

async fn version_delete(State(st): S, Path((id, vid)): Path<(i64, i64)>) -> R<Value> {
    db(&st, move |s, _| {
        Ok(unilang_ops::versions::delete(s, id, vid)?)
    })
    .await?;
    st.runner.notify_changed(Some(id));
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct ActivateBody {
    #[serde(rename = "ref")]
    r: String,
    #[serde(default)]
    clear_missing: bool,
}

async fn version_activate(
    State(st): S,
    Path(id): Path<i64>,
    Json(b): Json<ActivateBody>,
) -> R<Value> {
    let v = db(&st, move |s, app| {
        let r = parse_ref(Some(&b.r))?.ok_or_else(|| not_found("版本"))?;
        let a = unilang_ops::versions::activate(s, &app.reg, id, &r, b.clear_missing)?;
        Ok(json!({ "snapshot": format!("v:{}", a.snapshot), "changed": a.changed, "cleared": a.cleared, "skipped": a.skipped.len(), "batch": a.batch }))
    })
    .await?;
    st.runner.notify_changed(Some(id));
    Ok(Json(v))
}

async fn mod_changelog(
    State(st): S,
    Path(id): Path<i64>,
    Query(q): Query<StrictQuery>,
) -> R<Value> {
    let v = db_read(&st, move |s, _| {
        let against = if q.since_delivery.unwrap_or(false) {
            unilang_ops::deliver::Against::LastDelivery
        } else {
            unilang_ops::deliver::Against::Baseline
        };
        let (md, stt) = unilang_ops::deliver::changelog(s, id, against, !q.strict.unwrap_or(false))?;
        Ok(json!({ "markdown": md, "added": stt.added, "modified": stt.modified, "removed": stt.removed, "missing": stt.missing, "source_changed": stt.source_changed }))
    })
    .await?;
    Ok(Json(v))
}

/// 只检查不保存（编辑框里边打字边提示）。
async fn unit_check(State(st): S, Path(id): Path<i64>, Json(b): Json<EditBody>) -> R<Value> {
    let v = db_read(&st, move |s, app| {
        let f = unilang_ops::edit::preview(s, &app.reg, id, &b.text)?;
        Ok(json!({ "qa": findings_json(&f) }))
    })
    .await?;
    Ok(Json(v))
}

async fn simple_edit(
    st: Arc<AppState>,
    id: i64,
    f: fn(&mut Store, i64) -> anyhow::Result<UnitView>,
) -> R<Value> {
    let (v, mod_id) = db(&st, move |s, _| {
        let view = f(s, id)?;
        let mod_id = s.unit_view(id)?.map(|x| x.0);
        Ok((json!({ "unit": UnitDto::from(view) }), mod_id))
    })
    .await?;
    st.runner.notify_changed(mod_id);
    Ok(Json(v))
}

async fn unit_review(State(st): S, Path(id): Path<i64>) -> R<Value> {
    simple_edit(st, id, |s, id| unilang_ops::edit::review(s, id, "ui")).await
}

async fn unit_finalize(State(st): S, Path(id): Path<i64>) -> R<Value> {
    simple_edit(st, id, |s, id| unilang_ops::edit::finalize(s, id, "ui")).await
}

#[derive(Deserialize)]
struct DoubtBody {
    on: bool,
}

async fn unit_doubt(State(st): S, Path(id): Path<i64>, Json(b): Json<DoubtBody>) -> R<Value> {
    let (v, mod_id) = db(&st, move |s, _| {
        let view = unilang_ops::edit::set_doubt(s, id, b.on, "ui")?;
        let mod_id = s.unit_view(id)?.map(|x| x.0);
        Ok((json!({ "unit": UnitDto::from(view) }), mod_id))
    })
    .await?;
    st.runner.notify_changed(mod_id);
    Ok(Json(v))
}

// ───────────────────────────── 术语与 TM ─────────────────────────────

#[derive(Deserialize)]
struct TermsQuery {
    scope: String,
    src: Option<String>,
    tgt: Option<String>,
}

fn langs(src: &Option<String>, tgt: &Option<String>) -> unilang_ops::terms::Langs {
    unilang_ops::terms::Langs::new(
        src.as_deref().unwrap_or("en"),
        tgt.as_deref().unwrap_or("zh-Hans"),
    )
}

async fn terms_list(State(st): S, Query(q): Query<TermsQuery>) -> R<Value> {
    let v = db_read(&st, move |s, _| {
        let scope: unilang_ops::terms::Scope = q.scope.parse()?;
        let rows = unilang_ops::terms::list(s, &scope, &langs(&q.src, &q.tgt))?;
        let items: Vec<Value> = rows
            .into_iter()
            .map(|r| json!({ "id": r.id, "scope": r.scope, "source": r.term.source, "target": r.term.target, "pos": r.term.pos, "note": r.term.note, "forbidden": r.term.forbidden, "case_sensitive": r.term.case_sensitive, "approved": r.term.approved }))
            .collect();
        Ok(json!({ "items": items }))
    })
    .await?;
    Ok(Json(v))
}

#[derive(Deserialize)]
struct TermBody {
    scope: String,
    source: String,
    target: String,
    #[serde(default)]
    forbidden: Vec<String>,
    note: Option<String>,
    pos: Option<String>,
    #[serde(default)]
    case_sensitive: bool,
    src: Option<String>,
    tgt: Option<String>,
}

async fn terms_put(State(st): S, Json(b): Json<TermBody>) -> R<Value> {
    let v = db(&st, move |s, _| {
        if b.source.trim().is_empty() {
            return Err(ApiError(StatusCode::BAD_REQUEST, "原文不能为空".into()));
        }
        let scope: unilang_ops::terms::Scope = b.scope.parse()?;
        let mut t = unilang_termbase::Term::new(b.source.trim(), b.target.trim());
        t.forbidden = b
            .forbidden
            .into_iter()
            .map(|f| f.trim().to_owned())
            .filter(|f| !f.is_empty())
            .collect();
        t.note = b.note.filter(|n| !n.trim().is_empty());
        t.pos = b.pos.filter(|n| !n.trim().is_empty());
        t.case_sensitive = b.case_sensitive;
        let id = unilang_ops::terms::put(s, &scope, &langs(&b.src, &b.tgt), &t)?;
        Ok(json!({ "id": id }))
    })
    .await?;
    st.runner.notify_changed(None);
    Ok(Json(v))
}

async fn terms_delete(State(st): S, Path(id): Path<i64>) -> R<Value> {
    let ok = db(&st, move |s, _| Ok(s.term_delete(id)?)).await?;
    if !ok {
        return Err(not_found("术语"));
    }
    st.runner.notify_changed(None);
    Ok(Json(json!({ "ok": true })))
}

async fn terms_approve(State(st): S, Path(id): Path<i64>) -> R<Value> {
    let ok = db(&st, move |s, _| Ok(s.term_set_approved(id, true)?)).await?;
    if !ok {
        return Err(not_found("术语"));
    }
    st.runner.notify_changed(None);
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct TermImportBody {
    scope: String,
    text: String,
    #[serde(default)]
    overwrite: bool,
    src: Option<String>,
    tgt: Option<String>,
}

async fn terms_import(State(st): S, Json(b): Json<TermImportBody>) -> R<Value> {
    let v = db(&st, move |s, _| {
        let scope: unilang_ops::terms::Scope = b.scope.parse()?;
        let parsed = unilang_termbase::io::read_flexible(&b.text)
            .map_err(|e| ApiError(StatusCode::BAD_REQUEST, e.to_string()))?;
        let l = langs(&b.src, &b.tgt);
        let existing: std::collections::HashSet<String> = unilang_ops::terms::list(s, &scope, &l)?
            .into_iter()
            .map(|r| r.term.source.to_lowercase())
            .collect();
        let total = parsed.len();
        let mut imported = 0usize;
        let mut skipped = 0usize;
        for t in parsed {
            if !b.overwrite && existing.contains(&t.source.to_lowercase()) {
                skipped += 1;
                continue;
            }
            unilang_ops::terms::put(s, &scope, &l, &t)?;
            imported += 1;
        }
        Ok(json!({ "imported": imported, "skipped": skipped, "total": total }))
    })
    .await?;
    st.runner.notify_changed(None);
    Ok(Json(v))
}

async fn terms_export(State(st): S, Query(q): Query<TermsQuery>) -> R<Value> {
    let v = db_read(&st, move |s, _| {
        let scope: unilang_ops::terms::Scope = if q.scope.trim().is_empty() {
            unilang_ops::terms::Scope::Global
        } else {
            q.scope.parse()?
        };
        let rows = unilang_ops::terms::list(s, &scope, &langs(&q.src, &q.tgt))?;
        let terms: Vec<unilang_termbase::Term> = rows.into_iter().map(|r| r.term).collect();
        let count = terms.len();
        let csv = unilang_termbase::io::write_csv(&terms);
        Ok(json!({ "csv": csv, "count": count }))
    })
    .await?;
    Ok(Json(v))
}

#[derive(Deserialize)]
struct TmQuery {
    q: String,
    game: Option<String>,
    min: Option<u8>,
}

async fn tm_search(State(st): S, Query(q): Query<TmQuery>) -> R<Value> {
    let v = db_read(&st, move |s, _| {
        let game = q.game.unwrap_or_default();
        let query = unilang_ops::tm::Query { source: &q.q, source_lang: "en", target_lang: "zh-Hans", game_id: &game, key: None };
        let items: Vec<Value> = unilang_ops::tm::lookup(s, query, q.min.unwrap_or(60), 20)?
            .into_iter()
            .map(|h| json!({ "score": h.score, "source": h.hit.source, "target": h.hit.target, "quality": h.hit.quality, "game": h.hit.game_id, "mod": h.hit.mod_name }))
            .collect();
        Ok(json!({ "items": items }))
    })
    .await?;
    Ok(Json(v))
}

// ───────────────────────────── 任务与事件 ─────────────────────────────

async fn jobs_list(State(st): S) -> Json<Value> {
    let jobs = st.runner.jobs.lock().expect("任务表锁").all();
    Json(json!({ "items": jobs.into_iter().rev().collect::<Vec<_>>() }))
}

async fn job_get(State(st): S, Path(id): Path<u64>) -> R<Value> {
    let j = st
        .runner
        .jobs
        .lock()
        .expect("任务表锁")
        .get(id)
        .ok_or_else(|| not_found("任务"))?;
    Ok(Json(json!(j)))
}

async fn job_cancel(State(st): S, Path(id): Path<u64>) -> R<Value> {
    let job = st
        .runner
        .cancel(id)
        .ok_or_else(|| ApiError(StatusCode::BAD_REQUEST, "该任务已结束或无法取消".into()))?;
    Ok(Json(json!(job)))
}

async fn jobs_submit(State(st): S, Json(kind): Json<JobKind>) -> R<Value> {
    if let JobKind::Import { game, .. }
    | JobKind::PlaySync { game, .. }
    | JobKind::PlayRemove { game, .. } = &kind
    {
        st.reg
            .get(game)
            .map_err(|e| ApiError(StatusCode::BAD_REQUEST, e.to_string()))?;
    }
    let job = st.runner.submit(kind, false);
    Ok(Json(json!(job)))
}

async fn events(State(st): S) -> Sse<impl Stream<Item = Result<Event, Infallible>>> {
    let rx = st.runner.events.subscribe();
    let stream =
        BroadcastStream::new(rx).filter_map(|m| m.ok().map(|s| Ok(Event::default().data(s))));
    Sse::new(stream).keep_alive(KeepAlive::default())
}

// ───────────────────────────── 游戏、引擎、设置 ─────────────────────────────

async fn games() -> Json<Value> {
    let items: Vec<Value> = unilang_games::SUPPORTED
        .iter()
        .map(|(id, appid)| {
            let dir = unilang_ops::personal::locate_game(id, None).ok();
            json!({ "id": id, "appid": appid, "game_dir": dir.map(|d| d.display().to_string()) })
        })
        .collect();
    Json(json!({ "items": items }))
}

async fn game_mods(State(st): S, Path(id): Path<String>) -> R<Value> {
    let exclude: Vec<String> = st
        .settings
        .lock()
        .expect("设置锁")
        .play_exclude
        .get(&id)
        .cloned()
        .unwrap_or_default();
    let v = tokio::task::spawn_blocking(move || -> Result<Value, ApiError> {
        let dir = unilang_ops::personal::locate_game(&id, None)?;
        let g = unilang_games::open(&id, dir).map_err(anyhow::Error::from)?;
        let mods: Vec<Value> = g
            .enabled_mods()
            .map_err(anyhow::Error::from)?
            .into_iter()
            .map(|m| {
                let mut langs: Vec<String> = m.texts.iter().map(|t| t.lang.clone()).collect();
                langs.sort();
                langs.dedup();
                let root = m.root.display().to_string();
                let excluded = exclude.iter().any(|e| e.eq_ignore_ascii_case(&root));
                json!({ "order": m.order, "name": m.name, "core": m.core, "workshop_id": m.workshop_id, "root": root, "langs": langs, "excluded": excluded })
            })
            .collect();
        let running = unilang_games::running(g.process_names());
        Ok(json!({ "game_dir": g.game_dir().display().to_string(), "running": running, "pack_installed": g.pack_dir().exists(), "mods": mods }))
    })
    .await
    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    Ok(Json(v))
}

/// 密钥末尾 4 位，界面显示「••••3f9a」用；读不到时为空。
fn key_hint(s: &Option<unilang_mt::config::Secret>) -> Option<String> {
    let v = s.as_ref()?.resolve().ok()?;
    let tail: String = v
        .chars()
        .rev()
        .take(4)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    Some(tail)
}

fn kind_name(k: unilang_mt::config::Kind) -> &'static str {
    use unilang_mt::config::Kind::*;
    match k {
        Deepl => "deepl",
        Microsoft => "microsoft",
        Google => "google",
        Tencent => "tencent",
        Baidu => "baidu",
        Openai => "openai",
    }
}

/// 引擎出错的人话说明：把 401/402/404/429/超时 等翻译为短标签 + 下一步排查建议。
pub(crate) fn error_json_for(e: &unilang_mt::EngineError, is_local: bool) -> Value {
    use unilang_mt::EngineError::*;
    let (code, label, advice) = match e {
        Quota(_) => (
            "quota",
            "余额不足 (402)",
            "账户余额不足或免费额度已用完（402），请充值或换用其他引擎。",
        ),
        RateLimited { .. } => (
            "rate",
            "请求限流 (429)",
            "请求过于频繁触发限流，或中转站/免费配额已达上限（429），请稍后再试或切换模型。",
        ),
        Auth(_) => (
            "auth",
            "鉴权失败 (401)",
            "API Key 无效、已过期，或当前令牌没有该模型的调用权限（401/403）。请核对密钥及中转站分组权限。",
        ),
        Config(m) if m.contains("找不到密钥") || m.contains("缺少") => (
            "nokey",
            "未填密钥",
            "请先填写 API Key（本机 Ollama / LM Studio 可留空）。",
        ),
        Config(_) => (
            "config",
            "配置有误",
            "请检查接口地址、模型名或地域配置是否正确。",
        ),
        Network(m)
            if m.contains("超时")
                || m.to_ascii_lowercase().contains("timed out")
                || m.to_ascii_lowercase().contains("timeout") =>
        {
            (
                "timeout",
                "请求超时",
                "连接或响应超时：请检查网络与代理设置；推理模型或本地模型首次加载较慢，可稍后重试。",
            )
        }
        Network(_) => (
            "network",
            "连不上",
            if is_local {
                "本地服务未启动或端口不对（Ollama 默认 11434，LM Studio 默认 1234），请先启动后再试。"
            } else {
                "无法连接到服务器：请检查 Base URL 是否拼写正确、网络是否通畅或代理是否开启。"
            },
        ),
        Server { status, .. } => (
            "server",
            if *status == 503 {
                "服务繁忙 (503)"
            } else {
                "服务端出错"
            },
            "对方服务端返回 5xx 故障（上游繁忙或中转渠道异常），请稍后再试或更换模型。",
        ),
        Client { status: 404, .. } => (
            "not_found",
            "地址或模型不存在 (404)",
            "接口地址有误（常见：漏了 /v1 或多填了 /chat/completions），或该服务商不支持所填的模型名（404）。",
        ),
        Client { .. } => (
            "client",
            "请求被拒",
            "请求参数被拒（400）：可能是该模型不支持 JSON 模式（可尝试取消勾选「要求返回 JSON」），或模型名/地域有误。",
        ),
        BadResponse(_) => (
            "bad",
            "返回异常",
            "返回内容不是预期的 OpenAI 格式或有效 JSON：请确认地址为 OpenAI 兼容接口，或关闭「要求返回 JSON」重试。",
        ),
        Refused(_) => (
            "refused",
            "安全策略拒答",
            "文本触发了模型安全过滤或拒答：可在批量翻译时自动隔离，或换用本地模型/宽松模型补刀。",
        ),
    };
    json!({ "code": code, "label": label, "advice": advice, "detail": e.to_string() })
}

/// 刷新检测本地 Ollama (11434) / LM Studio (1234) 运行状态与已装模型数。
async fn engines_local() -> R<Value> {
    let st = unilang_mt::llm::detect_local_services().await;
    Ok(Json(json!({
        "ollama": st.ollama,
        "ollama_models": st.ollama_models,
        "lmstudio": st.lmstudio,
        "lmstudio_models": st.lmstudio_models,
    })))
}

async fn engines(State(st): S) -> R<Value> {
    let path = st.engines_path.clone();
    let tests = st.engine_tests.lock().expect("测试结果锁").clone();
    let local_st = unilang_mt::llm::detect_local_services().await;
    let v = db_read(&st, move |s, _| {
        let cfg = unilang_ops::env::load_engines_or_empty(&path)?;
        let month = unilang_mt::engines::utc_month_now();
        let mut items = Vec::new();
        for e in &cfg.engines {
            let u = s.usage(&e.id, &month)?;
            let built = e.build().err();
            let local = e
                .base_url
                .as_deref()
                .is_some_and(unilang_mt::llm::is_local_base_url);
            items.push(json!({
                "id": e.id,
                "kind": kind_name(e.kind),
                "llm": e.kind == unilang_mt::config::Kind::Openai,
                "enabled": e.enabled,
                "ready": built.is_none(),
                "problem": built.as_ref().map(|x| x.to_string()),
                "error": built.as_ref().map(|err| error_json_for(err, local)).or_else(|| tests.get(&e.id).cloned()),
                "used": u.chars,
                "requests": u.requests,
                "prompt_tokens": u.prompt_tokens,
                "completion_tokens": u.completion_tokens,
                "limit": e.monthly_chars,
                "exhausted": u.exhausted,
                "exhausted_note": u.note,
                "region": e.region,
                "model": e.model,
                "base_url": e.base_url,
                "json_mode": e.json_mode,
                "auth_header": e.auth_header,
                "thinking": e.thinking,
                "system_prompt": e.system_prompt,
                "min_interval_ms": e.min_interval_ms,
                "max_batch": e.max_batch,
                "key_hint": key_hint(&e.key),
                "secret_hint": key_hint(&e.secret),
            }));
        }
        Ok(json!({
            "configured": path.exists(),
            "path": path.display().to_string(),
            "month": month,
            "ollama": local_st.ollama,
            "ollama_models": local_st.ollama_models,
            "lmstudio": local_st.lmstudio,
            "lmstudio_models": local_st.lmstudio_models,
            "items": items,
        }))
    })
    .await?;
    Ok(Json(v))
}

#[derive(Deserialize)]
struct EngineBody {
    kind: Option<unilang_mt::config::Kind>,
    enabled: Option<bool>,
    /// 0 或不填上限都在界面上叫「不限」；这里用 `limit_set` 区分「没改」。
    #[serde(default)]
    limit_set: bool,
    monthly_chars: Option<u64>,
    region: Option<String>,
    model: Option<String>,
    base_url: Option<String>,
    json_mode: Option<bool>,
    auth_header: Option<String>,
    thinking: Option<String>,
    system_prompt: Option<String>,
    min_interval_ms: Option<u64>,
    max_batch: Option<usize>,
    key: Option<String>,
    secret: Option<String>,
    reuse_key_from: Option<String>,
}

impl EngineBody {
    fn input(self, id: String) -> unilang_ops::env::EngineInput {
        unilang_ops::env::EngineInput {
            id,
            kind: self.kind,
            enabled: self.enabled,
            monthly_chars: self
                .limit_set
                .then_some(self.monthly_chars.filter(|n| *n > 0)),
            region: self.region,
            model: self.model,
            base_url: self.base_url,
            json_mode: self.json_mode,
            auth_header: self.auth_header,
            thinking: self.thinking,
            system_prompt: self.system_prompt,
            min_interval_ms: self.min_interval_ms,
            max_batch: self.max_batch,
            key: self.key,
            secret: self.secret,
            reuse_key_from: self.reuse_key_from,
        }
    }
}

/// 新增或修改引擎；密钥存进系统钥匙串，不写进配置文件。
async fn engine_put(State(st): S, Path(id): Path<String>, Json(b): Json<EngineBody>) -> R<Value> {
    let path = st.engines_path.clone();
    let inp = b.input(id.clone());
    tokio::task::spawn_blocking(move || unilang_ops::env::upsert_engine(&path, &inp))
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    st.engine_tests.lock().expect("测试结果锁").remove(&id);
    st.runner.notify_changed(None);
    Ok(Json(json!({ "ok": true })))
}

async fn engine_delete(State(st): S, Path(id): Path<String>) -> R<Value> {
    let path = st.engines_path.clone();
    let done = tokio::task::spawn_blocking(move || unilang_ops::env::delete_engine(&path, &id))
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    if !done {
        return Err(not_found("引擎"));
    }
    st.runner.notify_changed(None);
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct OrderBody {
    ids: Vec<String>,
}

async fn engines_order(State(st): S, Json(b): Json<OrderBody>) -> R<Value> {
    let path = st.engines_path.clone();
    tokio::task::spawn_blocking(move || unilang_ops::env::reorder_engines(&path, &b.ids))
        .await
        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    st.runner.notify_changed(None);
    Ok(Json(json!({ "ok": true })))
}

#[derive(Deserialize)]
struct ProbeModelsBody {
    id: Option<String>,
    base_url: String,
    key: Option<String>,
    auth_header: Option<String>,
}

/// 解析界面传入的临时密钥与认证头；若为空且传了已有引擎 id，则从配置/钥匙串读取已保存值。
fn resolve_probe_auth(
    engines_path: &std::path::Path,
    id: Option<&str>,
    inline_key: Option<&str>,
    inline_header: Option<&str>,
) -> (Option<String>, Option<String>) {
    let cfg = id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|_| unilang_ops::env::load_engines_or_empty(engines_path).ok());
    let existing = id
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .and_then(|eid| cfg.as_ref()?.get(eid));
    let key = inline_key
        .map(str::trim)
        .filter(|k| !k.is_empty())
        .map(str::to_owned)
        .or_else(|| existing?.key.as_ref()?.resolve().ok());
    let auth_header = match inline_header {
        Some(h) => {
            let t = h.trim();
            (!t.is_empty()).then(|| t.to_owned())
        }
        None => existing.and_then(|e| e.auth_header.clone()),
    };
    (key, auth_header)
}

/// 主动探测 `/models`：归一化 Base URL、自动试探 `/v1`、过滤非对话模型、标出推理模型；禁用时优雅降级。
async fn engines_models(State(st): S, Json(b): Json<ProbeModelsBody>) -> R<Value> {
    let base_url = b.base_url.trim().to_owned();
    if base_url.is_empty() {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "请先填写接口地址（Base URL）".into(),
        ));
    }
    let path = st.engines_path.clone();
    let id = b.id.clone();
    let inline_key = b.key.clone();
    let inline_header = b.auth_header.clone();
    let (key, auth_header) = tokio::task::spawn_blocking(move || {
        resolve_probe_auth(
            &path,
            id.as_deref(),
            inline_key.as_deref(),
            inline_header.as_deref(),
        )
    })
    .await
    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let local = unilang_mt::llm::is_local_base_url(&base_url);
    match unilang_mt::llm::probe_models(&base_url, key.as_deref(), auth_header.as_deref()).await {
        Ok(res) => Ok(Json(json!({
            "ok": true,
            "resolved_base_url": res.resolved_base_url,
            "normalized_from": res.normalized_from,
            "models": res.models,
            "total_raw": res.total_raw,
            "filtered_out": res.filtered_out,
            "degraded": res.degraded,
            "warning": res.warning,
        }))),
        Err(e) => Ok(Json(json!({
            "ok": false,
            "error": error_json_for(&e, local),
        }))),
    }
}

#[derive(Deserialize)]
struct PingModelsBody {
    id: Option<String>,
    base_url: String,
    key: Option<String>,
    auth_header: Option<String>,
    models: Vec<String>,
}

/// 单模型 / 批量快速测活（最多 10 个并发）：验证真实权限与延迟（ms）。
async fn engines_ping(State(st): S, Json(b): Json<PingModelsBody>) -> R<Value> {
    let base_url = b.base_url.trim().to_owned();
    if base_url.is_empty() {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "请先填写接口地址（Base URL）".into(),
        ));
    }
    let models: Vec<String> = b
        .models
        .into_iter()
        .map(|m| m.trim().to_owned())
        .filter(|m| !m.is_empty())
        .take(10)
        .collect();
    if models.is_empty() {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "请至少指定一个模型名".into(),
        ));
    }
    let path = st.engines_path.clone();
    let id = b.id.clone();
    let inline_key = b.key.clone();
    let inline_header = b.auth_header.clone();
    let (key, auth_header) = tokio::task::spawn_blocking(move || {
        resolve_probe_auth(
            &path,
            id.as_deref(),
            inline_key.as_deref(),
            inline_header.as_deref(),
        )
    })
    .await
    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    let local = unilang_mt::llm::is_local_base_url(&base_url);
    let futs = models.into_iter().map(|model| {
        let base_url = base_url.clone();
        let key = key.clone();
        let auth_header = auth_header.clone();
        async move {
            match unilang_mt::llm::ping_model(
                &base_url,
                &model,
                key.as_deref(),
                auth_header.as_deref(),
            )
            .await
            {
                Ok((ms, resolved)) => (
                    Some(resolved),
                    json!({ "model": model, "ok": true, "ms": ms }),
                ),
                Err(e) => (
                    None,
                    json!({ "model": model, "ok": false, "error": error_json_for(&e, local) }),
                ),
            }
        }
    });
    let outcomes = futures_util::future::join_all(futs).await;
    let resolved_base_url = outcomes
        .iter()
        .find_map(|(r, _)| r.clone())
        .unwrap_or_else(|| unilang_mt::llm::normalize_base_url(&base_url));
    let results: Vec<Value> = outcomes.into_iter().map(|(_, v)| v).collect();
    Ok(Json(json!({
        "ok": true,
        "resolved_base_url": resolved_base_url,
        "results": results,
    })))
}

#[derive(Deserialize)]
struct EngineTestBody {
    id: String,
    #[serde(flatten)]
    engine: EngineBody,
    text: String,
    #[serde(default = "zh_hans")]
    target: String,
}

fn zh_hans() -> String {
    "zh-Hans".into()
}

/// 「试一句」：用界面上还没保存的设置（含新填的密钥）翻译一句并校验 Mod 占位符。不记用量。
async fn engine_test(State(st): S, Json(b): Json<EngineTestBody>) -> R<Value> {
    if b.text.trim().is_empty() || b.text.chars().count() > 500 {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "试译内容要在 1~500 字之间".into(),
        ));
    }
    let path = st.engines_path.clone();
    let id = b.id.clone();
    let (text, target) = (b.text, b.target);
    let inp = b.engine.input(b.id);
    let r = tokio::task::spawn_blocking(move || -> Result<Value, ApiError> {
        let cfg = unilang_ops::env::load_engines_or_empty(&path)?;
        let mut c = unilang_ops::env::merge_engine(cfg.get(&inp.id), &inp)?;
        if c.kind == unilang_mt::config::Kind::Openai
            && c.key.is_none()
            && let Some(src_id) = inp
                .reuse_key_from
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            && let Some(src) = cfg.get(src_id)
        {
            c.key = src.key.clone();
        }
        let local = c
            .base_url
            .as_deref()
            .is_some_and(unilang_mt::llm::is_local_base_url);
        Ok(match unilang_ops::env::test_engine(&c, &text, &target) {
            Ok(res) => json!({
                "ok": true,
                "text": res.text,
                "ms": res.ms as u64,
                "placeholders_checked": res.placeholders_checked,
                "placeholders_ok": res.placeholders_ok,
                "placeholder_warning": res.placeholder_warning,
                "resolved_base_url": res.resolved_base_url,
            }),
            Err(e) => json!({ "ok": false, "error": error_json_for(&e, local) }),
        })
    })
    .await
    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    // 记住失败原因，列表里显示「鉴权失败」等；成功就清掉。
    let mut t = st.engine_tests.lock().expect("测试结果锁");
    match r.get("error") {
        Some(e) => {
            t.insert(id, e.clone());
        }
        None => {
            t.remove(&id);
        }
    }
    Ok(Json(r))
}

#[derive(Deserialize)]
struct EstimateBody {
    #[serde(default)]
    only: Option<Vec<i64>>,
    #[serde(default)]
    mt: Option<Vec<String>>,
    #[serde(default)]
    llm: Option<String>,
    #[serde(default)]
    no_llm: bool,
    #[serde(default)]
    no_mt: bool,
}

/// 机翻前的预估：多少条、多少字符、会用哪些引擎、各自本月还剩多少。不调用引擎。
async fn translate_estimate(
    State(st): S,
    Path(id): Path<i64>,
    Json(b): Json<EstimateBody>,
) -> R<Value> {
    let path = st.engines_path.clone();
    let v = db(&st, move |s, app| {
        let m = s.get_mod(id)?.ok_or_else(|| not_found("mod"))?;
        let opts = unilang_ops::translate::Options {
            dry_run: true,
            only: b.only.map(|v| v.into_iter().collect()),
            ..Default::default()
        };
        let profile = app.reg.get(&m.game_id).map_err(anyhow::Error::from)?;
        let r = unilang_ops::translate::translate(s, profile, id, &[], &[], &opts)?;
        let month = unilang_mt::engines::utc_month_now();
        let mut engines = Vec::new();
        let mut notes = Vec::new();
        if path.exists() {
            let cfg = unilang_ops::env::load_engines(&path)?;
            let pick = unilang_ops::env::Pick { mt: b.mt, llm: b.llm, no_llm: b.no_llm, no_mt: b.no_mt };
            match unilang_ops::env::select_engines(&cfg, &pick) {
                Ok((mt, llm, n)) => {
                    notes = n;
                    let ids = mt.iter().map(|e| (e.config.id.clone(), e.config.monthly_chars, false))
                        .chain(llm.iter().map(|e| (e.config.id.clone(), e.config.monthly_chars, true)));
                    for (eid, limit, is_llm) in ids {
                        let u = s.usage(&eid, &month)?;
                        engines.push(json!({ "id": eid, "llm": is_llm, "used": u.chars, "limit": limit, "exhausted": u.exhausted }));
                    }
                }
                Err(e) => notes.push(format!("{e:#}")),
            }
        } else {
            notes.push("还没有引擎配置".into());
        }
        Ok(json!({ "units": r.considered, "chars": r.chars, "engines": engines, "notes": notes }))
    })
    .await?;
    Ok(Json(v))
}

/// 看板右上角「N 项建议」。每条带一个 `sig`：数字变了，前端「不再提示」就失效。
async fn advice(State(st): S) -> R<Value> {
    let path = st.engines_path.clone();
    let v = db_read(&st, move |s, _| {
        let mut items = Vec::new();
        let mut push = |id: String, sig: String, level: &str, text: String, href: Option<String>, job: Option<Value>| {
            items.push(json!({ "id": id, "sig": sig, "level": level, "text": text, "href": href, "job": job }));
        };
        let mods = mod_rows(s)?;
        for m in &mods {
            if m.status == ModStatus::HasUpdate {
                push(format!("upd:{}", m.id), m.remote_time_updated.unwrap_or(0).to_string(), "warn",
                    format!("{} 有更新", m.name), Some(format!("#/mod/{}", m.id)), None);
            }
            if m.counts.needs_review > 0 {
                push(format!("nr:{}", m.id), m.counts.needs_review.to_string(), "warn",
                    format!("{} 有 {} 条需复核", m.name, m.counts.needs_review), Some(format!("#/mod/{}?f=needs_review", m.id)), None);
            }
            if m.doubt > 0 {
                push(format!("doubt:{}", m.id), m.doubt.to_string(), "info",
                    format!("{} 有 {} 条标了疑问", m.name, m.doubt), Some(format!("#/mod/{}?f=doubt", m.id)), None);
            }
        }
        let ready = path.exists()
            && unilang_ops::env::load_engines(&path)
                .map(|c| c.engines.iter().any(|e| e.enabled && e.build().is_ok()))
                .unwrap_or(false);
        if !ready && !mods.is_empty() {
            push("engines".into(), String::new(), "warn", "还没有可用的机翻引擎".into(), Some("#/engines".into()), None);
        }
        let mut games: Vec<&str> = mods.iter().map(|m| m.game_id.as_str()).collect();
        games.sort();
        games.dedup();
        for g in games {
            if g == "barotrauma" && s.term_count(&format!("game:{g}"))? == 0 {
                push(format!("terms:{g}"), String::new(), "info",
                    format!("{g} 的术语库是空的，可以导入本体官译"), None,
                    Some(json!({ "kind": "vanilla", "game": g, "game_dir": null })));
            }
        }
        Ok(json!({ "items": items }))
    })
    .await?;
    Ok(Json(v))
}

async fn settings_get(State(st): S) -> Json<Settings> {
    Json(st.settings.lock().expect("设置锁").clone())
}

#[derive(Deserialize)]
struct ExcludeBody {
    root: String,
    exclude: bool,
}

/// 个人模式里某个 mod 要不要汉化。
async fn game_exclude(
    State(st): S,
    Path(id): Path<String>,
    Json(b): Json<ExcludeBody>,
) -> R<Value> {
    if !unilang_games::SUPPORTED.iter().any(|(g, _)| *g == id) {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            format!("个人模式不支持 `{id}`"),
        ));
    }
    let mut s = st.settings.lock().expect("设置锁").clone();
    let list = s.play_exclude.entry(id.clone()).or_default();
    list.retain(|r| !r.eq_ignore_ascii_case(&b.root));
    if b.exclude {
        list.push(b.root);
    }
    if list.is_empty() {
        s.play_exclude.remove(&id);
    }
    s.save(&st.settings_path)?;
    let out = s.play_exclude.get(&id).cloned().unwrap_or_default();
    *st.settings.lock().expect("设置锁") = s;
    Ok(Json(json!({ "exclude": out })))
}

/// 打包前预览：每个启用的 mod 有多少条、别的包已有中文多少、库里已译多少、还缺多少。只读。
async fn play_preview(State(st): S, Path(id): Path<String>) -> R<Value> {
    let exclude = st
        .settings
        .lock()
        .expect("设置锁")
        .play_exclude
        .get(&id)
        .cloned()
        .unwrap_or_default();
    // 预览不写文件；备份目录只是占位。
    let backups = st.settings_path.with_file_name("backups").join(&id);
    let app = st.clone();
    let v = tokio::task::spawn_blocking(move || -> Result<Value, ApiError> {
        let s = &mut Store::open(&app.db_path)?;
        let dir = unilang_ops::personal::locate_game(&id, None)?;
        let g = unilang_games::open(&id, dir).map_err(anyhow::Error::from)?;
        let profile = app.reg.get(&id).map_err(anyhow::Error::from)?;
        let opts = unilang_ops::personal::Options {
            dry_run: true,
            backup_dir: backups,
            translate: Default::default(),
            exclude,
        };
        let r = unilang_ops::personal::sync(s, profile, g.as_ref(), &[], &[], &opts)?;
        let status: std::collections::HashMap<i64, ModStatus> =
            unilang_ops::status(s)?.into_iter().map(|m| (m.id, m.status)).collect();
        let core = g.enabled_mods().ok().and_then(|v| v.into_iter().find(|m| m.core)).map(|m| m.name);
        let mods: Vec<Value> = r
            .mods
            .iter()
            .map(|m| {
                let from = match m.provider.as_deref() {
                    None => None,
                    Some(p) if p == m.name => Some("mod 自带".to_owned()),
                    Some(p) if Some(p) == core.as_deref() => Some("游戏本体".to_owned()),
                    Some(p) => Some(p.to_owned()),
                };
                json!({
                    "name": m.name, "order": m.order, "mod_id": m.mod_id, "keys": m.source_keys,
                    "covered": m.covered, "packed": m.packed, "missing": m.missing,
                    "missing_chars": m.missing_chars, "from": from,
                    "has_update": m.mod_id.and_then(|i| status.get(&i)).is_some_and(|s| *s == ModStatus::HasUpdate),
                })
            })
            .collect();
        let skipped: Vec<Value> = r.skipped.iter().map(|(n, w)| json!({ "name": n, "why": w })).collect();
        let pack = unilang_ops::personal::pack_info(g.as_ref())
            .map(|(n, at)| json!({ "entries": n, "updated_at": at }));
        // 机翻还剩多少本月额度（启用且密钥可用的机翻引擎；有一个不限就是不限）。
        let mut budget: Option<u64> = Some(0);
        let mut mt_ready = 0;
        if let Ok(cfg) = unilang_ops::env::load_engines_or_empty(&app.engines_path) {
            let month = unilang_mt::engines::utc_month_now();
            for e in cfg.engines.iter().filter(|e| e.enabled && e.kind != unilang_mt::config::Kind::Openai && e.build().is_ok()) {
                let u = s.usage(&e.id, &month)?;
                if u.exhausted {
                    continue;
                }
                mt_ready += 1;
                budget = match (budget, e.monthly_chars) {
                    (Some(b), Some(l)) => Some(b + l.saturating_sub(u.chars)),
                    _ => None,
                };
            }
        }
        Ok(json!({
            "mods": mods, "skipped": skipped, "pack": pack,
            "game_dir": g.game_dir().display().to_string(),
            "running": unilang_games::running(g.process_names()),
            "mt_engines": mt_ready, "mt_budget": budget,
        }))
    })
    .await
    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    Ok(Json(v))
}

async fn settings_put(State(st): S, Json(mut s): Json<Settings>) -> R<Settings> {
    // 排除列表由 /api/games/{id}/exclude 单独管理，这里保留原值。
    s.play_exclude = st.settings.lock().expect("设置锁").play_exclude.clone();
    for g in &s.auto_play {
        if !unilang_games::SUPPORTED.iter().any(|(id, _)| id == g) {
            return Err(ApiError(
                StatusCode::BAD_REQUEST,
                format!("个人模式不支持 `{g}`"),
            ));
        }
    }
    unilang_ops::translate::compile_protect(&s.protect_patterns)?;
    let to_ops = |v: &[crate::TextRule]| -> Vec<unilang_ops::translate::ReplaceRule> {
        v.iter()
            .filter(|r| r.enabled && !r.pattern.is_empty())
            .map(|r| unilang_ops::translate::ReplaceRule {
                pattern: r.pattern.clone(),
                replace: r.replace.clone(),
                regex: r.regex,
            })
            .collect()
    };
    unilang_ops::translate::validate_replace_rules(&to_ops(&s.pre_replace))?;
    unilang_ops::translate::validate_replace_rules(&to_ops(&s.post_replace))?;
    s.save(&st.settings_path)?;
    *st.settings.lock().expect("设置锁") = s.clone();
    Ok(Json(s))
}

#[cfg(test)]
mod loopback_guard_tests {
    use super::*;

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(
                axum::http::HeaderName::from_bytes(k.as_bytes()).unwrap(),
                HeaderValue::from_str(v).unwrap(),
            );
        }
        h
    }

    #[test]
    fn loopback_bind_forms_are_local_not_server_mode() {
        // 坏形态：旧字符串白名单把这些回环绑定误判为对外监听，
        // server_mode 下任意 Host 都放行，DNS 重绑定防线失效。
        for ip in [
            "127.0.0.1",
            "127.0.0.2",
            "127.255.0.1",
            "::1",
            "0:0:0:0:0:0:0:1",
            "::ffff:127.0.0.1",
        ] {
            assert!(
                crate::is_loopback_ip(ip.parse().unwrap()),
                "{ip} 应为回环"
            );
        }
        // 健康对照：对外/未指定地址仍是 server_mode。
        for ip in ["0.0.0.0", "::", "192.168.1.5", "8.8.8.8", "::ffff:192.168.1.5"] {
            assert!(
                !crate::is_loopback_ip(ip.parse().unwrap()),
                "{ip} 不应为回环"
            );
        }
    }

    #[test]
    fn local_host_and_origin_accept_loopback_reject_domains() {
        let port = 47821;
        for host in [
            "127.0.0.1:47821",
            "127.0.0.2:47821",
            "localhost:47821",
            "LOCALHOST:47821",
            "[::1]:47821",
            "[0:0:0:0:0:0:0:1]:47821",
            "[::ffff:127.0.0.1]:47821",
        ] {
            assert!(host_ok(&headers(&[("host", host)]), port, false), "{host}");
            let origin = format!("http://{host}");
            assert!(
                origin_ok(&headers(&[("origin", &origin)]), port, false),
                "{origin}"
            );
        }
        for host in [
            "evil.example:47821",
            "127.0.0.1.evil.example:47821",
            "192.168.1.5:47821",
            "127.0.0.1:9999",
            "127.0.0.1",
            "[::1]47821",
            "::1:47821",
        ] {
            assert!(!host_ok(&headers(&[("host", host)]), port, false), "{host}");
        }
        assert!(!origin_ok(
            &headers(&[("origin", "http://evil.example:47821")]),
            port,
            false
        ));
        // 健康对照：server_mode 行为不变（任意非空 Host 放行），
        // 无 Origin 头仍放行（非浏览器客户端）。
        assert!(host_ok(
            &headers(&[("host", "example.com")]),
            port,
            true
        ));
        assert!(origin_ok(&headers(&[]), port, false));
    }
}

#[cfg(test)]
mod classify_error_tests {
    use super::*;

    #[test]
    fn explicit_status_wins_over_message_digits() {
        // 坏形态：任务 id 是自增序号，含 429/401 的 id 必然出现；
        // 404 不能被改判成可重试的限流或未授权。
        assert_eq!(
            classify_error(StatusCode::NOT_FOUND, "没有任务 eco-1429"),
            ("NOT_FOUND", false)
        );
        assert_eq!(
            classify_error(StatusCode::NOT_FOUND, "没有任务 eco-4012"),
            ("NOT_FOUND", false)
        );
        assert_eq!(
            classify_error(StatusCode::UNAUTHORIZED, "上游返回 429"),
            ("UNAUTHORIZED", false)
        );
        assert_eq!(
            classify_error(StatusCode::REQUEST_TIMEOUT, "任务 eco-429 超时"),
            ("TIMEOUT", true)
        );
        // 健康对照：明确状态照常分类。
        assert_eq!(
            classify_error(StatusCode::TOO_MANY_REQUESTS, "慢一点"),
            ("RATE_LIMITED", true)
        );
        assert_eq!(
            classify_error(StatusCode::NOT_FOUND, "没有这个模组"),
            ("NOT_FOUND", false)
        );
    }

    #[test]
    fn message_status_code_needs_digit_boundaries() {
        // 坏形态：更长数字串里的 429/401 不是状态码。
        assert_eq!(
            classify_error(StatusCode::BAD_REQUEST, "未知版本 1429"),
            ("VALIDATION", false)
        );
        assert_eq!(
            classify_error(StatusCode::BAD_REQUEST, "条目 42901 不存在"),
            ("VALIDATION", false)
        );
        assert_eq!(
            classify_error(StatusCode::BAD_REQUEST, "条目 14012 不存在"),
            ("VALIDATION", false)
        );
        // 健康对照：anyhow 包装的上游错误里独立出现的状态码仍被识别。
        assert_eq!(
            classify_error(StatusCode::BAD_REQUEST, "上游 HTTP 429 Too Many Requests"),
            ("RATE_LIMITED", true)
        );
        assert_eq!(
            classify_error(StatusCode::BAD_REQUEST, "上游 (401) Unauthorized"),
            ("UNAUTHORIZED", false)
        );
        assert_eq!(
            classify_error(StatusCode::INTERNAL_SERVER_ERROR, "上游 status=429"),
            ("RATE_LIMITED", true)
        );
        // 其余消息嗅探与兜底不变。
        assert_eq!(
            classify_error(StatusCode::BAD_REQUEST, "rate limit exceeded"),
            ("RATE_LIMITED", true)
        );
        assert_eq!(
            classify_error(StatusCode::INTERNAL_SERVER_ERROR, "database is locked"),
            ("FILE_LOCKED", true)
        );
        assert_eq!(
            classify_error(StatusCode::INTERNAL_SERVER_ERROR, "未知错误"),
            ("INTERNAL", true)
        );
    }
}
