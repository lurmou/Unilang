//! HTTP 接口。所有响应都是 JSON；错误统一为 `{"error": "..."}`。

use std::convert::Infallible;
use std::sync::Arc;

use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode, header};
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

use crate::jobs::JobKind;
use crate::{AppState, Settings};

type S = State<Arc<AppState>>;

pub(crate) struct ApiError(StatusCode, String);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.0, Json(json!({ "error": self.1 }))).into_response()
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

fn not_found(what: &str) -> ApiError {
    ApiError(StatusCode::NOT_FOUND, format!("没有这个{what}"))
}

type R<T> = Result<Json<T>, ApiError>;

/// 在阻塞线程里用读连接做一件事。
async fn db<T: Send + 'static>(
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

// ───────────────────────────── 安全边界 ─────────────────────────────

fn host_ok(headers: &HeaderMap, port: u16) -> bool {
    let Some(h) = headers.get(header::HOST).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    h == format!("127.0.0.1:{port}") || h == format!("localhost:{port}")
}

fn origin_ok(headers: &HeaderMap, port: u16) -> bool {
    match headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) {
        None => true,
        Some(o) => {
            o == format!("http://127.0.0.1:{port}") || o == format!("http://localhost:{port}")
        }
    }
}

fn token_ok(req: &Request, token: &str) -> bool {
    let bearer = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));
    if bearer.is_some_and(|b| constant_eq(b, token)) {
        return true;
    }
    // EventSource 不能带请求头：只有事件流允许用查询参数传令牌。
    req.uri().path() == "/api/events"
        && req
            .uri()
            .query()
            .and_then(|q| q.split('&').find_map(|kv| kv.strip_prefix("token=")))
            .is_some_and(|t| constant_eq(t, token))
}

fn constant_eq(a: &str, b: &str) -> bool {
    a.len() == b.len()
        && a.bytes()
            .zip(b.bytes())
            .fold(0u8, |acc, (x, y)| acc | (x ^ y))
            == 0
}

async fn guard(State(st): S, req: Request, next: Next) -> Response {
    if !host_ok(req.headers(), st.port) {
        return ApiError(
            StatusCode::FORBIDDEN,
            "只接受 127.0.0.1 / localhost 访问".into(),
        )
        .into_response();
    }
    if !origin_ok(req.headers(), st.port) {
        return ApiError(StatusCode::FORBIDDEN, "跨站请求被拒绝".into()).into_response();
    }
    let path = req.uri().path();
    if path == "/api/health" {
        return next.run(req).await;
    }
    if path == "/api/session" {
        // 只给同源页面：浏览器对同源请求带 `Sec-Fetch-Site: same-origin`。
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
        return next.run(req).await;
    }
    if !token_ok(&req, &st.token) {
        return ApiError(StatusCode::UNAUTHORIZED, "缺少或错误的令牌".into()).into_response();
    }
    next.run(req).await
}

pub(crate) fn router(st: Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .route("/api/health", get(health))
        .route("/api/session", get(session))
        .route("/api/overview", get(overview))
        .route("/api/mods/{id}", get(mod_detail))
        .route("/api/mods/{id}/units", get(units))
        .route("/api/units/{id}", get(unit_detail).put(unit_edit))
        .route("/api/units/{id}/review", post(unit_review))
        .route("/api/units/{id}/finalize", post(unit_finalize))
        .route("/api/units/{id}/doubt", post(unit_doubt))
        .route("/api/units/{id}/check", post(unit_check))
        .route("/api/units/{id}/adopt-baseline", post(unit_adopt_baseline))
        .route("/api/units/{id}/ignore", post(unit_ignore))
        .route("/api/units/{id}/sync-siblings", post(unit_sync_siblings))
        .route("/api/mods/{id}/compare", get(mod_compare))
        .route("/api/mods/{id}/unit-ids", get(units_ids))
        .route("/api/mods/{id}/bulk", post(mod_bulk))
        .route("/api/mods/{id}/replace/preview", post(mod_replace_preview))
        .route("/api/mods/{id}/replace/apply", post(mod_replace_apply))
        .route("/api/undo/{id}", post(undo_batch))
        .route("/api/mods/{id}/paratranz/import", post(paratranz_import))
        .route("/api/mods/{id}/versions", get(versions_list).post(version_add))
        .route("/api/mods/{id}/versions/preview", post(version_preview))
        .route("/api/mods/{id}/versions/activate", post(version_activate))
        .route("/api/mods/{id}/versions/{vid}", axum::routing::put(version_rename).delete(version_delete))
        .route("/api/mods/{id}/versions/{vid}/reload", post(version_reload))
        .route("/api/mods/{id}/changelog", get(mod_changelog))
        .route("/api/terms", get(terms_list).post(terms_put))
        .route("/api/terms/{id}", axum::routing::delete(terms_delete))
        .route("/api/terms/{id}/approve", post(terms_approve))
        .route("/api/tm/search", get(tm_search))
        .route("/api/jobs", get(jobs_list).post(jobs_submit))
        .route("/api/jobs/{id}", get(job_get))
        .route("/api/events", get(events))
        .route("/api/games", get(games))
        .route("/api/games/{id}/mods", get(game_mods))
        .route("/api/games/{id}/exclude", axum::routing::put(game_exclude))
        .route("/api/games/{id}/play/preview", get(play_preview))
        .route("/api/engines", get(engines))
        .route("/api/engines/order", post(engines_order))
        .route("/api/engines/test", post(engine_test))
        .route("/api/engines/{id}", axum::routing::put(engine_put).delete(engine_delete))
        .route("/api/advice", get(advice))
        .route("/api/mods/{id}/translate/estimate", post(translate_estimate))
        .route("/api/settings", get(settings_get).put(settings_put))
        .route_layer(middleware::from_fn_with_state(st, guard))
        .fallback(|| async { ApiError(StatusCode::NOT_FOUND, "没有这个接口".into()) })
}

// ───────────────────────────── 基础 ─────────────────────────────

async fn health() -> Json<Value> {
    Json(json!({ "ok": true, "version": env!("CARGO_PKG_VERSION") }))
}

async fn session(State(st): S) -> Json<Value> {
    Json(json!({ "token": st.token }))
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
    let v = db(&st, |s, app| {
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
    let v = db(&st, move |s, _| {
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
        Ok(json!({ "mod": { "id": m.id, "game_id": m.game_id, "name": m.name, "root": m.root }, "summary": row, "resources": resources, "versions": versions }))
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
        },
        diff,
        lint: q.lint.unwrap_or(false),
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
    let v = db(&st, move |s, app| {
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

/// 选中条目的 id：「全选当前筛选」时界面要先知道有哪些。
async fn units_ids(State(st): S, Path(id): Path<i64>, Query(q): Query<UnitsQuery>) -> R<Value> {
    let v = db(&st, move |s, app| {
        Ok(json!({ "ids": filter_ids(s, app, id, &q)? }))
    })
    .await?;
    Ok(Json(v))
}

async fn units(State(st): S, Path(id): Path<i64>, Query(q): Query<UnitsQuery>) -> R<Value> {
    let v = db(&st, move |s, app| {
        let rf = review_filter(&q)?;
        let offset = rf.base.offset;
        let page = unilang_ops::layers::browse(s, &app.reg, id, &rf)?;
        // 多出的版本列：每个版本读一次全部译文。
        let mut cols: Vec<(String, std::collections::HashMap<i64, String>)> = Vec::new();
        for c in q.cols.as_deref().unwrap_or("").split(',').map(str::trim).filter(|c| !c.is_empty()).take(8) {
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
                    d.extra = Some(cols.iter().map(|(k, m)| (k.clone(), m.get(&uid).cloned())).collect());
                }
                d
            })
            .collect();
        Ok(json!({ "total": page.total, "offset": offset, "items": items }))
    })
    .await?;
    Ok(Json(v))
}

async fn unit_detail(State(st): S, Path(id): Path<i64>) -> R<Value> {
    let v = db(&st, move |s, app| {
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
        Ok(json!({ "unit": UnitDto::from(view), "mod_id": mod_id, "versions": versions, "terms": terms, "tm": tm, "history": history, "qa": qa, "source_change": source_change, "siblings": siblings, "placeholders": unilang_ops::edit::placeholders(s, &app.reg, id)? }))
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
    let v = db(&st, move |s, app| {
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

async fn versions_list(State(st): S, Path(id): Path<i64>, Query(q): Query<StrictQuery>) -> R<Value> {
    let v = db(&st, move |s, _| {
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
    let p = p.as_deref().map(|s| s.trim().trim_matches('"')).filter(|s| !s.is_empty());
    p.map(std::path::PathBuf::from)
        .ok_or_else(|| ApiError(StatusCode::BAD_REQUEST, "要给出文件或文件夹路径".into()))
}

async fn version_preview(State(st): S, Path(id): Path<i64>, Json(b): Json<VersionBody>) -> R<Value> {
    let path = clean_path(&b.path)?;
    let v = db(&st, move |s, app| {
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

async fn version_rename(State(st): S, Path((id, vid)): Path<(i64, i64)>, Json(b): Json<VersionBody>) -> R<Value> {
    let name = b.name.unwrap_or_default();
    db(&st, move |s, _| Ok(unilang_ops::versions::rename(s, id, vid, &name)?)).await?;
    st.runner.notify_changed(Some(id));
    Ok(Json(json!({ "ok": true })))
}

async fn version_delete(State(st): S, Path((id, vid)): Path<(i64, i64)>) -> R<Value> {
    db(&st, move |s, _| Ok(unilang_ops::versions::delete(s, id, vid)?)).await?;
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

async fn version_activate(State(st): S, Path(id): Path<i64>, Json(b): Json<ActivateBody>) -> R<Value> {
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
    let v = db(&st, move |s, _| {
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
    let v = db(&st, move |s, app| {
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
    let v = db(&st, move |s, _| {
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
struct TmQuery {
    q: String,
    game: Option<String>,
    min: Option<u8>,
}

async fn tm_search(State(st): S, Query(q): Query<TmQuery>) -> R<Value> {
    let v = db(&st, move |s, _| {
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
    let tail: String = v.chars().rev().take(4).collect::<Vec<_>>().into_iter().rev().collect();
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

/// 引擎出错的说明：给界面一个短标签和下一步怎么做。
fn error_json(e: &unilang_mt::EngineError) -> Value {
    use unilang_mt::EngineError::*;
    let (code, label) = match e {
        Quota(_) => ("quota", "额度用完"),
        RateLimited { .. } => ("rate", "被限流"),
        Auth(_) => ("auth", "密钥无效"),
        Config(m) if m.contains("找不到密钥") || m.contains("缺少") => ("nokey", "未填密钥"),
        Config(_) => ("config", "配置有误"),
        Network(_) => ("network", "连不上"),
        Server { .. } => ("server", "服务出错"),
        Client { .. } => ("client", "请求被拒"),
        BadResponse(_) => ("bad", "返回异常"),
    };
    json!({ "code": code, "label": label, "detail": e.to_string() })
}

/// 本机 Ollama 是否在运行（只看 11434 端口能不能连上）。
fn ollama_running() -> bool {
    std::net::TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], 11434)),
        std::time::Duration::from_millis(300),
    )
    .is_ok()
}

async fn engines(State(st): S) -> R<Value> {
    let path = st.engines_path.clone();
    let tests = st.engine_tests.lock().expect("测试结果锁").clone();
    let v = db(&st, move |s, _| {
        let cfg = unilang_ops::env::load_engines_or_empty(&path)?;
        let month = unilang_mt::engines::utc_month_now();
        let mut items = Vec::new();
        for e in &cfg.engines {
            let u = s.usage(&e.id, &month)?;
            let built = e.build().err();
            items.push(json!({
                "id": e.id,
                "kind": kind_name(e.kind),
                "llm": e.kind == unilang_mt::config::Kind::Openai,
                "enabled": e.enabled,
                "ready": built.is_none(),
                "problem": built.as_ref().map(|x| x.to_string()),
                "error": built.as_ref().map(error_json).or_else(|| tests.get(&e.id).cloned()),
                "used": u.chars,
                "limit": e.monthly_chars,
                "exhausted": u.exhausted,
                "exhausted_note": u.note,
                "region": e.region,
                "model": e.model,
                "base_url": e.base_url,
                "json_mode": e.json_mode,
                "key_hint": key_hint(&e.key),
                "secret_hint": key_hint(&e.secret),
            }));
        }
        Ok(json!({
            "configured": path.exists(),
            "path": path.display().to_string(),
            "month": month,
            "ollama": ollama_running(),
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
    key: Option<String>,
    secret: Option<String>,
}

impl EngineBody {
    fn input(self, id: String) -> unilang_ops::env::EngineInput {
        unilang_ops::env::EngineInput {
            id,
            kind: self.kind,
            enabled: self.enabled,
            monthly_chars: self.limit_set.then_some(self.monthly_chars.filter(|n| *n > 0)),
            region: self.region,
            model: self.model,
            base_url: self.base_url,
            json_mode: self.json_mode,
            key: self.key,
            secret: self.secret,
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

/// 「试一句」：用界面上还没保存的设置（含新填的密钥）翻译一句。不记用量。
async fn engine_test(State(st): S, Json(b): Json<EngineTestBody>) -> R<Value> {
    if b.text.trim().is_empty() || b.text.chars().count() > 500 {
        return Err(ApiError(StatusCode::BAD_REQUEST, "试译内容要在 1~500 字之间".into()));
    }
    let path = st.engines_path.clone();
    let id = b.id.clone();
    let (text, target) = (b.text, b.target);
    let inp = b.engine.input(b.id);
    let r = tokio::task::spawn_blocking(move || -> Result<Value, ApiError> {
        let cfg = unilang_ops::env::load_engines_or_empty(&path)?;
        let c = unilang_ops::env::merge_engine(cfg.get(&inp.id), &inp)?;
        Ok(match unilang_ops::env::test_engine(&c, &text, &target) {
            Ok((out, ms)) => json!({ "ok": true, "text": out, "ms": ms as u64 }),
            Err(e) => json!({ "ok": false, "error": error_json(&e) }),
        })
    })
    .await
    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    // 记住失败原因，列表里显示「密钥无效」等；成功就清掉。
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
    let v = db(&st, move |s, _| {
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
        return Err(ApiError(StatusCode::BAD_REQUEST, format!("个人模式不支持 `{id}`")));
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
    s.save(&st.settings_path)?;
    *st.settings.lock().expect("设置锁") = s.clone();
    Ok(Json(s))
}
