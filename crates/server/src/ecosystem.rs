//! LurmouSuite local ecosystem registration & `mod.translate.v1` capability API.
//!
//! See `docs/ECOSYSTEM.md` for the full contract:
//! - App card at `%LOCALAPPDATA%\LurmouSuite\apps\unilang.json` (atomic `.tmp` -> `rename`).
//! - 5 HTTP endpoints under `/api/v1/...` supporting Kenshi incremental `.mod`
//!   Chinese patch preview, async translation sync, snapshot fallback, SSE
//!   progress stream, and safe cancellation.

use std::collections::{HashMap, HashSet};
use std::convert::Infallible;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use axum::Json;
use axum::extract::{Path as AxumPath, State};
use axum::http::StatusCode;
use axum::response::sse::{Event, KeepAlive, Sse};
use futures_util::Stream;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::sync::broadcast;
use tokio_stream::StreamExt;
use tokio_stream::wrappers::BroadcastStream;
use unilang_core::{Origin, State as UState, Status};
use unilang_games::kenshi::{
    KenshiModInput, PATCH_FILENAME, analyze_load_order, build_override_records, is_kenshi_running,
    patch_path, write_kenshi_patch_mod,
};
use unilang_mt::llm::{Context as LlmContext, Item as LlmItem, OpenAiCompat};
use unilang_mt::{
    Batch, Built, Engine, EngineError, EnginesConfig, MaskStyle, Masked, Masker,
    translate_with_retry,
};
use unilang_ops::terms::{self, Langs};
use unilang_ops::tm as ops_tm;
use unilang_ops::translate::sanity_check;
use unilang_store::{Store, TmNew};
use unilang_termbase::{Matcher, Term, Violation, eligible_for_glossary_exact};
use unilang_tm::{norm_hash, normalize};

use crate::api::{ApiError, R, S};
use crate::{info_path, now};

const APP_CARD_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeadlessLaunch {
    pub exe: String,
    pub args: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiLaunch {
    pub exe: Option<String>,
    pub url_template: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppCard {
    pub schema_version: u32,
    pub id: String,
    pub name: String,
    pub version: String,
    pub capabilities: Vec<String>,
    pub games: Vec<String>,
    pub runtime_file: String,
    pub headless_launch: Option<HeadlessLaunch>,
    pub ui_launch: UiLaunch,
    pub updated_at: i64,
}

/// Shared LurmouSuite app discovery directory (`%LOCALAPPDATA%\LurmouSuite\apps`).
pub fn ecosystem_apps_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .map(|p| p.join("LurmouSuite").join("apps"))
    }
    #[cfg(not(windows))]
    {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local").join("share"))
            })
            .map(|p| p.join("LurmouSuite").join("apps"))
    }
}

fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("unilang.json");
    let tmp = path.with_file_name(format!("{name}.tmp"));
    std::fs::write(&tmp, bytes)?;
    // std rename 在 Windows 上同样替换已有文件；先删再 rename 只会留下
    // 两步之间崩溃时名片消失的窗口。
    if let Err(e) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    Ok(())
}

fn detect_launch_binaries() -> (Option<HeadlessLaunch>, Option<String>) {
    let Ok(exe) = std::env::current_exe() else {
        return (None, None);
    };
    let dir = exe.parent();
    let exe_name = exe
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    #[cfg(windows)]
    let (cli_name, ui_name) = ("unilang.exe", "unilang-desktop.exe");
    #[cfg(not(windows))]
    let (cli_name, ui_name) = ("unilang", "unilang-desktop");

    let cli_path = if exe_name == cli_name {
        Some(exe.clone())
    } else {
        dir.map(|d| d.join(cli_name)).filter(|p| p.exists())
    };
    let ui_path = if exe_name == ui_name {
        Some(exe.clone())
    } else {
        dir.map(|d| d.join(ui_name)).filter(|p| p.exists())
    };

    let headless = cli_path.map(|p| HeadlessLaunch {
        exe: p.to_string_lossy().into_owned(),
        args: vec!["serve".into(), "--idle-exit-min".into(), "15".into()],
    });
    let ui = ui_path.map(|p| p.to_string_lossy().into_owned());
    (headless, ui)
}

/// Atomically write `%LOCALAPPDATA%\LurmouSuite\apps\unilang.json`.
pub fn register_app_card(data_dir: &Path) {
    let Some(dir) = ecosystem_apps_dir() else {
        return;
    };
    let (headless_launch, ui_exe) = detect_launch_binaries();
    let games: Vec<String> = unilang_profiles::Registry::builtin()
        .map(|r| r.all().map(|p| p.id.clone()).collect())
        .unwrap_or_else(|_| vec!["kenshi".into(), "barotrauma".into(), "minecraft".into()]);
    let card = AppCard {
        schema_version: APP_CARD_SCHEMA_VERSION,
        id: "unilang".into(),
        name: "Unilang".into(),
        version: env!("CARGO_PKG_VERSION").into(),
        capabilities: vec!["mod.translate.v1".into(), "units.translate.v1".into()],
        games,
        runtime_file: info_path(data_dir).to_string_lossy().into_owned(),
        headless_launch,
        ui_launch: UiLaunch {
            exe: ui_exe,
            url_template: "http://127.0.0.1:{port}/{route}".into(),
        },
        updated_at: now(),
    };
    if let Ok(bytes) = serde_json::to_vec_pretty(&card) {
        let target = dir.join("unilang.json");
        if let Err(err) = write_atomic(&target, &bytes) {
            crate::diag::log_error(&format!("写入生态名片失败 ({}): {err}", target.display()));
        }
    }
}

// ---------------------------------------------------------------------------
// mod.translate.v1 request / response types & async job manager
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModInputDto {
    pub id: String,
    pub name: String,
    pub path: String,
    #[serde(default = "yes")]
    pub enabled: bool,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranslatePreviewReq {
    pub game: String,
    pub game_path: String,
    #[serde(default = "default_target_lang")]
    pub target_lang: String,
    #[serde(default)]
    pub mods: Vec<ModInputDto>,
}

fn default_target_lang() -> String {
    "zh-CN".into()
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranslateSyncOptions {
    #[serde(default = "yes")]
    pub use_mt: bool,
    #[serde(default)]
    pub exclude_mods: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TranslateSyncReq {
    pub game: String,
    pub game_path: String,
    #[serde(default = "default_target_lang")]
    pub target_lang: String,
    #[serde(default)]
    pub mods: Vec<ModInputDto>,
    #[serde(default)]
    pub options: TranslateSyncOptions,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TranslateJobSnapshot {
    pub job_id: String,
    pub state: String,
    pub done: usize,
    pub total: usize,
    pub current_mod: Option<String>,
    pub message: String,
    pub patch_filename: String,
    pub patch_path: Option<String>,
    pub error: Option<String>,
}

impl TranslateJobSnapshot {
    fn is_terminal(&self) -> bool {
        matches!(self.state.as_str(), "succeeded" | "failed" | "cancelled")
    }
}

struct EcoJobEntry {
    dedup_key: String,
    snapshot: TranslateJobSnapshot,
    cancel: Arc<AtomicBool>,
    tx: broadcast::Sender<TranslateJobSnapshot>,
}

pub(crate) struct EcoJobs {
    next_id: AtomicU64,
    jobs: Mutex<HashMap<String, EcoJobEntry>>,
}

impl EcoJobs {
    pub fn new() -> Self {
        Self {
            next_id: AtomicU64::new(1),
            jobs: Mutex::new(HashMap::new()),
        }
    }

    fn snapshot(&self, job_id: &str) -> Option<TranslateJobSnapshot> {
        self.jobs
            .lock()
            .ok()?
            .get(job_id)
            .map(|e| e.snapshot.clone())
    }

    fn subscribe(
        &self,
        job_id: &str,
    ) -> Option<(
        TranslateJobSnapshot,
        broadcast::Receiver<TranslateJobSnapshot>,
    )> {
        let guard = self.jobs.lock().ok()?;
        let entry = guard.get(job_id)?;
        Some((entry.snapshot.clone(), entry.tx.subscribe()))
    }

    fn cancel(&self, job_id: &str) -> Option<bool> {
        let guard = self.jobs.lock().ok()?;
        let entry = guard.get(job_id)?;
        if entry.snapshot.is_terminal() {
            return Some(false);
        }
        entry.cancel.store(true, Ordering::Relaxed);
        Some(true)
    }

    pub(crate) fn has_active(&self) -> bool {
        self.jobs
            .lock()
            .map(|g| g.values().any(|e| !e.snapshot.is_terminal()))
            .unwrap_or(false)
    }

    fn update(&self, job_id: &str, mutator: impl FnOnce(&mut TranslateJobSnapshot)) {
        if let Ok(mut guard) = self.jobs.lock()
            && let Some(entry) = guard.get_mut(job_id)
        {
            mutator(&mut entry.snapshot);
            let _ = entry.tx.send(entry.snapshot.clone());
        }
    }
}

fn has_enabled_engine(engines_path: &Path) -> bool {
    let Ok(text) = std::fs::read_to_string(engines_path) else {
        return false;
    };
    let Ok(cfg) = EnginesConfig::from_toml(&text) else {
        return false;
    };
    cfg.engines.iter().any(|e| e.enabled)
}

fn to_kenshi_inputs(mods: &[ModInputDto]) -> Vec<KenshiModInput> {
    mods.iter()
        .map(|m| KenshiModInput {
            id: m.id.clone(),
            name: m.name.clone(),
            path: PathBuf::from(&m.path),
            enabled: m.enabled,
        })
        .collect()
}

pub(crate) async fn v1_translate_preview(
    State(st): S,
    Json(req): Json<TranslatePreviewReq>,
) -> R<Value> {
    if !req.game.eq_ignore_ascii_case("kenshi") {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            format!("mod.translate.v1 暂不支持游戏 `{}`", req.game),
        ));
    }

    let engines_path = st.engines_path.clone();
    let mods = to_kenshi_inputs(&req.mods);
    let target_lang = req.target_lang.clone();

    let result = tokio::task::spawn_blocking(move || {
        let analysis = analyze_load_order(&mods, &[]);
        let has_engine = has_enabled_engine(&engines_path);
        let running_game = is_kenshi_running().is_some();

        let mod_rows: Vec<Value> = analysis
            .mods
            .into_iter()
            .map(|m| {
                json!({
                    "id": m.id,
                    "name": m.name,
                    "totalUnits": m.total_units,
                    "translatedUnits": m.translated_units,
                    "missingUnits": m.missing_units,
                    "missingChars": m.missing_chars,
                    "skipped": m.skipped,
                    "reason": m.reason,
                })
            })
            .collect();

        json!({
            "game": "kenshi",
            "targetLang": target_lang,
            "hasEngine": true,
            "hasConfiguredEngine": has_engine,
            "usingFreeFallback": !has_engine,
            "runningGame": running_game,
            "patchFilename": PATCH_FILENAME,
            "totalMissingUnits": analysis.total_missing_units,
            "missingChars": analysis.missing_chars,
            "mods": mod_rows,
        })
    })
    .await
    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

    Ok(Json(result))
}

pub(crate) async fn v1_translate_sync(State(st): S, Json(req): Json<TranslateSyncReq>) -> R<Value> {
    if !req.game.eq_ignore_ascii_case("kenshi") {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            format!("mod.translate.v1 暂不支持游戏 `{}`", req.game),
        ));
    }
    if req.game_path.trim().is_empty() {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "缺少 gamePath 参数".into(),
        ));
    }
    if let Some(proc_name) = is_kenshi_running() {
        return Err(ApiError(
            StatusCode::CONFLICT,
            format!("游戏正在运行（{proc_name}），请先退出 Kenshi 再生成汉化补丁"),
        ));
    }

    let dedup_key = format!("kenshi::{}", req.game_path.trim().to_ascii_lowercase());
    let (job_id, cancel_flag, deduplicated) = {
        let mut guard = st
            .eco_jobs
            .jobs
            .lock()
            .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "任务表锁损坏".into()))?;
        if let Some((existing_id, _)) = guard
            .iter()
            .find(|(_, e)| e.dedup_key == dedup_key && !e.snapshot.is_terminal())
        {
            (existing_id.clone(), Arc::new(AtomicBool::new(false)), true)
        } else {
            let seq = st.eco_jobs.next_id.fetch_add(1, Ordering::Relaxed);
            let id = format!("eco-{seq}");
            let cancel = Arc::new(AtomicBool::new(false));
            let (tx, _) = broadcast::channel(64);
            let snapshot = TranslateJobSnapshot {
                job_id: id.clone(),
                state: "queued".into(),
                done: 0,
                total: 0,
                current_mod: None,
                message: "准备扫描模组...".into(),
                patch_filename: PATCH_FILENAME.into(),
                patch_path: None,
                error: None,
            };
            guard.insert(
                id.clone(),
                EcoJobEntry {
                    dedup_key,
                    snapshot,
                    cancel: cancel.clone(),
                    tx,
                },
            );
            (id, cancel, false)
        }
    };

    if deduplicated {
        return Ok(Json(json!({
            "jobId": job_id,
            "deduplicated": true,
        })));
    }

    let st_bg = st.clone();
    let job_id_bg = job_id.clone();
    std::thread::spawn(move || {
        run_kenshi_sync_job(&st_bg, &job_id_bg, req, cancel_flag);
    });

    Ok(Json(json!({
        "jobId": job_id,
        "deduplicated": false,
    })))
}

fn run_kenshi_sync_job(
    st: &Arc<crate::AppState>,
    job_id: &str,
    req: TranslateSyncReq,
    cancel: Arc<AtomicBool>,
) {
    st.eco_jobs.update(job_id, |s| {
        s.state = "running".into();
        s.message = "正在解析启用模组...".into();
    });

    let mods = to_kenshi_inputs(&req.mods);
    let analysis = analyze_load_order(&mods, &req.options.exclude_mods);
    let total = analysis.missing.len();

    st.eco_jobs.update(job_id, |s| {
        s.total = total;
        s.message = format!("共发现 {total} 条待翻译文本");
    });

    if total == 0 {
        let out_path = patch_path(Path::new(&req.game_path));
        if let Err(err) = write_kenshi_patch_mod(&out_path, &[], &[]) {
            st.eco_jobs.update(job_id, |s| {
                s.state = "failed".into();
                s.error = Some(err.to_string());
                s.message = format!("写出空补丁失败：{err}");
            });
            return;
        }
        st.eco_jobs.update(job_id, |s| {
            s.state = "succeeded".into();
            s.done = 0;
            s.total = 0;
            s.patch_path = Some(out_path.to_string_lossy().into_owned());
            s.message = "所有启用模组均已汉化，无需额外翻译".into();
        });
        return;
    }

    let store = match Store::open(&st.db_path) {
        Ok(s) => s,
        Err(err) => {
            st.eco_jobs.update(job_id, |s| {
                s.state = "failed".into();
                s.error = Some(err.to_string());
                s.message = format!("打开 Unilang 数据库失败：{err}");
            });
            return;
        }
    };

    // Pass 0 (SSOT): register Kenshi mods & units into Unilang's main SQLite store
    // so users can proofread in Unilang Desktop / Mobile PWA, and human edits always win.
    let mod_meta: HashMap<String, (String, String)> = req
        .mods
        .iter()
        .map(|m| (m.id.clone(), (m.name.clone(), m.path.clone())))
        .collect();
    let _ = store.upsert_game("kenshi", "Kenshi");
    let game_brief = store
        .game_brief("kenshi")
        .ok()
        .flatten()
        .or_else(|| st.reg.get("kenshi").ok().and_then(|p| p.llm_brief.clone()));
    let matcher = terms::matcher(&store, "kenshi", None, &Langs::new("en", "zh-Hans"))
        .unwrap_or_else(|_| Arc::new(Matcher::new(Vec::new())));
    type UnitIndex = HashMap<String, (i64, String)>;
    let mut mod_res_cache: HashMap<String, (i64, UnitIndex)> = HashMap::new();
    let mut entry_unit_ids: HashMap<String, i64> = HashMap::new();

    // Pass 1: resolve existing main-store translations (human edits > reviewed > translated),
    // exact TM hits, then exact approved glossary hits.
    let mut translated_pairs: Vec<(unilang_games::kenshi::KenshiStringEntry, String)> = Vec::new();
    let mut pending_mt: Vec<unilang_games::kenshi::KenshiStringEntry> = Vec::new();
    let mut done = 0usize;
    let mut from_store = 0usize;
    let mut from_tm = 0usize;
    let mut from_glossary = 0usize;

    for (seq, entry) in analysis.missing.into_iter().enumerate() {
        let unit_key = format!("{}:{}:{:?}", entry.item_type, entry.string_id, entry.field);
        let full_key = format!("{}::{}", entry.mod_id, unit_key);
        let (res_id, existing_units) =
            mod_res_cache
                .entry(entry.mod_id.clone())
                .or_insert_with(|| {
                    let (mname, mpath) =
                        mod_meta.get(&entry.mod_id).cloned().unwrap_or_else(|| {
                            (
                                entry.mod_id.clone(),
                                format!("sync://kenshi/{}", entry.mod_id),
                            )
                        });
                    let mid = store.upsert_mod("kenshi", &mname, &mpath).unwrap_or(0);
                    let rid = if mid > 0 {
                        store
                            .upsert_resource(
                                mid,
                                0,
                                "external",
                                &entry.mod_id,
                                PATCH_FILENAME,
                                "en",
                                "zh-Hans",
                            )
                            .unwrap_or(0)
                    } else {
                        0
                    };
                    let map = if rid > 0 {
                        store
                            .units(rid)
                            .unwrap_or_default()
                            .into_iter()
                            .map(|u| (u.key, (u.id, u.source_hash)))
                            .collect()
                    } else {
                        HashMap::new()
                    };
                    (rid, map)
                });

        let shash = norm_hash(&entry.text);
        let uid = if *res_id > 0 {
            if let Some(&(existing_id, ref old_hash)) = existing_units.get(&unit_key) {
                if old_hash != &shash {
                    let _ = store.update_unit(existing_id, seq as i64, &entry.text, &shash, false);
                }
                existing_id
            } else if let Ok(new_id) =
                store.insert_unit(*res_id, seq as i64, &unit_key, &entry.text, &shash)
            {
                existing_units.insert(unit_key.clone(), (new_id, shash.clone()));
                new_id
            } else {
                0
            }
        } else {
            0
        };
        if uid > 0 {
            entry_unit_ids.insert(full_key.clone(), uid);
            // SSOT: if main store already has a non-empty translation (especially human reviewed/final/locked), use it!
            if let Ok(Some(tr)) = store.translation(uid, "zh-Hans")
                && let Some(txt) = tr.text.filter(|t| !t.trim().is_empty())
            {
                translated_pairs.push((entry, txt));
                done += 1;
                from_store += 1;
                continue;
            }
        }

        if let Ok(hits) = store.tm_exact(&shash, "en", "zh-Hans", "kenshi")
            && let Some(hit) = hits.first()
        {
            if uid > 0 {
                let _ = store.put_translation(
                    uid,
                    "zh-Hans",
                    Some(&hit.target),
                    Status {
                        state: UState::Translated,
                        locked: false,
                        doubt: false,
                        has_text: true,
                    },
                    Some(Origin::Tm),
                );
            }
            translated_pairs.push((entry, hit.target.clone()));
            done += 1;
            from_tm += 1;
            continue;
        }

        let field_hint = format!("{:?}", entry.field);
        if eligible_for_glossary_exact(&entry.text, Some(&field_hint), false)
            && let Some(term) = matcher.exact(&entry.text)
        {
            if uid > 0 {
                let _ = store.put_translation(
                    uid,
                    "zh-Hans",
                    Some(&term.target),
                    Status {
                        state: UState::Translated,
                        locked: false,
                        doubt: false,
                        has_text: true,
                    },
                    Some(Origin::Glossary),
                );
            }
            translated_pairs.push((entry, term.target.clone()));
            done += 1;
            from_glossary += 1;
            continue;
        }
        pending_mt.push(entry);
    }

    st.eco_jobs.update(job_id, |s| {
        s.done = done;
        s.message = format!(
            "主库命中 {from_store} 条 / 记忆命中 {from_tm} 条 / 术语命中 {from_glossary} 条，准备翻译剩余 {} 条...",
            pending_mt.len()
        );
    });

    // Pass 2: translate remaining strings via configured Unilang engine chain
    // (LLM with game brief + matched glossary + QA retry, MT with CJK proper-noun lock,
    // and automatic degradation to built-in free web MT on engine failure).
    if req.options.use_mt && !pending_mt.is_empty() {
        let engines = build_enabled_built_engines(&st.engines_path);
        let rt = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(rt) => rt,
            Err(err) => {
                st.eco_jobs.update(job_id, |s| {
                    s.state = "failed".into();
                    s.error = Some(err.to_string());
                    s.message = format!("初始化异步运行时失败：{err}");
                });
                return;
            }
        };

        let extra_patterns = st
            .settings
            .lock()
            .map(|s| s.protect_patterns.clone())
            .unwrap_or_default();
        let base_patterns = st
            .reg
            .get(&req.game)
            .map(|p| p.placeholders.as_slice())
            .unwrap_or(&[]);
        let masker = Masker::with_extra(base_patterns, &extra_patterns);
        let chunk_cap = engines
            .first()
            .map(|e| e.engine().max_batch())
            .unwrap_or(20)
            .max(1);

        let mut engine_idx = 0usize;
        for chunk in pending_mt.chunks(chunk_cap) {
            if cancel.load(Ordering::Relaxed) {
                st.eco_jobs.update(job_id, |s| {
                    s.state = "cancelled".into();
                    s.done = done;
                    s.message = format!("已安全取消（已完成 {done}/{total} 条并写入翻译记忆）");
                });
                return;
            }

            let current_mod = chunk.first().map(|e| e.mod_id.clone());
            st.eco_jobs.update(job_id, |s| {
                s.done = done;
                s.current_mod = current_mod.clone();
                s.message = format!(
                    "正在翻译 {} ({done}/{total})...",
                    current_mod.as_deref().unwrap_or("Kenshi")
                );
            });

            let stream_chunk: Vec<(usize, i64, StreamUnitIn)> = chunk
                .iter()
                .enumerate()
                .map(|(i, e)| {
                    (
                        i,
                        0i64,
                        StreamUnitIn {
                            key: format!("{}:{}:{:?}", e.item_type, e.string_id, e.field),
                            source: e.text.clone(),
                            existing_target: None,
                            field_type: Some(format!("{:?}", e.field)),
                            related: Vec::new(),
                        },
                    )
                })
                .collect();

            let mut chunk_results: HashMap<usize, (String, Vec<String>)> = HashMap::new();
            while engine_idx < engines.len() {
                match &engines[engine_idx] {
                    Built::Llm(llm) => {
                        let style = llm.mask_style();
                        let masked: Vec<_> =
                            chunk.iter().map(|e| masker.mask(&e.text, style)).collect();
                        let src_refs: Vec<&str> = chunk.iter().map(|e| e.text.as_str()).collect();
                        let (batch_terms, batch_forbidden) =
                            collect_batch_terms(&matcher, &src_refs, 24);
                        let ctx = LlmContext {
                            game: Some("Kenshi".into()),
                            game_brief: game_brief.clone(),
                            mod_name: current_mod.clone(),
                            terms: batch_terms,
                            forbidden_terms: batch_forbidden,
                            ..LlmContext::default()
                        };
                        match rt.block_on(refine_chunk_with_qa_and_salvage(
                            llm,
                            &stream_chunk,
                            &masked,
                            style,
                            &matcher,
                            "zh-Hans",
                            &ctx,
                        )) {
                            Ok((accepted, _)) if !accepted.is_empty() => {
                                chunk_results = accepted;
                                break;
                            }
                            _ => engine_idx += 1,
                        }
                    }
                    Built::Mt(eng) => {
                        let style = eng.mask_style();
                        let masked: Vec<_> =
                            chunk.iter().map(|e| masker.mask(&e.text, style)).collect();
                        let term_masked_pairs: Vec<(String, Vec<(String, String)>)> = masked
                            .iter()
                            .map(|m| mask_proper_noun_terms(&m.text, &matcher))
                            .collect();
                        let batch = Batch {
                            texts: term_masked_pairs.iter().map(|(t, _)| t.clone()).collect(),
                            source_lang: "en".into(),
                            target_lang: "zh-Hans".into(),
                        };
                        match rt.block_on(translate_with_retry(eng.as_ref(), &batch, 2)) {
                            Ok(out) if out.len() == chunk.len() => {
                                // 令牌完整性失败的条目不落库，留给下方免费 MT 降级。
                                let (accepted, _) = accept_mt_batch(
                                    out,
                                    &masked,
                                    &term_masked_pairs,
                                    style,
                                    &matcher,
                                    |local_i| &chunk[local_i].text,
                                );
                                chunk_results = accepted;
                                break;
                            }
                            _ => engine_idx += 1,
                        }
                    }
                }
            }

            // Automatic degradation to built-in free web MT with CJK proper-noun locking
            // for any entry not covered by configured engines.
            for (local_i, entry) in chunk.iter().enumerate() {
                if chunk_results.contains_key(&local_i) {
                    continue;
                }
                let m = masker.mask(&entry.text, MaskStyle::Brackets);
                let (term_masked, slots) = mask_proper_noun_terms(&m.text, &matcher);
                let raw = if !slots.is_empty() {
                    if let Some(res) =
                        rt.block_on(translate_free_with_chunking(&term_masked, "en", "zh-Hans"))
                        && let Some(restored) = unmask_proper_noun_terms(&res, &slots)
                    {
                        Some(restored)
                    } else {
                        rt.block_on(translate_free_with_chunking(&m.text, "en", "zh-Hans"))
                    }
                } else {
                    rt.block_on(translate_free_with_chunking(&m.text, "en", "zh-Hans"))
                };
                if let Some(zh) = raw
                    && let Ok(unmasked_raw) = Masker::unmask(&zh, &m, MaskStyle::Brackets)
                {
                    let (unmasked, warnings) = finalize_free_mt_translation(
                        &matcher,
                        &entry.text,
                        &unmasked_raw,
                        "en",
                        "zh-Hans",
                        &entry.mod_id,
                    );
                    chunk_results.insert(local_i, (unmasked, warnings));
                }
            }

            for (local_i, entry) in chunk.iter().cloned().enumerate() {
                let Some((zh, warnings)) = chunk_results.remove(&local_i) else {
                    continue;
                };
                let has_doubt = !warnings.is_empty();
                let norm = normalize(&entry.text);
                let hash = norm_hash(&entry.text);
                let full_key = format!(
                    "{}::{}:{}:{:?}",
                    entry.mod_id, entry.item_type, entry.string_id, entry.field
                );
                if let Some(&uid) = entry_unit_ids.get(&full_key) {
                    let _ = store.put_translation(
                        uid,
                        "zh-Hans",
                        Some(&zh),
                        Status {
                            state: UState::Translated,
                            locked: false,
                            doubt: has_doubt,
                            has_text: true,
                        },
                        Some(Origin::Mt),
                    );
                }
                if !has_doubt {
                    let _ = store.tm_upsert(&TmNew {
                        source_lang: "en",
                        target_lang: "zh-Hans",
                        source: &entry.text,
                        norm: &norm,
                        norm_hash: &hash,
                        target: &zh,
                        game_id: "kenshi",
                        mod_name: Some(&entry.mod_id),
                        key: Some(&entry.string_id),
                        quality: "translated",
                        origin: "ecosystem-sync",
                    });
                }
                translated_pairs.push((entry, zh));
                done += 1;
            }
        }
    }

    if cancel.load(Ordering::Relaxed) {
        st.eco_jobs.update(job_id, |s| {
            s.state = "cancelled".into();
            s.done = done;
            s.message = format!("已安全取消（已完成 {done}/{total} 条）");
        });
        return;
    }

    let mut deps_seen = HashSet::new();
    let mut deps = Vec::new();
    for (entry, _) in &translated_pairs {
        if deps_seen.insert(entry.mod_id.clone()) {
            deps.push(entry.mod_id.clone());
        }
    }

    let overrides = build_override_records(&translated_pairs);
    let out_path = patch_path(Path::new(&req.game_path));
    if let Err(err) = write_kenshi_patch_mod(&out_path, &deps, &overrides) {
        st.eco_jobs.update(job_id, |s| {
            s.state = "failed".into();
            s.done = done;
            s.error = Some(err.to_string());
            s.message = format!("写入汉化补丁失败：{err}");
        });
        return;
    }

    st.runner.notify_changed(None);
    st.eco_jobs.update(job_id, |s| {
        s.state = "succeeded".into();
        s.done = done;
        s.total = total;
        s.patch_path = Some(out_path.to_string_lossy().into_owned());
        s.message = format!(
            "已生成 {PATCH_FILENAME}（{} 条记录覆盖，共 {done} 处文本，已同步入主库）",
            overrides.len()
        );
    });
}

// ---------------------------------------------------------------------------
// units.translate.v1 — Game-agnostic Entry Stream API (SSOT main-store backed)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamUnitIn {
    pub key: String,
    pub source: String,
    #[serde(default)]
    pub existing_target: Option<String>,
    /// Optional concise semantic hint for the LLM (e.g. `"weapon.name"`, `"item.description"`).
    #[serde(default)]
    pub field_type: Option<String>,
    /// Optional read-only sibling snippets from the same game entity (e.g. item name/description).
    #[serde(default)]
    pub related: Vec<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnitsTranslateOptions {
    #[serde(default = "yes")]
    pub use_mt: bool,
}

fn default_source_lang() -> String {
    "en".to_owned()
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnitsTranslateReq {
    pub game: String,
    pub mod_key: String,
    pub mod_name: String,
    #[serde(default = "default_source_lang")]
    pub source_lang: String,
    #[serde(default = "default_target_lang")]
    pub target_lang: String,
    #[serde(default)]
    pub units: Vec<StreamUnitIn>,
    #[serde(default)]
    pub options: UnitsTranslateOptions,
}

fn is_cjk_target_lang(target_lang: &str) -> bool {
    matches!(
        unilang_core::lang::canonical(target_lang).as_str(),
        "zh-Hans" | "zh-Hant" | "ja" | "ko"
    )
}

/// Common English words that may collide with capitalized single-word proper
/// nouns in game glossaries (e.g. `Light` armor vs. "light source"). Terms with
/// explicit `forbidden` mistranslation traps bypass this guard.
fn is_common_word_collision(lower: &str) -> bool {
    matches!(
        lower,
        "light"
            | "heavy"
            | "dark"
            | "iron"
            | "steel"
            | "blood"
            | "stone"
            | "bone"
            | "sand"
            | "dust"
            | "fog"
            | "black"
            | "white"
            | "green"
            | "blue"
            | "red"
            | "gold"
            | "silver"
            | "dead"
            | "lost"
            | "free"
            | "new"
            | "old"
            | "high"
            | "low"
            | "east"
            | "west"
            | "north"
            | "south"
            | "star"
            | "sun"
            | "moon"
            | "wind"
            | "rain"
            | "fire"
            | "ice"
            | "water"
            | "wood"
            | "skin"
            | "head"
            | "hand"
            | "back"
            | "side"
            | "name"
            | "time"
            | "day"
            | "night"
            | "life"
            | "death"
            | "home"
            | "town"
            | "city"
            | "camp"
            | "base"
            | "gate"
            | "wall"
            | "door"
            | "road"
            | "path"
            | "hill"
            | "lake"
            | "port"
            | "fort"
            | "keep"
            | "king"
            | "lord"
            | "lady"
            | "boss"
            | "hero"
            | "pack"
            | "ring"
            | "band"
            | "mark"
            | "edge"
            | "fall"
            | "rise"
            | "hunt"
            | "raid"
            | "test"
            | "item"
            | "none"
            | "null"
            | "true"
            | "false"
            | "start"
            | "stop"
            | "open"
            | "close"
            | "save"
            | "load"
            | "exit"
            | "quit"
            | "help"
            | "info"
            | "menu"
            | "list"
            | "map"
            | "book"
            | "note"
            | "text"
            | "word"
            | "line"
            | "page"
            | "type"
            | "mode"
            | "size"
            | "cost"
            | "sell"
            | "buy"
            | "use"
            | "get"
            | "set"
            | "run"
            | "wait"
            | "look"
            | "move"
            | "hold"
            | "rest"
            | "wake"
            | "read"
            | "talk"
            | "give"
            | "take"
            | "drop"
            | "make"
            | "find"
            | "kill"
            | "hurt"
            | "heal"
            | "food"
            | "meat"
            | "fish"
            | "salt"
            | "silk"
            | "wool"
            | "hide"
            | "bark"
            | "seed"
            | "crop"
            | "farm"
            | "mine"
            | "shop"
            | "work"
            | "task"
            | "plan"
            | "safe"
            | "sure"
            | "fair"
            | "fine"
            | "good"
            | "best"
            | "real"
            | "hard"
            | "soft"
            | "fast"
            | "slow"
            | "warm"
            | "cool"
            | "cold"
            | "heat"
            | "burn"
            | "cut"
            | "hit"
            | "own"
            | "any"
            | "all"
    )
}

fn has_whole_word_boundaries(text: &str, start: usize, end: usize) -> bool {
    let before_ok = text[..start]
        .chars()
        .next_back()
        .is_none_or(|c| !c.is_alphanumeric() && c != '_');
    let after_ok = text[end..]
        .chars()
        .next()
        .is_none_or(|c| !c.is_alphanumeric() && c != '_');
    before_ok && after_ok
}

/// Proper-noun & high-risk term masker for MT / built-in free web MT on CJK targets:
/// masks multi-word capitalized proper nouns (e.g. `Holy Nation`, `Dust Bandit`),
/// single-word terms that declare explicit `forbidden` mistranslation traps (e.g.
/// `cats`, `Skeleton`, `Shek`, `Mongrel`, `Meitou`), and approved capitalized
/// single-word proper nouns when the matched occurrence itself is capitalized and
/// passes whole-word boundary and common-word collision guards (so `"cross the desert"`
/// is not over-replaced by a `Cross` manufacturer term).
fn mask_proper_noun_terms(text: &str, matcher: &Matcher) -> (String, Vec<(String, String)>) {
    if matcher.is_empty() || text.trim().is_empty() {
        return (text.to_owned(), Vec::new());
    }
    let hits = matcher.find(text);
    if hits.is_empty() {
        return (text.to_owned(), Vec::new());
    }
    let mut out = String::with_capacity(text.len());
    let mut slots: Vec<(String, String)> = Vec::new();
    let mut cursor = 0usize;
    for h in hits {
        if h.range.start < cursor {
            continue;
        }
        let term = &matcher.terms()[h.term];
        if !term.approved {
            continue;
        }
        let src = term.source.trim();
        let src_len = src.chars().count();
        let is_multi_word = src.contains(' ');
        let starts_upper = src.chars().next().is_some_and(|c| c.is_ascii_uppercase());
        let is_all_caps = src
            .chars()
            .filter(|c| c.is_ascii_alphabetic())
            .all(|c| c.is_ascii_uppercase());
        let matched = &text[h.range.start..h.range.end];
        let matched_starts_upper = matched
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_uppercase());
        let has_forbidden = !term.forbidden.is_empty() && src_len >= 3;
        let is_single_proper = !is_multi_word
            && starts_upper
            && matched_starts_upper
            && src_len >= 4
            && !is_common_word_collision(&src.to_ascii_lowercase())
            && has_whole_word_boundaries(text, h.range.start, h.range.end);
        let eligible = (is_multi_word && starts_upper) || has_forbidden || is_single_proper;
        if !eligible || is_all_caps || term.target.contains("XUT") {
            continue;
        }
        let token = format!("XUT{}X", slots.len());
        out.push_str(&text[cursor..h.range.start]);
        out.push_str(&token);
        slots.push((token, term.target.clone()));
        cursor = h.range.end;
    }
    if slots.is_empty() {
        return (text.to_owned(), Vec::new());
    }
    out.push_str(&text[cursor..]);
    (out, slots)
}

fn is_zh_ja_char(c: char) -> bool {
    matches!(
        c as u32,
        0x3000..=0x303F // CJK symbols & punctuation
            | 0x3040..=0x30FF // Hiragana & Katakana
            | 0x3400..=0x4DBF // CJK Ext A
            | 0x4E00..=0x9FFF // CJK Unified Ideographs
            | 0xFF00..=0xFFEF // Fullwidth forms
    )
}

/// Strictly restore `XUT{i}X` tokens after free MT. Returns `None` if any token
/// was dropped, duplicated, or corrupted so callers can safely fall back to plain MT.
/// Also strips stray ASCII spaces that free MT inserts around `XUT{i}X` when both
/// sides are Chinese/Japanese characters (preserving Korean/Latin word spacing).
fn unmask_proper_noun_terms(translated: &str, slots: &[(String, String)]) -> Option<String> {
    if slots.is_empty() {
        return Some(translated.to_owned());
    }
    let mut out = translated.to_owned();
    for (token, target) in slots {
        let token_upper = token.to_ascii_uppercase();
        // 每个槽位令牌必须恰好出现一次：丢失、重复都算完整性失败，
        // 不能把重复出现当成两次合法引用一并替换。
        if out.to_ascii_uppercase().matches(&token_upper).count() != 1 {
            return None;
        }
        let target_starts_cj = target.chars().next().is_some_and(is_zh_ja_char);
        let target_ends_cj = target.chars().last().is_some_and(is_zh_ja_char);
        let mut rebuilt = String::with_capacity(out.len() + target.len());
        let mut search_from = 0usize;
        while let Some(rel) = out[search_from..].to_ascii_uppercase().find(&token_upper) {
            let start = search_from + rel;
            let end = start + token.len();
            let before = &out[search_from..start];
            rebuilt.push_str(before);
            if target_starts_cj && rebuilt.ends_with(' ') {
                let without_sp = &rebuilt[..rebuilt.len() - 1];
                if without_sp.chars().last().is_some_and(is_zh_ja_char) {
                    rebuilt.pop();
                }
            }
            rebuilt.push_str(target);
            let mut next_pos = end;
            if target_ends_cj
                && out[end..].starts_with(' ')
                && out[end + 1..].chars().next().is_some_and(is_zh_ja_char)
            {
                next_pos = end + 1;
            }
            search_from = next_pos;
        }
        rebuilt.push_str(&out[search_from..]);
        out = rebuilt;
    }
    // Reject if any stray/mangled XUT token remains.
    if out.to_ascii_uppercase().contains("XUT") {
        return None;
    }
    Some(out)
}

/// 还原一整条 MT 结果的全部掩码（专名 XUT 槽位 + 占位符 ⟦n⟧）。
/// 任一令牌丢失/重复/损坏都返回 `None`：调用方必须放弃这条结果
/// （走降级或记未翻译），绝不能把带令牌的原文落库/写进补丁包。
fn restore_masked_translation(
    zh: &str,
    slots: &[(String, String)],
    masked: &Masked,
    style: MaskStyle,
) -> Option<String> {
    let restored_terms = if slots.is_empty() {
        zh.to_owned()
    } else {
        unmask_proper_noun_terms(zh, slots)?
    };
    Masker::unmask(&restored_terms, masked, style).ok()
}

/// Accept one configured-MT batch: restore every entry's masks and run the
/// termbase QA. Entries whose mask tokens did not survive are dropped (the
/// caller degrades them to free MT); the second return value reports whether
/// any entry was dropped that way. Shared by the Kenshi sync job and the
/// units endpoint so both apply the same acceptance rule.
fn accept_mt_batch<'a>(
    out: Vec<String>,
    masked: &[Masked],
    term_masked_pairs: &[(String, Vec<(String, String)>)],
    style: MaskStyle,
    matcher: &Matcher,
    source_of: impl Fn(usize) -> &'a str,
) -> (HashMap<usize, (String, Vec<String>)>, bool) {
    let mut results = HashMap::new();
    let mut restore_failed = false;
    for (local_i, ((zh, m), (_, slots))) in out
        .into_iter()
        .zip(masked.iter())
        .zip(term_masked_pairs.iter())
        .enumerate()
    {
        let Some(unmasked) = restore_masked_translation(&zh, slots, m, style) else {
            restore_failed = true;
            continue;
        };
        let warnings = qa_check_termbase(matcher, source_of(local_i), &unmasked);
        results.insert(local_i, (unmasked, warnings));
    }
    (results, restore_failed)
}

/// Post-MT safety net for CJK targets: if an unmasked fallback translation still
/// contains an explicit `forbidden` mistranslation for a term present in `source`,
/// replace that exact forbidden phrase with the canonical term target.
fn repair_mt_forbidden_terms(matcher: &Matcher, source: &str, translated: &str) -> String {
    if matcher.is_empty() || translated.trim().is_empty() {
        return translated.to_owned();
    }
    let mut out = translated.to_owned();
    for term in matcher.relevant(source) {
        if term.forbidden.is_empty() || term.target.is_empty() {
            continue;
        }
        out = replace_forbidden_outside_target(&out, &term.target, &term.forbidden);
    }
    out
}

/// Replace forbidden phrases with `target`, occurrence by occurrence.
///
/// A single left-to-right scan decides each position by the longest match
/// starting there: a canonical `target` occurrence is copied verbatim (so a
/// forbidden substring contained inside the canonical translation is never
/// corrupted), a forbidden occurrence is replaced, and inserted text is
/// never rescanned. The previous whole-string guard skipped the term
/// entirely whenever `target` appeared anywhere, so a translation with one
/// correct occurrence and one forbidden occurrence kept the forbidden one;
/// sequential `str::replace` per forbidden phrase also depended on list
/// order (a shorter phrase listed first consumed the head of a longer one).
fn replace_forbidden_outside_target(text: &str, target: &str, forbidden: &[String]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while !rest.is_empty() {
        let target_len = rest.starts_with(target).then_some(target.len());
        let bad_len = forbidden
            .iter()
            .filter(|bad| !bad.is_empty() && rest.starts_with(bad.as_str()))
            .map(|bad| bad.len())
            .max();
        match (target_len, bad_len) {
            // A forbidden phrase strictly longer than the target at the
            // same start is the exact mistranslation present in the text;
            // an equal-length match is the target itself.
            (Some(t), Some(b)) if b > t => {
                out.push_str(target);
                rest = &rest[b..];
            }
            (Some(t), _) => {
                out.push_str(&rest[..t]);
                rest = &rest[t..];
            }
            (None, Some(b)) => {
                out.push_str(target);
                rest = &rest[b..];
            }
            (None, None) => {
                let c = rest.chars().next().expect("rest is non-empty");
                out.push(c);
                rest = &rest[c.len_utf8()..];
            }
        }
    }
    out
}

/// Strip a glued lowercase English plural suffix `s` (or MT-mistranslated CJK
/// second unit `秒`/`秒钟`/`秒鐘` caused by reading trailing `s` as seconds)
/// immediately following a slash-delimited placeholder token
/// (`/[A-Z0-9_]{2,}/s` -> `/[A-Z0-9_]{2,}/`).
fn strip_glued_placeholder_plural(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    let mut last = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'/' {
            let mut j = i + 1;
            while j < bytes.len()
                && (bytes[j].is_ascii_uppercase() || bytes[j].is_ascii_digit() || bytes[j] == b'_')
            {
                j += 1;
            }
            if j >= i + 3 && j < bytes.len() && bytes[j] == b'/' {
                let after = j + 1;
                let rest = &text[after..];
                let strip_len = if let Some(after_s) = rest.strip_prefix('s') {
                    let after_s_ok = after_s
                        .chars()
                        .next()
                        .is_none_or(|c| !c.is_ascii_alphanumeric() && c != '_');
                    if after_s_ok { Some(1) } else { None }
                } else {
                    ["秒钟", "秒鐘", "秒"]
                        .into_iter()
                        .find(|suf| rest.starts_with(suf))
                        .map(str::len)
                };
                if let Some(len) = strip_len {
                    out.push_str(&text[last..after]);
                    last = after + len;
                    i = after + len;
                    continue;
                }
                i = after;
                continue;
            }
        }
        i += 1;
    }
    if last == 0 {
        return text.to_owned();
    }
    out.push_str(&text[last..]);
    out
}

/// Strip a leaked English article (`The`/`the`/`An`/`an`/`A`/`a`) followed by
/// whitespace directly before a CJK character (e.g. after unmasking `The XUT0X`
/// -> `The ...`). Uppercase `A` is stripped only when not preceded by an ASCII
/// word (so `Option A ...` stays intact).
fn strip_leaked_article_before_cjk(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let mut matched_len = 0usize;
        for art in ["The", "the", "An", "an", "A", "a"] {
            if !text[i..].starts_with(art) {
                continue;
            }
            let after_art = i + art.len();
            let prev_char = text[..i].chars().next_back();
            let prev_is_word = prev_char.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_');
            if prev_is_word {
                continue;
            }
            // For single uppercase 'A', guard against labels like "Option A <CJK>".
            if art == "A" {
                let prev_non_space = text[..i].trim_end().chars().next_back();
                if prev_non_space.is_some_and(|c| c.is_ascii_alphanumeric()) {
                    continue;
                }
            }
            let ws_len = text[after_art..]
                .bytes()
                .take_while(|b| *b == b' ' || *b == b'\t')
                .count();
            if ws_len == 0 {
                continue;
            }
            if text[after_art + ws_len..]
                .chars()
                .next()
                .is_some_and(is_zh_ja_char)
            {
                matched_len = art.len() + ws_len;
                break;
            }
        }
        if matched_len > 0 {
            i += matched_len;
            continue;
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Normalize stray ASCII spaces, leaked English articles before CJK terms,
/// glued placeholder plural suffixes (`/TOKEN/s`), and punctuation around CJK
/// characters after MT. Conservative by design: preserves Korean word spacing,
/// decimals (`1.5`), ellipses (`...`), filenames (`.mod`), and tag/placeholder tokens.
fn normalize_cjk_post(text: &str, target_lang: &str) -> String {
    let canon = unilang_core::lang::canonical(target_lang);
    if !matches!(canon.as_str(), "zh-Hans" | "zh-Hant" | "ja") {
        return text.to_owned();
    }
    let text = strip_glued_placeholder_plural(text);
    let text = strip_leaked_article_before_cjk(&text);
    let chars: Vec<char> = text.chars().collect();
    let is_cjk_open_punct = |c: char| matches!(c, '（' | '【' | '《' | '「' | '『' | '“' | '‘');
    let is_cjk_close_punct = |c: char| {
        matches!(
            c,
            '，' | '。'
                | '！'
                | '？'
                | '；'
                | '：'
                | '、'
                | '）'
                | '】'
                | '》'
                | '」'
                | '』'
                | '”'
                | '’'
        )
    };
    let mut out = String::with_capacity(text.len());
    for i in 0..chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        // 判断一律看已输出的末字与下一个非空格字：原文里标点前的空格、
        // 连续空格都会让「紧邻」口径失效（「你好 , 世界」「你  好」）。
        let prev_emitted = out.chars().next_back();
        let next_non_space = chars[i + 1..].iter().copied().find(|&n| n != ' ');

        if c == ' ' {
            let prev_cj = prev_emitted.is_some_and(is_zh_ja_char);
            let next_cj = next_non_space.is_some_and(is_zh_ja_char);
            let prev_cjk_punct = prev_emitted
                .is_some_and(|p| is_cjk_open_punct(p) || is_cjk_close_punct(p));
            let next_close = next_non_space.is_some_and(is_cjk_close_punct);
            let next_ascii_punct =
                next_non_space.is_some_and(|n| matches!(n, ',' | '.' | '!' | '?' | ';' | ':'));
            if (prev_cj && (next_cj || next_ascii_punct)) || prev_cjk_punct || next_close {
                continue;
            }
        }

        if let Some(p) = prev_emitted
            && is_zh_ja_char(p)
            && !is_cjk_open_punct(p)
        {
            match c {
                ',' => {
                    out.push('，');
                    continue;
                }
                '!' => {
                    out.push('！');
                    continue;
                }
                '?' => {
                    out.push('？');
                    continue;
                }
                ';' => {
                    out.push('；');
                    continue;
                }
                ':' => {
                    out.push('：');
                    continue;
                }
                '.' => {
                    let neighbor_dot = next_non_space == Some('.') || p == '.';
                    let next_alnum = next.is_some_and(|n| n.is_ascii_alphanumeric());
                    if !neighbor_dot && !next_alnum {
                        out.push('。');
                        continue;
                    }
                }
                _ => {}
            }
        }
        out.push(c);
    }
    out
}

/// Extract normalized `XUT{n}X` sentinel tokens (case-insensitive) for parity checks.
fn extract_xut_tokens(s: &str) -> Vec<String> {
    let bytes = s.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0usize;
    while i + 5 <= bytes.len() {
        if bytes[i..i + 3].eq_ignore_ascii_case(b"XUT") {
            let mut j = i + 3;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > i + 3 && j < bytes.len() && bytes[j].eq_ignore_ascii_case(&b'X') {
                tokens.push(s[i..=j].to_ascii_uppercase());
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
    tokens.sort_unstable();
    tokens
}

/// Strict sentinel-parity check ensuring MT neither dropped, duplicated, nor
/// corrupted any `⟦n⟧` placeholder token or `XUT{n}X` term sentinel.
fn sentinels_preserved(src: &str, tgt: &str) -> bool {
    extract_mask_tokens(src) == extract_mask_tokens(tgt)
        && extract_xut_tokens(src) == extract_xut_tokens(tgt)
}

/// Collect byte spans of placeholder / sentinel tokens so chunk splitting never bisects them.
fn protected_token_spans(s: &str) -> Vec<(usize, usize)> {
    let mut spans = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        // ⟦n⟧
        if s[i..].starts_with('⟦') {
            let after_start = i + '⟦'.len_utf8();
            if let Some(rel_end) = s[after_start..].find('⟧') {
                let inner = &s[after_start..after_start + rel_end];
                if !inner.is_empty() && inner.bytes().all(|b| b.is_ascii_digit()) {
                    let end = after_start + rel_end + '⟧'.len_utf8();
                    spans.push((i, end));
                    i = end;
                    continue;
                }
            }
        }
        // XUTnX
        if i + 5 <= bytes.len() && bytes[i..i + 3].eq_ignore_ascii_case(b"XUT") {
            let mut j = i + 3;
            while j < bytes.len() && bytes[j].is_ascii_digit() {
                j += 1;
            }
            if j > i + 3 && j < bytes.len() && bytes[j].eq_ignore_ascii_case(&b'X') {
                spans.push((i, j + 1));
                i = j + 1;
                continue;
            }
        }
        // /[A-Z0-9_]{2,}/
        if bytes[i] == b'/' {
            let mut j = i + 1;
            while j < bytes.len()
                && (bytes[j].is_ascii_uppercase() || bytes[j].is_ascii_digit() || bytes[j] == b'_')
            {
                j += 1;
            }
            if j >= i + 3 && j < bytes.len() && bytes[j] == b'/' {
                spans.push((i, j + 1));
                i = j + 1;
                continue;
            }
        }
        // {placeholder}
        if bytes[i] == b'{' {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j] != b'}' && bytes[j] != b'\n' && bytes[j] != b'\r' {
                j += 1;
            }
            if j > i + 1 && j < bytes.len() && bytes[j] == b'}' {
                spans.push((i, j + 1));
                i = j + 1;
                continue;
            }
        }
        // <color=...> / </color>
        if (s[i..].starts_with("<color=") || s[i..].starts_with("</color>"))
            && let Some(rel_end) = s[i..].find('>')
        {
            let end = i + rel_end + 1;
            spans.push((i, end));
            i = end;
            continue;
        }
        // Advance to next UTF-8 char boundary
        let step = s[i..].chars().next().map(|c| c.len_utf8()).unwrap_or(1);
        i += step;
    }
    spans
}

/// Last real sentence boundary inside `window`, as a byte cut into `rest`.
///
/// A bare `rfind` over sentence punctuation also matches the `.` in
/// `3.14` / `1.5.2` / `foo.mod` / `example.com`, a spaceless `;`, and
/// leaves a closing quote or bracket orphaned at the next chunk's head.
/// ASCII terminators therefore only count when followed by whitespace
/// (or end of text) once closing quotes/brackets are included in the
/// sentence (UAX #29 SB6/SB9); CJK terminators are unambiguous and
/// count even without a following space.
fn sentence_boundary_cut(window: &str, rest: &str) -> Option<usize> {
    let mut best = None;
    for (i, c) in window.char_indices() {
        if !matches!(c, '.' | '!' | '?' | '。' | '！' | '？' | ';') {
            continue;
        }
        let mut end = i + c.len_utf8();
        for close in rest[end..].chars() {
            if matches!(
                close,
                '"' | '\'' | '”' | '’' | '」' | '』' | ')' | ']' | '}' | '）' | '】'
            ) {
                end += close.len_utf8();
            } else {
                break;
            }
        }
        let next = rest[end..].chars().next();
        if matches!(c, '。' | '！' | '？') || next.is_none_or(char::is_whitespace) {
            best = Some(end);
        }
    }
    best
}

fn split_text_chunks(s: &str, max_chars: usize) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut rest = s.trim();
    while !rest.is_empty() {
        if rest.chars().count() <= max_chars {
            chunks.push(rest.to_string());
            break;
        }
        let end_byte = rest
            .char_indices()
            .nth(max_chars)
            .map(|(i, _)| i)
            .unwrap_or(rest.len());
        let window = &rest[..end_byte];
        let mut cut = sentence_boundary_cut(window, rest)
            .filter(|&pos| pos >= end_byte / 2)
            .or_else(|| {
                window
                    .rfind(char::is_whitespace)
                    .filter(|&pos| pos >= end_byte / 2)
            })
            .unwrap_or(end_byte);
        let spans = protected_token_spans(rest);
        for (start, end) in spans {
            if start < cut && cut < end {
                // Back up before the token when possible; if the token starts at 0,
                // keep it whole by advancing past its closing boundary.
                cut = if start > 0 { start } else { end };
                break;
            }
        }
        if cut == 0 {
            cut = rest
                .char_indices()
                .nth(1)
                .map(|(i, _)| i)
                .unwrap_or(rest.len());
        }
        let piece = rest[..cut].trim();
        if !piece.is_empty() {
            chunks.push(piece.to_string());
        }
        rest = rest[cut..].trim_start();
    }
    chunks
}

fn chunk_join_sep(target_lang: &str) -> &'static str {
    if is_cjk_target_lang(target_lang) {
        ""
    } else {
        " "
    }
}

/// Shared post-processing for free MT results (zero-config, degraded fallback, and Kenshi sync):
/// repairs forbidden CJK mistranslations, normalizes CJK spacing/punctuation, runs termbase QA
/// for all target languages (including CJK), and runs `sanity_check`.
fn finalize_free_mt_translation(
    matcher: &Matcher,
    source: &str,
    unmasked_raw: &str,
    source_lang: &str,
    target_lang: &str,
    mod_name: &str,
) -> (String, Vec<String>) {
    let cleaned = if is_cjk_target_lang(target_lang) {
        let repaired = repair_mt_forbidden_terms(matcher, source, unmasked_raw);
        normalize_cjk_post(&repaired, target_lang)
    } else {
        unmasked_raw.to_owned()
    };
    let mut warnings = qa_check_termbase(matcher, source, &cleaned);
    if let Some(issue) = sanity_check(source, &cleaned, source_lang, target_lang, mod_name) {
        warnings.push(format!("SanityCheck: {issue}"));
    }
    (cleaned, warnings)
}

/// `POST /api/v1/units/translate`: game-agnostic entry stream translation backed by Unilang's SSOT store.
/// Splits by line (`\n`) before chunking so newlines are preserved even on shorter multiline strings,
/// joins CJK chunks with `""`, and strictly checks sentinel parity per chunk.
async fn translate_free_with_chunking(
    text: &str,
    source_lang: &str,
    target_lang: &str,
) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let join_sep = chunk_join_sep(target_lang);
    let mut parts = Vec::new();
    for seg in trimmed.split('\n') {
        let s = seg.trim_end_matches('\r').trim();
        if s.is_empty() {
            parts.push(String::new());
            continue;
        }
        let mut translated_chunks = Vec::new();
        let chunks = split_text_chunks(s, 480);
        for (ci, chunk) in chunks.iter().enumerate() {
            let r = unilang_mt::quick::translate(chunk, source_lang, target_lang, "auto")
                .await
                .ok()?;
            if !sentinels_preserved(chunk, &r.text) {
                return None;
            }
            translated_chunks.push(r.text);
            if ci + 1 < chunks.len() {
                tokio::time::sleep(std::time::Duration::from_millis(80)).await;
            }
        }
        parts.push(translated_chunks.join(join_sep));
    }
    Some(parts.join("\n"))
}

pub(crate) async fn v1_units_translate(
    State(st): S,
    Json(req): Json<UnitsTranslateReq>,
) -> R<Value> {
    if req.game.trim().is_empty() || req.mod_key.trim().is_empty() {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "缺少 game 或 modKey 参数".into(),
        ));
    }
    let st_bg = st.clone();
    let result = tokio::task::spawn_blocking(move || -> Result<Value, ApiError> {
        let game_id = req.game.trim().to_ascii_lowercase();
        let game_name = st_bg
            .reg
            .get(&game_id)
            .map(|p| p.name.clone())
            .unwrap_or_else(|_| req.game.clone());
        let source_lang = {
            let raw = req.source_lang.trim();
            if raw.is_empty() {
                "en".to_owned()
            } else {
                unilang_core::lang::canonical(raw)
            }
        };
        let target_lang = unilang_core::lang::canonical(&req.target_lang);
        let mod_name = if req.mod_name.trim().is_empty() {
            req.mod_key.clone()
        } else {
            req.mod_name.clone()
        };

        let extra_patterns = st_bg
            .settings
            .lock()
            .map(|s| s.protect_patterns.clone())
            .unwrap_or_default();
        let base_patterns = st_bg
            .reg
            .get(&game_id)
            .map(|p| p.placeholders.as_slice())
            .unwrap_or(&[]);
        let masker = Masker::with_extra(base_patterns, &extra_patterns);

        // Phase 1: briefly lock the single-writer DB connection to upsert units,
        // load cached approved glossary matcher (`global -> game -> mod`), resolve
        // existing translations / exact TM / exact glossary hits, and recall fuzzy TM
        // few-shot examples for pending units, then release the lock BEFORE making any
        // external HTTP engine requests (prevents SQLITE_BUSY).
        let (
            mod_id,
            game_brief,
            mut out_units,
            pending,
            pending_examples,
            from_store,
            from_tm,
            from_glossary,
            mut doubt_count,
            matcher,
        ) = {
            let store = st_bg
                .db
                .lock()
                .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "数据库锁损坏".into()))?;
            store
                .upsert_game(&game_id, &game_name)
                .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            let game_brief = store.game_brief(&game_id).ok().flatten().or_else(|| {
                st_bg
                    .reg
                    .get(&game_id)
                    .ok()
                    .and_then(|p| p.llm_brief.clone())
            });
            let vroot = format!("external://{}/{}", game_id, req.mod_key);
            let mod_id = store
                .upsert_mod(&game_id, &mod_name, &vroot)
                .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
            let res_id = store
                .upsert_resource(
                    mod_id,
                    0,
                    "external",
                    &req.mod_key,
                    &req.mod_key,
                    &source_lang,
                    &target_lang,
                )
                .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

            let langs = Langs::new(&source_lang, &target_lang);
            let matcher = terms::matcher(&store, &game_id, Some(mod_id), &langs)
                .unwrap_or_else(|_| Arc::new(Matcher::new(Vec::new())));

            let mut existing_units: HashMap<String, (i64, String, i64)> = store
                .units(res_id)
                .unwrap_or_default()
                .into_iter()
                .map(|u| (u.key, (u.id, u.source_hash, u.seq)))
                .collect();
            let mut next_seq: i64 = existing_units
                .values()
                .map(|(_, _, s)| *s + 1)
                .max()
                .unwrap_or(0);

            let mut out_units: Vec<Value> = Vec::with_capacity(req.units.len());
            let mut pending: Vec<(usize, i64, StreamUnitIn)> = Vec::new();
            let mut pending_examples: HashMap<usize, Vec<(String, String)>> = HashMap::new();
            let mut from_store = 0usize;
            let mut from_tm = 0usize;
            let mut from_glossary = 0usize;
            let mut doubt_count = 0usize;

            for u in req.units {
                let shash = norm_hash(&u.source);
                let mut source_changed = false;
                let uid = if let Some(&(eid, ref old_h, old_seq)) = existing_units.get(&u.key) {
                    if old_h != &shash {
                        source_changed = true;
                        let _ = store.update_unit(eid, old_seq, &u.source, &shash, false);
                        existing_units.insert(u.key.clone(), (eid, shash.clone(), old_seq));
                    }
                    eid
                } else {
                    let seq = next_seq;
                    next_seq += 1;
                    let nid = store
                        .insert_unit(res_id, seq, &u.key, &u.source, &shash)
                        .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
                    existing_units.insert(u.key.clone(), (nid, shash.clone(), seq));
                    nid
                };

                if let Ok(Some(tr)) = store.translation(uid, &target_lang)
                    && (!source_changed || tr.status.locked)
                    && let Some(txt) = tr.text.filter(|t| !t.trim().is_empty())
                {
                    from_store += 1;
                    if tr.status.doubt {
                        doubt_count += 1;
                    }
                    out_units.push(json!({
                        "key": u.key,
                        "target": txt,
                        "origin": tr.origin.unwrap_or_else(|| "store".into()),
                        "state": tr.status.state.as_str(),
                        "doubt": tr.status.doubt,
                    }));
                    continue;
                }
                if let Some(ext_tgt) = u
                    .existing_target
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    let _ = store.put_translation(
                        uid,
                        &target_lang,
                        Some(ext_tgt),
                        Status {
                            state: UState::Translated,
                            locked: false,
                            doubt: false,
                            has_text: true,
                        },
                        Some(Origin::Import),
                    );
                    from_store += 1;
                    out_units.push(json!({
                        "key": u.key,
                        "target": ext_tgt,
                        "origin": "import",
                        "state": "translated",
                        "doubt": false,
                    }));
                    continue;
                }
                if let Ok(hits) = store.tm_exact(&shash, &source_lang, &target_lang, &game_id)
                    && let Some(hit) = hits.first()
                {
                    let _ = store.put_translation(
                        uid,
                        &target_lang,
                        Some(&hit.target),
                        Status {
                            state: UState::Translated,
                            locked: false,
                            doubt: false,
                            has_text: true,
                        },
                        Some(Origin::Tm),
                    );
                    from_tm += 1;
                    out_units.push(json!({
                        "key": u.key,
                        "target": hit.target,
                        "origin": "tm",
                        "state": "translated",
                        "doubt": false,
                    }));
                    continue;
                }
                // Layer 3.5: approved glossary exact-match short-circuit (never writes into tm_entry).
                let has_placeholders =
                    !masker.mask(&u.source, MaskStyle::Brackets).spans.is_empty();
                if eligible_for_glossary_exact(&u.source, u.field_type.as_deref(), has_placeholders)
                    && let Some(term) = matcher.exact(&u.source)
                {
                    let _ = store.put_translation(
                        uid,
                        &target_lang,
                        Some(&term.target),
                        Status {
                            state: UState::Translated,
                            locked: false,
                            doubt: false,
                            has_text: true,
                        },
                        Some(Origin::Glossary),
                    );
                    from_glossary += 1;
                    out_units.push(json!({
                        "key": u.key,
                        "target": term.target,
                        "origin": "glossary",
                        "state": "translated",
                        "doubt": false,
                    }));
                    continue;
                }
                let idx = out_units.len();
                out_units.push(json!({
                    "key": u.key,
                    "target": Value::Null,
                    "origin": Value::Null,
                    "state": "untranslated",
                    "doubt": false,
                }));
                if req.options.use_mt
                    && let Ok(matches) = ops_tm::lookup(
                        &store,
                        ops_tm::Query {
                            source: &u.source,
                            source_lang: &source_lang,
                            target_lang: &target_lang,
                            game_id: &game_id,
                            key: Some(&u.key),
                        },
                        65,
                        2,
                    )
                    && !matches.is_empty()
                {
                    pending_examples.insert(
                        idx,
                        matches
                            .into_iter()
                            .map(|m| (m.hit.source, m.hit.target))
                            .collect(),
                    );
                }
                pending.push((idx, uid, u));
            }

            (
                mod_id,
                game_brief,
                out_units,
                pending,
                pending_examples,
                from_store,
                from_tm,
                from_glossary,
                doubt_count,
                matcher,
            )
        };

        let mut from_mt = 0usize;
        let mut untranslated = 0usize;
        let mut qa_retried = 0usize;
        let mut qa_warnings: Vec<Value> = Vec::new();
        let mut to_persist: Vec<(usize, i64, String, String, String, bool)> = Vec::new();
        let mut saw_rate_limit = false;
        let mut degraded_to_free_mt = false;

        // Phase 2: translate pending entries without holding the DB lock,
        // honoring the engine's `max_batch()` (25 for LLM). For LLM engines,
        // use `OpenAiCompat::refine_with_usage` with fieldType hints, batch-
        // matched glossary terms, truncated-JSON salvage, and post-translation
        // QA targeted retry. If all configured engines fail (e.g. invalid key,
        // exhausted quota, timeout), degrade cleanly to built-in free web MT
        // with CJK proper-noun placeholder locking instead of failing the job.
        if req.options.use_mt && !pending.is_empty() {
            let cjk_target = is_cjk_target_lang(&target_lang);
            let engines = build_enabled_built_engines(&st_bg.engines_path);
            if !engines.is_empty() {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
                let chunk_cap = engines
                    .first()
                    .map(|e| e.engine().max_batch())
                    .unwrap_or(25)
                    .max(1);

                let mut engine_idx = 0usize;
                for chunk in pending.chunks(chunk_cap) {
                    let mut chunk_results: HashMap<usize, (String, Vec<String>)> = HashMap::new();
                    let mut mask_restore_failed = false;
                    while engine_idx < engines.len() {
                        match &engines[engine_idx] {
                            Built::Llm(llm) => {
                                let style = llm.mask_style();
                                let masked: Vec<_> = chunk
                                    .iter()
                                    .map(|(_, _, u)| masker.mask(&u.source, style))
                                    .collect();
                                let src_refs: Vec<&str> =
                                    chunk.iter().map(|(_, _, u)| u.source.as_str()).collect();
                                let (batch_terms, batch_forbidden) =
                                    collect_batch_terms(&matcher, &src_refs, 24);
                                let batch_examples =
                                    collect_chunk_examples(chunk, &pending_examples, 6);
                                let ctx = LlmContext {
                                    game: Some(game_name.clone()),
                                    game_brief: game_brief.clone(),
                                    mod_name: Some(mod_name.clone()),
                                    terms: batch_terms,
                                    forbidden_terms: batch_forbidden,
                                    examples: batch_examples,
                                    ..LlmContext::default()
                                };
                                match rt.block_on(refine_chunk_with_qa_and_salvage(
                                    llm,
                                    chunk,
                                    &masked,
                                    style,
                                    &matcher,
                                    &target_lang,
                                    &ctx,
                                )) {
                                    Ok((accepted, retried)) => {
                                        qa_retried += retried;
                                        chunk_results = accepted;
                                        break;
                                    }
                                    Err(EngineError::RateLimited { .. }) => {
                                        saw_rate_limit = true;
                                        engine_idx += 1;
                                    }
                                    Err(_) => engine_idx += 1,
                                }
                            }
                            Built::Mt(eng) => {
                                let style = eng.mask_style();
                                let masked: Vec<_> = chunk
                                    .iter()
                                    .map(|(_, _, u)| masker.mask(&u.source, style))
                                    .collect();
                                let term_masked_pairs: Vec<(String, Vec<(String, String)>)> =
                                    masked
                                        .iter()
                                        .map(|m| {
                                            if cjk_target {
                                                mask_proper_noun_terms(&m.text, &matcher)
                                            } else {
                                                (m.text.clone(), Vec::new())
                                            }
                                        })
                                        .collect();
                                let batch = Batch {
                                    texts: term_masked_pairs
                                        .iter()
                                        .map(|(t, _)| t.clone())
                                        .collect(),
                                    source_lang: source_lang.clone(),
                                    target_lang: target_lang.clone(),
                                };
                                match rt.block_on(translate_with_retry(eng.as_ref(), &batch, 2)) {
                                    Ok(out) if out.len() == chunk.len() => {
                                        // 令牌完整性失败的条目不落库，整块走免费 MT 降级补齐。
                                        let (accepted, restore_failed) = accept_mt_batch(
                                            out,
                                            &masked,
                                            &term_masked_pairs,
                                            style,
                                            &matcher,
                                            |local_i| &chunk[local_i].2.source,
                                        );
                                        chunk_results = accepted;
                                        mask_restore_failed = restore_failed;
                                        break;
                                    }
                                    Err(EngineError::RateLimited { .. }) => {
                                        saw_rate_limit = true;
                                        engine_idx += 1;
                                    }
                                    _ => engine_idx += 1,
                                }
                            }
                        }
                    }
                    if chunk_results.is_empty() && saw_rate_limit {
                        return Err(ApiError(
                            StatusCode::TOO_MANY_REQUESTS,
                            "翻译引擎触发限流（429），请稍后重试或降低并发".into(),
                        ));
                    }
                    // Configured engines all failed (non-429): automatically degrade
                    // to built-in free web MT with glossary placeholder locking.
                    if chunk_results.is_empty() || mask_restore_failed {
                        degraded_to_free_mt = true;
                        for (local_i, (_, _, u)) in chunk.iter().enumerate() {
                            if chunk_results.contains_key(&local_i) {
                                continue;
                            }
                            let masked = masker.mask(&u.source, MaskStyle::Brackets);
                            let translated = rt.block_on(async {
                                if local_i > 0 {
                                    tokio::time::sleep(std::time::Duration::from_millis(90)).await;
                                }
                                if cjk_target {
                                    let (term_masked, slots) =
                                        mask_proper_noun_terms(&masked.text, &matcher);
                                    if !slots.is_empty() {
                                        if let Some(res) = translate_free_with_chunking(
                                            &term_masked,
                                            &source_lang,
                                            &target_lang,
                                        )
                                        .await
                                            && let Some(restored) =
                                                unmask_proper_noun_terms(&res, &slots)
                                        {
                                            return Some(restored);
                                        }
                                        tokio::time::sleep(std::time::Duration::from_millis(80))
                                            .await;
                                    }
                                }
                                translate_free_with_chunking(
                                    &masked.text,
                                    &source_lang,
                                    &target_lang,
                                )
                                .await
                            });
                            if let Some(zh_masked) = translated
                                && let Ok(unmasked_raw) =
                                    Masker::unmask(&zh_masked, &masked, MaskStyle::Brackets)
                            {
                                let (unmasked, warnings) = finalize_free_mt_translation(
                                    &matcher,
                                    &u.source,
                                    &unmasked_raw,
                                    &source_lang,
                                    &target_lang,
                                    &mod_name,
                                );
                                chunk_results.insert(local_i, (unmasked, warnings));
                            }
                        }
                    }
                    for (local_i, (idx, uid, u)) in chunk.iter().enumerate() {
                        if let Some((zh_raw, mut warnings)) = chunk_results.remove(&local_i) {
                            let zh = if cjk_target {
                                normalize_cjk_post(&zh_raw, &target_lang)
                            } else {
                                zh_raw
                            };
                            if !warnings.iter().any(|w| w.starts_with("SanityCheck:"))
                                && let Some(issue) = sanity_check(
                                    &u.source,
                                    &zh,
                                    &source_lang,
                                    &target_lang,
                                    &mod_name,
                                )
                            {
                                warnings.push(format!("SanityCheck: {issue}"));
                            }
                            let doubt = !warnings.is_empty();
                            if doubt {
                                doubt_count += 1;
                                if qa_warnings.len() < 50 {
                                    qa_warnings.push(json!({
                                        "key": u.key,
                                        "issues": warnings,
                                    }));
                                }
                            }
                            to_persist.push((
                                *idx,
                                *uid,
                                u.key.clone(),
                                u.source.clone(),
                                zh,
                                doubt,
                            ));
                        } else {
                            untranslated += 1;
                        }
                    }
                }
            } else {
                // Zero-config out-of-the-box fallback: use built-in free web MT channel
                // (Bing -> Google -> MyMemory) with placeholder masking & gentle throttle.
                // For CJK targets, apply conservative multi-word proper-noun masking with
                // automatic unmasked fallback; for inflected targets, post-check with Matcher
                // and flag violations as `doubt = true`.
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
                for (i, (idx, uid, u)) in pending.iter().enumerate() {
                    let masked = masker.mask(&u.source, MaskStyle::Brackets);
                    let translated = rt.block_on(async {
                        if i > 0 {
                            tokio::time::sleep(std::time::Duration::from_millis(90)).await;
                        }
                        if cjk_target {
                            let (term_masked, slots) =
                                mask_proper_noun_terms(&masked.text, &matcher);
                            if !slots.is_empty() {
                                if let Some(res) = translate_free_with_chunking(
                                    &term_masked,
                                    &source_lang,
                                    &target_lang,
                                )
                                .await
                                    && let Some(restored) = unmask_proper_noun_terms(&res, &slots)
                                {
                                    return Some(restored);
                                }
                                // Integrity check failed or request errored: fall back to plain source.
                                tokio::time::sleep(std::time::Duration::from_millis(80)).await;
                            }
                        }
                        translate_free_with_chunking(&masked.text, &source_lang, &target_lang).await
                    });
                    if let Some(zh_masked) = translated
                        && let Ok(unmasked_raw) =
                            Masker::unmask(&zh_masked, &masked, MaskStyle::Brackets)
                    {
                        let (unmasked, warnings) = finalize_free_mt_translation(
                            &matcher,
                            &u.source,
                            &unmasked_raw,
                            &source_lang,
                            &target_lang,
                            &mod_name,
                        );
                        let doubt = !warnings.is_empty();
                        if doubt {
                            doubt_count += 1;
                            if qa_warnings.len() < 50 {
                                qa_warnings.push(json!({
                                    "key": u.key,
                                    "issues": warnings,
                                }));
                            }
                        }
                        to_persist.push((
                            *idx,
                            *uid,
                            u.key.clone(),
                            u.source.clone(),
                            unmasked,
                            doubt,
                        ));
                    } else {
                        untranslated += 1;
                    }
                }
            }
        } else {
            untranslated = pending.len();
        }

        // Phase 3: briefly lock DB to persist all newly translated units + TM.
        if !to_persist.is_empty() {
            let store = st_bg
                .db
                .lock()
                .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "数据库锁损坏".into()))?;
            for (idx, uid, key, source, zh, doubt) in to_persist {
                let norm = normalize(&source);
                let hash = norm_hash(&source);
                let _ = store.put_translation(
                    uid,
                    &target_lang,
                    Some(&zh),
                    Status {
                        state: UState::Translated,
                        locked: false,
                        doubt,
                        has_text: true,
                    },
                    Some(Origin::Mt),
                );
                let _ = store.tm_upsert(&TmNew {
                    source_lang: &source_lang,
                    target_lang: &target_lang,
                    source: &source,
                    norm: &norm,
                    norm_hash: &hash,
                    target: &zh,
                    game_id: &game_id,
                    mod_name: Some(&mod_name),
                    key: Some(&key),
                    quality: "translated",
                    origin: "units-stream",
                });
                out_units[idx] = json!({
                    "key": key,
                    "target": zh,
                    "origin": "mt",
                    "state": "translated",
                    "doubt": doubt,
                });
                from_mt += 1;
            }
        }

        st_bg.runner.notify_changed(Some(mod_id));
        Ok(json!({
            "game": game_id,
            "modId": mod_id,
            "modKey": req.mod_key,
            "degraded": degraded_to_free_mt,
            "modName": mod_name,
            "sourceLang": source_lang,
            "targetLang": target_lang,
            "reviewUrl": format!("/#/mod/{mod_id}?f=doubt"),
            "units": out_units,
            "qaSummary": {
                "doubtCount": doubt_count,
                "warnings": qa_warnings,
            },
            "stats": {
                "total": out_units.len(),
                "fromStore": from_store,
                "fromTm": from_tm,
                "fromGlossary": from_glossary,
                "fromMt": from_mt,
                "qaRetried": qa_retried,
                "untranslated": untranslated,
            }
        }))
    })
    .await
    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;

    Ok(Json(result))
}

fn build_enabled_built_engines(engines_path: &Path) -> Vec<Built> {
    let Ok(text) = std::fs::read_to_string(engines_path) else {
        return Vec::new();
    };
    let Ok(cfg) = EnginesConfig::from_toml(&text) else {
        return Vec::new();
    };
    cfg.engines
        .iter()
        .filter(|e| e.enabled)
        .filter_map(|e| e.build().ok())
        .collect()
}

fn extract_mask_tokens(s: &str) -> Vec<&str> {
    let mut tokens = Vec::new();
    let mut rest = s;
    while let Some(start) = rest.find('⟦') {
        let after = &rest[start + '⟦'.len_utf8()..];
        if let Some(end) = after.find('⟧') {
            let inner = &after[..end];
            if !inner.is_empty() && inner.bytes().all(|b| b.is_ascii_digit()) {
                tokens.push(&rest[start..start + '⟦'.len_utf8() + end + '⟧'.len_utf8()]);
            }
            rest = &after[end + '⟧'.len_utf8()..];
        } else {
            break;
        }
    }
    tokens.sort_unstable();
    tokens
}

fn has_cjk(s: &str) -> bool {
    s.chars().any(|c| {
        matches!(
            c as u32,
            0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2A6DF
        )
    })
}

fn has_kana(s: &str) -> bool {
    s.chars()
        .any(|c| matches!(c as u32, 0x3040..=0x309F | 0x30A0..=0x30FF | 0xFF66..=0xFF9F))
}

fn has_hangul(s: &str) -> bool {
    s.chars()
        .any(|c| matches!(c as u32, 0xAC00..=0xD7AF | 0x1100..=0x11FF | 0x3130..=0x318F))
}

fn has_cyrillic(s: &str) -> bool {
    s.chars().any(|c| matches!(c as u32, 0x0400..=0x052F))
}

/// Zero-cost post-translation QA check inspired by GalTransl `problemAnalyze`.
/// Returns `Some(reason)` when the output should be retried with feedback.
pub(crate) fn qa_check_translation(
    source_masked: &str,
    target_masked: &str,
    target_lang: &str,
) -> Option<String> {
    let tgt = target_masked.trim();
    if tgt.is_empty() {
        return Some("Translation is empty; please translate.".into());
    }
    if extract_mask_tokens(source_masked) != extract_mask_tokens(tgt) {
        return Some(
            "Placeholders ⟦n⟧ are missing or mismatched; preserve all placeholders verbatim."
                .into(),
        );
    }
    let src_chars = source_masked.chars().count();
    let tgt_chars = tgt.chars().count();
    if tgt_chars > src_chars.saturating_mul(4).saturating_add(80) {
        return Some("Translation is abnormally long (possible hallucination/repetition); keep it concise and accurate.".into());
    }
    let alpha_chars = source_masked
        .chars()
        .filter(|c| c.is_ascii_alphabetic())
        .count();
    let alpha_words = source_masked
        .split_whitespace()
        .filter(|w| w.chars().any(|c| c.is_ascii_alphabetic()))
        .count();
    let tl = target_lang.to_ascii_lowercase();
    if tl.starts_with("zh") {
        if !has_cjk(tgt) && alpha_words >= 4 && alpha_chars >= 20 {
            return Some("Untranslated English sentence detected; translate into Chinese.".into());
        }
    } else if tl == "ja" || tl.starts_with("ja-") {
        if !(has_kana(tgt) || has_cjk(tgt)) && alpha_words >= 4 && alpha_chars >= 20 {
            return Some("Untranslated English sentence detected; translate into Japanese.".into());
        }
    } else if tl == "ko" || tl.starts_with("ko-") {
        if !has_hangul(tgt) && alpha_words >= 4 && alpha_chars >= 20 {
            return Some("Untranslated English sentence detected; translate into Korean.".into());
        }
    } else if tl == "ru" || tl.starts_with("ru-") || tl == "uk" || tl.starts_with("uk-") {
        if !has_cyrillic(tgt) && alpha_words >= 4 && alpha_chars >= 20 {
            return Some(
                "Untranslated English sentence detected; translate into target Cyrillic language."
                    .into(),
            );
        }
    } else if tl != "en"
        && !tl.starts_with("en-")
        && alpha_words >= 5
        && alpha_chars >= 28
        && tgt.eq_ignore_ascii_case(source_masked.trim())
    {
        return Some(format!(
            "Output is identical to English source; translate into {target_lang}."
        ));
    }
    None
}

type BatchTerms = (Vec<(String, String)>, Vec<(String, Vec<String>)>);

/// Use `unilang_termbase::Matcher::relevant()` (Aho-Corasick + word boundaries) to collect
/// batch-relevant approved terms and their forbidden translations for LLM injection.
fn collect_batch_terms(matcher: &Matcher, texts: &[&str], max_terms: usize) -> BatchTerms {
    if matcher.is_empty() || texts.is_empty() || max_terms == 0 {
        return (Vec::new(), Vec::new());
    }
    let mut terms = Vec::new();
    let mut forbidden = Vec::new();
    let mut seen = HashSet::new();
    for text in texts {
        for t in matcher.relevant(text) {
            let key = t.identity_key();
            if key.1.is_empty() || !seen.insert(key) {
                continue;
            }
            terms.push((t.source.clone(), t.target.clone()));
            if !t.forbidden.is_empty() {
                forbidden.push((t.source.clone(), t.forbidden.clone()));
            }
            if terms.len() >= max_terms {
                return (terms, forbidden);
            }
        }
    }
    (terms, forbidden)
}

/// Merge deduplicated fuzzy TM few-shot examples for an LLM chunk (up to `max_examples`).
fn collect_chunk_examples(
    chunk: &[(usize, i64, StreamUnitIn)],
    pending_examples: &HashMap<usize, Vec<(String, String)>>,
    max_examples: usize,
) -> Vec<(String, String)> {
    if pending_examples.is_empty() || max_examples == 0 {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for (idx, _, _) in chunk {
        if let Some(ex_list) = pending_examples.get(idx) {
            for (src, tgt) in ex_list {
                let key = normalize(src);
                if seen.insert(key) {
                    out.push((src.clone(), tgt.clone()));
                    if out.len() >= max_examples {
                        return out;
                    }
                }
            }
        }
    }
    out
}

/// Returns true when a `TermMissing` violation comes from a capitalized
/// single-word proper noun (without explicit `forbidden` traps) whose hits in
/// `source` are all lowercase (e.g. `"cross the desert"` vs. smith `"Cross"`),
/// matching `mask_proper_noun_terms`'s homonym guard to avoid false `doubt`.
fn is_skipped_lowercase_homonym(matcher: &Matcher, source: &str, term_source: &str) -> bool {
    let trimmed = term_source.trim();
    if trimmed.contains(' ')
        || !trimmed
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_uppercase())
    {
        return false;
    }
    let is_all_caps = trimmed
        .chars()
        .filter(|c| c.is_ascii_alphabetic())
        .all(|c| c.is_ascii_uppercase());
    if is_all_caps {
        return false;
    }
    let mut saw_hit = false;
    for h in matcher.find(source) {
        let term = &matcher.terms()[h.term];
        if term.source.trim().eq_ignore_ascii_case(trimmed) {
            if !term.forbidden.is_empty() {
                return false;
            }
            saw_hit = true;
            let matched = &source[h.range.start..h.range.end];
            if matched
                .chars()
                .next()
                .is_some_and(|c| c.is_ascii_uppercase())
            {
                return false;
            }
        }
    }
    saw_hit
}

/// Check unmasked translation against approved glossary terms (`TermForbidden` / `TermMissing`).
fn qa_check_termbase(matcher: &Matcher, source: &str, target_unmasked: &str) -> Vec<String> {
    if matcher.is_empty() {
        return Vec::new();
    }
    unilang_termbase::check(matcher, source, target_unmasked)
        .into_iter()
        .filter_map(|v| match v {
            Violation::Forbidden {
                source,
                used,
                expected,
            } => Some(format!(
                "TermForbidden: '{source}' must use '{expected}', never '{used}'"
            )),
            Violation::Missing {
                source: term_src,
                expected,
            } => {
                if is_skipped_lowercase_homonym(matcher, source, &term_src) {
                    None
                } else {
                    Some(format!(
                        "TermMissing: '{term_src}' must be translated as '{expected}'"
                    ))
                }
            }
        })
        .collect()
}

/// Refine a chunk with `OpenAiCompat`, salvaging complete entries from partial
/// or truncated JSON and running a targeted small-batch retry for missing or
/// QA/termbase-flagged items with explicit `problem` feedback.
/// Returns `(local_idx -> (unmasked_text, remaining_qa_warnings), retried_count)`.
async fn refine_chunk_with_qa_and_salvage(
    llm: &OpenAiCompat,
    chunk: &[(usize, i64, StreamUnitIn)],
    masked: &[unilang_mt::Masked],
    style: MaskStyle,
    matcher: &Matcher,
    target_lang: &str,
    ctx: &LlmContext,
) -> Result<(HashMap<usize, (String, Vec<String>)>, usize), EngineError> {
    let items: Vec<LlmItem> = chunk
        .iter()
        .enumerate()
        .map(|(i, (_, _, u))| {
            let hint = u
                .field_type
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(&u.key);
            LlmItem {
                id: i.to_string(),
                source: masked[i].text.clone(),
                key: Some(hint.to_string()),
                related: u.related.clone(),
                ..LlmItem::default()
            }
        })
        .collect();

    let (first_map, _) = llm
        .refine_with_usage(&items, "en", target_lang, ctx)
        .await?;

    let mut accepted_masked: HashMap<usize, String> = HashMap::new();
    let mut safe_fallback: HashMap<usize, String> = HashMap::new();
    let mut retry_queue: Vec<(usize, LlmItem)> = Vec::new();

    for (i, item) in items.iter().enumerate() {
        let id_str = i.to_string();
        if let Some(zh) = first_map.get(&id_str) {
            let mut problems = Vec::new();
            if let Some(p) = qa_check_translation(&masked[i].text, zh, target_lang) {
                problems.push(p);
            }
            let unmasked_preview =
                Masker::unmask(zh, &masked[i], style).unwrap_or_else(|_| zh.clone());
            problems.extend(qa_check_termbase(
                matcher,
                &chunk[i].2.source,
                &unmasked_preview,
            ));

            if !problems.is_empty() {
                if extract_mask_tokens(&masked[i].text) == extract_mask_tokens(zh)
                    && !zh.trim().is_empty()
                {
                    safe_fallback.insert(i, zh.clone());
                }
                let mut retry_item = item.clone();
                retry_item.problem = Some(problems.join("; "));
                retry_queue.push((i, retry_item));
            } else {
                accepted_masked.insert(i, zh.clone());
            }
        } else {
            let mut retry_item = item.clone();
            retry_item.problem = Some("Missing from previous response; please translate.".into());
            retry_queue.push((i, retry_item));
        }
    }

    let retried_count = retry_queue.len();
    if !retry_queue.is_empty() {
        for sub in retry_queue.chunks(8) {
            let sub_items: Vec<LlmItem> = sub.iter().map(|(_, it)| it.clone()).collect();
            match llm
                .refine_with_usage(&sub_items, "en", target_lang, ctx)
                .await
            {
                Ok((rmap, _)) => {
                    for (orig_i, _) in sub {
                        if let Some(zh) = rmap.get(&orig_i.to_string()) {
                            let ok_placeholders = extract_mask_tokens(&masked[*orig_i].text)
                                == extract_mask_tokens(zh);
                            if !zh.trim().is_empty() && ok_placeholders {
                                accepted_masked.insert(*orig_i, zh.clone());
                            }
                        }
                    }
                }
                Err(EngineError::RateLimited { retry_after }) => {
                    if accepted_masked.is_empty() {
                        return Err(EngineError::RateLimited { retry_after });
                    }
                    break;
                }
                Err(_) => {}
            }
        }
        // Keep placeholder-safe fallback for any item whose retry still failed.
        for (orig_i, fb) in safe_fallback {
            accepted_masked.entry(orig_i).or_insert(fb);
        }
    }

    let mut accepted = HashMap::with_capacity(accepted_masked.len());
    for (i, zh_masked) in accepted_masked {
        let mut warnings = Vec::new();
        if let Some(p) = qa_check_translation(&masked[i].text, &zh_masked, target_lang) {
            warnings.push(p);
        }
        let Ok(unmasked) = Masker::unmask(&zh_masked, &masked[i], style) else {
            continue;
        };
        warnings.extend(qa_check_termbase(matcher, &chunk[i].2.source, &unmasked));
        accepted.insert(i, (unmasked, warnings));
    }

    Ok((accepted, retried_count))
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TermsImportItem {
    pub source: String,
    pub target: String,
    #[serde(default)]
    pub note: Option<String>,
    #[serde(default)]
    pub forbidden: Vec<String>,
    #[serde(default)]
    pub case_sensitive: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TermsImportReq {
    pub game: String,
    #[serde(default = "default_target_lang")]
    pub target_lang: String,
    #[serde(default)]
    pub terms: Vec<TermsImportItem>,
}

/// `POST /api/v1/terms/import`: idempotently seed approved reference terms
/// (e.g. from official game localization files) without overwriting user edits.
pub(crate) async fn v1_terms_import(State(st): S, Json(req): Json<TermsImportReq>) -> R<Value> {
    if req.game.trim().is_empty() {
        return Err(ApiError(StatusCode::BAD_REQUEST, "缺少 game 参数".into()));
    }
    let st_bg = st.clone();
    let result = tokio::task::spawn_blocking(move || -> Result<Value, ApiError> {
        let game_id = req.game.trim().to_ascii_lowercase();
        let target_lang = unilang_core::lang::canonical(&req.target_lang);
        let scope = format!("game:{game_id}");
        let store = st_bg
            .db
            .lock()
            .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "数据库锁损坏".into()))?;
        let mut inserted = 0usize;
        let mut skipped = 0usize;
        for item in req.terms {
            let src = item.source.trim();
            let tgt = item.target.trim();
            if src.is_empty() || tgt.is_empty() {
                skipped += 1;
                continue;
            }
            let mut term = Term::new(src, tgt);
            term.note = item.note.filter(|n| !n.trim().is_empty());
            term.forbidden = item
                .forbidden
                .into_iter()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect();
            term.case_sensitive = item.case_sensitive;
            match store.term_insert_if_absent(&scope, "en", &target_lang, &term) {
                Ok(true) => inserted += 1,
                Ok(false) => {
                    if !term.forbidden.is_empty() {
                        let _ = store.term_backfill_forbidden(&scope, "en", &target_lang, &term);
                    }
                    skipped += 1;
                }
                Err(_) => skipped += 1,
            }
        }
        let total = store.term_count(&scope).unwrap_or(0);
        Ok(json!({
            "game": game_id,
            "scope": scope,
            "targetLang": target_lang,
            "inserted": inserted,
            "skipped": skipped,
            "total": total,
        }))
    })
    .await
    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    Ok(Json(result))
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TmImportEntry {
    pub source: String,
    pub target: String,
    #[serde(default)]
    pub mod_name: Option<String>,
    #[serde(default)]
    pub key: Option<String>,
    /// Quality level (`"translated"` or `"reviewed"`, default `"reviewed"`).
    /// Clamped below `"final"` so human-finalized TM entries are never overwritten.
    #[serde(default)]
    pub quality: Option<String>,
    #[serde(default)]
    pub origin: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TmImportReq {
    pub game: String,
    #[serde(default = "default_target_lang")]
    pub target_lang: String,
    #[serde(default)]
    pub source_lang: Option<String>,
    /// Optional stable identifier for this import source (e.g. `kenshi:vanilla:zh-Hans`).
    #[serde(default)]
    pub source_key: Option<String>,
    /// Optional content hash for idempotent skip when unchanged.
    #[serde(default)]
    pub content_hash: Option<String>,
    /// Entries ordered highest-priority first; duplicate normalized sources within
    /// the same batch keep the first entry.
    #[serde(default)]
    pub entries: Vec<TmImportEntry>,
}

/// `POST /api/v1/tm/import`: batch-import external reference translation memory
/// (vanilla official localization or upstream community mods), isolated by
/// `game` + `targetLang`, idempotently skipping unchanged sources by `sourceKey` + `contentHash`.
pub(crate) async fn v1_tm_import(State(st): S, Json(req): Json<TmImportReq>) -> R<Value> {
    if req.game.trim().is_empty() {
        return Err(ApiError(StatusCode::BAD_REQUEST, "缺少 game 参数".into()));
    }
    let st_bg = st.clone();
    let result = tokio::task::spawn_blocking(move || -> Result<Value, ApiError> {
        let game_id = req.game.trim().to_ascii_lowercase();
        let source_lang = req
            .source_lang
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(unilang_core::lang::canonical)
            .unwrap_or_else(|| "en".into());
        let target_lang = unilang_core::lang::canonical(&req.target_lang);
        let source_key = req
            .source_key
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let content_hash = req
            .content_hash
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let store = st_bg
            .db
            .lock()
            .map_err(|_| ApiError(StatusCode::INTERNAL_SERVER_ERROR, "数据库锁损坏".into()))?;

        if let (Some(sk), Some(ch)) = (source_key.as_deref(), content_hash.as_deref())
            && store.tm_import_hash(sk).ok().flatten().as_deref() == Some(ch)
        {
            let total = store.tm_count().unwrap_or(0);
            return Ok(json!({
                "game": game_id,
                "sourceLang": source_lang,
                "targetLang": target_lang,
                "sourceKey": sk,
                "contentHash": ch,
                "skippedSource": true,
                "inserted": 0,
                "updated": 0,
                "skipped": req.entries.len(),
                "total": total,
            }));
        }

        let mut seen_norm = HashSet::new();
        let mut inserted = 0usize;
        let mut updated = 0usize;
        let mut skipped = 0usize;

        for item in req.entries {
            let src = item.source.trim();
            let tgt = item.target.trim();
            if src.is_empty() || tgt.is_empty() {
                skipped += 1;
                continue;
            }
            let norm = normalize(src);
            let hash = norm_hash(src);
            if !seen_norm.insert(hash.clone()) {
                // High-priority-first: skip lower-priority duplicate in the same batch.
                skipped += 1;
                continue;
            }
            // Clamp quality so external imports never overwrite human `"final"` entries.
            let quality = match item.quality.as_deref().map(str::trim) {
                Some("translated") => "translated",
                _ => "reviewed",
            };
            let origin = item
                .origin
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or("external-import");
            match store.tm_upsert(&TmNew {
                source_lang: &source_lang,
                target_lang: &target_lang,
                source: src,
                norm: &norm,
                norm_hash: &hash,
                target: tgt,
                game_id: &game_id,
                mod_name: item.mod_name.as_deref(),
                key: item.key.as_deref(),
                quality,
                origin,
            }) {
                Ok(true) => inserted += 1,
                Ok(false) => updated += 1,
                Err(_) => skipped += 1,
            }
        }

        if let (Some(sk), Some(ch)) = (source_key.as_deref(), content_hash.as_deref()) {
            let _ = store.set_tm_import_hash(sk, &game_id, &target_lang, ch, inserted + updated);
        }

        let total = store.tm_count().unwrap_or(0);
        Ok(json!({
            "game": game_id,
            "sourceLang": source_lang,
            "targetLang": target_lang,
            "sourceKey": source_key,
            "contentHash": content_hash,
            "skippedSource": false,
            "inserted": inserted,
            "updated": updated,
            "skipped": skipped,
            "total": total,
        }))
    })
    .await
    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    Ok(Json(result))
}

pub(crate) async fn v1_job_get(State(st): S, AxumPath(job_id): AxumPath<String>) -> R<Value> {
    let Some(snap) = st.eco_jobs.snapshot(&job_id) else {
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            format!("没有任务 {job_id}"),
        ));
    };
    Ok(Json(serde_json::to_value(snap).unwrap_or(Value::Null)))
}

pub(crate) async fn v1_job_cancel(State(st): S, AxumPath(job_id): AxumPath<String>) -> R<Value> {
    let Some(cancelling) = st.eco_jobs.cancel(&job_id) else {
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            format!("没有任务 {job_id}"),
        ));
    };
    Ok(Json(json!({
        "jobId": job_id,
        "cancelling": cancelling,
    })))
}

pub(crate) async fn v1_job_events(
    State(st): S,
    AxumPath(job_id): AxumPath<String>,
) -> Result<Sse<impl Stream<Item = Result<Event, Infallible>>>, ApiError> {
    let Some((initial, rx)) = st.eco_jobs.subscribe(&job_id) else {
        return Err(ApiError(
            StatusCode::NOT_FOUND,
            format!("没有任务 {job_id}"),
        ));
    };

    let init_done = initial.is_terminal();
    let init_event = Event::default()
        .event("progress")
        .data(serde_json::to_string(&initial).unwrap_or_default());

    let first = futures_util::stream::once(async move { Ok::<Event, Infallible>(init_event) });
    let updates = BroadcastStream::new(rx)
        .take_while(move |_| !init_done)
        .filter_map(|msg| match msg {
            Ok(snap) => {
                let data = serde_json::to_string(&snap).unwrap_or_default();
                Some(Ok(Event::default().event("progress").data(data)))
            }
            Err(_) => None,
        });

    Ok(Sse::new(first.chain(updates)).keep_alive(KeepAlive::default()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_atomic_replaces_existing_and_keeps_old_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("unilang.json");
        write_atomic(&path, b"old").unwrap();
        write_atomic(&path, b"new").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        assert!(!dir.path().join("unilang.json.tmp").exists());

        std::fs::create_dir(dir.path().join("unilang.json.tmp")).unwrap();
        assert!(write_atomic(&path, b"bad").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
    }

    #[test]
    fn qa_catches_dropped_placeholders_untranslated_sentences_and_runaway_output() {
        assert!(qa_check_translation("Hit ⟦0⟧ for ⟦1⟧ damage", "造成伤害", "zh-Hans").is_some());
        assert!(
            qa_check_translation(
                "Hit ⟦0⟧ for ⟦1⟧ damage",
                "对 ⟦0⟧ 造成 ⟦1⟧ 点伤害",
                "zh-Hans"
            )
            .is_none()
        );
        assert!(
            qa_check_translation(
                "A rusty old blade forged in the desert sands.",
                "A rusty old blade forged in the desert sands.",
                "zh-Hans"
            )
            .is_some()
        );
        // Short proper noun / code is allowed without CJK.
        assert!(qa_check_translation("MK-II", "MK-II", "zh-Hans").is_none());
        // Runaway hallucination length is flagged.
        let runaway = "重复".repeat(120);
        assert!(qa_check_translation("Short blade", &runaway, "zh-Hans").is_some());
        // Multi-language QA checks (Japanese, Korean, Russian, Spanish).
        assert!(
            qa_check_translation(
                "A rusty old blade forged in the desert sands.",
                "砂漠の砂で鍛えられた錆びた古い刃。",
                "ja"
            )
            .is_none()
        );
        assert!(
            qa_check_translation(
                "A rusty old blade forged in the desert sands.",
                "A rusty old blade forged in the desert sands.",
                "ja"
            )
            .is_some()
        );
        assert!(
            qa_check_translation(
                "A rusty old blade forged in the desert sands.",
                "Una vieja espada oxidada forjada en las arenas del desierto.",
                "es"
            )
            .is_none()
        );
        assert!(
            qa_check_translation(
                "A rusty old blade forged in the desert sands.",
                "A rusty old blade forged in the desert sands.",
                "es"
            )
            .is_some()
        );
    }

    #[test]
    fn collect_batch_terms_uses_matcher_relevant_including_apostrophe_and_forbidden() {
        let mut cats = Term::new("cats", "开币");
        cats.forbidden = vec!["猫咪".into(), "猫".into()];
        let matcher = Matcher::new(vec![
            Term::new("Holy Nation", "圣国"),
            Term::new("Shek Kingdom", "沙克王国"),
            Term::new("Catun", "卡顿"),
            cats,
        ]);
        let texts = [
            "A guard from the holy nation",
            "2000 'cats per day forged in CATUN",
        ];
        let (matched, forbidden) = collect_batch_terms(&matcher, &texts, 24);
        assert_eq!(
            matched,
            vec![
                ("Holy Nation".into(), "圣国".into()),
                ("cats".into(), "开币".into()),
                ("Catun".into(), "卡顿".into()),
            ]
        );
        assert_eq!(
            forbidden,
            vec![("cats".into(), vec!["猫咪".into(), "猫".into()])]
        );
        assert_eq!(collect_batch_terms(&matcher, &texts, 1).0.len(), 1);

        let issues = qa_check_termbase(&matcher, "2000 'cats per day.", "每天 2000 猫咪。");
        assert!(
            issues.iter().any(|s| s.starts_with("TermForbidden:")),
            "{issues:?}"
        );
        assert!(
            issues.iter().any(|s| s.starts_with("TermMissing:")),
            "{issues:?}"
        );
        assert!(qa_check_termbase(&matcher, "2000 'cats per day.", "每天 2000 开币。").is_empty());
    }

    #[test]
    fn collect_batch_terms_keeps_case_distinct_term_identities() {
        // A case-sensitive term and an insensitive term with the same
        // spelling coexist by design (see termbase layering): both must be
        // injected, with their own targets and forbidden lists. Folding the
        // source for deduplication dropped whichever came second.
        let mut sensitive = Term::new("Core", "核心-敏感");
        sensitive.case_sensitive = true;
        sensitive.forbidden = vec!["芯".into()];
        let mut insensitive = Term::new("core", "核心-不敏感");
        insensitive.forbidden = vec!["核".into()];
        let matcher = Matcher::new(vec![sensitive, insensitive]);
        let (matched, forbidden) = collect_batch_terms(&matcher, &["Core core"], 24);
        assert_eq!(
            matched,
            vec![
                ("Core".into(), "核心-敏感".into()),
                ("core".into(), "核心-不敏感".into()),
            ]
        );
        assert_eq!(
            forbidden,
            vec![
                ("Core".into(), vec!["芯".into()]),
                ("core".into(), vec!["核".into()]),
            ]
        );

        // Two case-sensitive spellings are distinct terms too.
        let mut upper = Term::new("CORE", "大写");
        upper.case_sensitive = true;
        let mut title = Term::new("Core", "首字母大写");
        title.case_sensitive = true;
        let matcher = Matcher::new(vec![title, upper]);
        let (matched, _) = collect_batch_terms(&matcher, &["Core CORE"], 24);
        assert_eq!(matched.len(), 2, "{matched:?}");

        // Healthy form unchanged: insensitive duplicates differing only in
        // case still deduplicate to the first entry.
        let matcher = Matcher::new(vec![
            Term::new("Holy Nation", "圣国"),
            Term::new("holy nation", "重复"),
        ]);
        let (matched, _) =
            collect_batch_terms(&matcher, &["Holy Nation holy nation"], 24);
        assert_eq!(matched, vec![("Holy Nation".into(), "圣国".into())]);
    }

    #[test]
    fn proper_noun_term_masking_roundtrip_and_corruption_fallback() {
        let matcher = Matcher::new(vec![
            Term::new("Holy Nation", "圣国"),
            Term::new("Dust Bandit", "沙尘盗贼"),
            Term::new("Light", "轻甲"), // single-word: must NOT be masked
            Term::new("HUD", "界面"),   // all-caps: must NOT be masked
            Term::new("old sword", "旧剑"), // lowercase: must NOT be masked
        ]);
        let src = "A Dust Bandit raided the Holy Nation with Light HUD and old sword.";
        let (masked, slots) = mask_proper_noun_terms(src, &matcher);
        assert_eq!(slots.len(), 2);
        assert!(masked.contains("XUT0X"));
        assert!(masked.contains("XUT1X"));
        assert!(masked.contains("Light"));
        assert!(masked.contains("HUD"));
        assert!(masked.contains("old sword"));

        // Clean roundtrip (also trims stray ASCII spaces inserted by free MT around CJK terms)
        let fake_mt = "一名 XUT0X 带着轻甲界面和旧剑袭击了 XUT1X。";
        assert_eq!(
            unmask_proper_noun_terms(fake_mt, &slots).as_deref(),
            Some("一名沙尘盗贼带着轻甲界面和旧剑袭击了圣国。")
        );

        // Corrupted / dropped token -> returns None so caller falls back to unmasked MT
        assert!(unmask_proper_noun_terms("一名 XUT0X 袭击了圣地。", &slots).is_none());
        assert!(unmask_proper_noun_terms("一名 XUT0X 袭击了 XUT1X 和 XUT9X。", &slots).is_none());
        // Duplicated token -> also corruption (doc contract), not two replacements.
        assert!(unmask_proper_noun_terms("XUT0X 和 XUT0X 袭击了 XUT1X。", &slots).is_none());
        // Lowercase token from MT still restores exactly once.
        assert_eq!(
            unmask_proper_noun_terms("一名 xut0x 袭击了 XUT1X。", &slots).as_deref(),
            Some("一名沙尘盗贼袭击了圣国。")
        );

        // CJK vs inflected language detection
        assert!(is_cjk_target_lang("zh-Hans"));
        assert!(is_cjk_target_lang("zh"));
        assert!(is_cjk_target_lang("ja"));
        assert!(is_cjk_target_lang("ko"));
        assert!(!is_cjk_target_lang("de"));
        assert!(!is_cjk_target_lang("es"));
        assert!(!is_cjk_target_lang("ru"));
    }

    #[test]
    fn accept_mt_batch_drops_entries_with_broken_mask_tokens() {
        let matcher = Matcher::new(vec![Term::new("Holy Nation", "圣国")]);
        let masker = Masker::default_mod_placeholders();
        let sources = ["Holy Nation {0}", "Holy Nation {0}", "Plain text"];
        let masked: Vec<_> = sources
            .iter()
            .map(|src| masker.mask(src, MaskStyle::Brackets))
            .collect();
        let pairs: Vec<(String, Vec<(String, String)>)> = masked
            .iter()
            .map(|m| mask_proper_noun_terms(&m.text, &matcher))
            .collect();
        // Healthy entry restores both token layers; the second entry lost its
        // placeholder token and must be dropped, not accepted with raw tokens.
        let healthy = pairs[0].0.replace("Holy Nation", "圣国");
        let broken = pairs[1].0.replace("⟦0⟧", "");
        let (results, restore_failed) = accept_mt_batch(
            vec![healthy, broken, "纯文本".into()],
            &masked,
            &pairs,
            MaskStyle::Brackets,
            &matcher,
            |i| sources[i],
        );
        assert!(restore_failed);
        assert_eq!(results.len(), 2);
        assert!(results[&0].0.contains("圣国") && results[&0].0.contains("{0}"));
        assert!(!results.contains_key(&1));
        assert_eq!(results[&2].0, "纯文本");
    }

    #[test]
    fn kenshi_profile_placeholders_cover_printf_and_color_without_abc_false_match() {
        let reg = unilang_profiles::Registry::builtin().expect("builtin registry");
        let kenshi = reg.get("kenshi").expect("builtin kenshi profile");
        let masker = Masker::new(kenshi.placeholders.clone());

        let src = "Option A/B/C: /YOURNAME/ (%s) lost %d <color=#ff0000>cats</color>!";
        let masked = masker.mask(src, MaskStyle::Brackets);
        assert!(
            masked.spans.contains(&"/YOURNAME/".to_owned()),
            "{:?}",
            masked.spans
        );
        assert!(
            masked.spans.contains(&"%s".to_owned()),
            "{:?}",
            masked.spans
        );
        assert!(
            masked.spans.contains(&"%d".to_owned()),
            "{:?}",
            masked.spans
        );
        assert!(
            masked.spans.contains(&"<color=#ff0000>".to_owned()),
            "{:?}",
            masked.spans
        );
        assert!(
            masked.spans.contains(&"</color>".to_owned()),
            "{:?}",
            masked.spans
        );
        assert!(
            !masked.spans.iter().any(|s| s.contains("/B/")),
            "slash-delimited uppercase A/B/C must not be masked: {:?}",
            masked.spans
        );
        assert!(masked.text.contains("A/B/C"));
        assert_eq!(
            Masker::unmask(&masked.text, &masked, MaskStyle::Brackets).unwrap(),
            src
        );

        // Two-letter Kenshi dialog pronouns like /HE/ remain protected.
        let he = masker.mask("Tell /HE/ to wait.", MaskStyle::Brackets);
        assert_eq!(he.spans, vec!["/HE/"]);
    }

    #[test]
    fn split_text_chunks_never_bisects_sentinels_and_cjk_join_is_empty() {
        assert_eq!(chunk_join_sep("zh-Hans"), "");
        assert_eq!(chunk_join_sep("ja"), "");
        assert_eq!(chunk_join_sep("ko"), "");
        assert_eq!(chunk_join_sep("de"), " ");

        let prefix = "a".repeat(26);
        let text = format!("{prefix} /YOURNAME/ {prefix} ⟦12⟧ {prefix} XUT0X {prefix}");
        let chunks = split_text_chunks(&text, 34);
        let rejoined = chunks.join(" ");
        for tok in ["/YOURNAME/", "⟦12⟧", "XUT0X"] {
            assert!(
                chunks.iter().any(|c| c.contains(tok)),
                "token {tok} was bisected across chunks: {chunks:?}"
            );
            assert!(rejoined.contains(tok));
        }
    }

    #[test]
    fn sentinels_preserved_detects_swallowed_and_duplicated_tokens() {
        assert!(sentinels_preserved(
            "你好 ⟦0⟧ 和 XUT1X",
            "Hello ⟦0⟧ and XUT1X"
        ));
        assert!(sentinels_preserved("A ⟦0⟧ XUT0X", "甲 ⟦0⟧ xut0x"));
        assert!(!sentinels_preserved("A ⟦0⟧ XUT0X", "甲 XUT0X"));
        assert!(!sentinels_preserved("A ⟦0⟧ XUT0X", "甲 ⟦0⟧"));
        assert!(!sentinels_preserved("A ⟦0⟧", "甲 ⟦0⟧ ⟦0⟧"));
    }

    #[test]
    fn split_text_chunks_does_not_cut_inside_numbers_names_or_closing_quotes() {
        let pad = "x ".repeat(10);
        // `.` inside a decimal / version / filename / host is not a
        // sentence end; the number or name stays in one chunk.
        for (text, whole) in [
            (format!("{pad}value 3.14 end of the long sentence here now"), "3.14"),
            (format!("{pad}version 1.5.2 is the current build today ok"), "1.5.2"),
            (format!("{pad}open foo.mod then wait for it to load fully"), "foo.mod"),
            (format!("{pad}see example.com/path for the full details now"), "example.com/path"),
            (format!("{pad}alpha;beta gamma delta epsilon zeta eta"), "alpha;beta"),
            (format!("{pad}what?!really now and then some more words here"), "what?!really"),
        ] {
            let chunks = split_text_chunks(&text, 34);
            assert!(
                chunks.iter().any(|c| c.contains(whole)),
                "{whole} was bisected: {chunks:?}"
            );
        }
        // Closing quotes/brackets belong to the sentence they close,
        // not to the head of the next chunk.
        let chunks = split_text_chunks(
            &format!("{pad}he said \"stop.\" Then everyone left the room"),
            38,
        );
        assert_eq!(chunks[0], format!("{pad}he said \"stop.\"").trim_end());
        let cjk = format!("{}行く。」次は{}", "あ".repeat(20), "い".repeat(20));
        let chunks = split_text_chunks(&cjk, 30);
        assert!(chunks[0].ends_with("行く。」"), "{chunks:?}");
        // Healthy boundaries still cut where they did before.
        let chunks = split_text_chunks(
            &format!("{pad}first sentence done. Second sentence follows here"),
            40,
        );
        assert_eq!(chunks[0], format!("{pad}first sentence done.").trim_end());
        let chunks = split_text_chunks(
            &format!("{pad}alpha; beta gamma delta epsilon zeta eta"),
            34,
        );
        assert_eq!(chunks[0], format!("{pad}alpha;").trim_end());
        let cjk = format!("{}行く。次は{}", "あ".repeat(20), "い".repeat(20));
        let chunks = split_text_chunks(&cjk, 30);
        assert!(chunks[0].ends_with("行く。"), "{chunks:?}");
        let chunks = split_text_chunks(
            &format!("{pad}wait... then go on with the rest of it here"),
            34,
        );
        assert_eq!(chunks[0], format!("{pad}wait...").trim_end());
    }

    #[test]
    fn single_word_proper_noun_masking_and_cross_homonym_guard() {
        let mut unapproved = Term::new("Squin", "斯奎因");
        unapproved.approved = false;
        let matcher = Matcher::new(vec![
            Term::new("Cross", "克洛斯"),
            Term::new("Mongrel", "蒙格勒"),
            Term::new("Light", "轻甲"),
            unapproved,
        ]);

        // Lowercase common verb "cross" must NOT be masked.
        let (plain, plain_slots) = mask_proper_noun_terms("We must cross the desert.", &matcher);
        assert!(plain_slots.is_empty(), "{plain_slots:?}");
        assert_eq!(plain, "We must cross the desert.");

        // Capitalized proper noun "Cross" and approved single-word "Mongrel" ARE masked.
        // Unapproved "Squin" and common-word collision "Light" are NOT masked.
        let src = "A katana forged by Cross in Mongrel under Light in Squin.";
        let (masked, slots) = mask_proper_noun_terms(src, &matcher);
        assert_eq!(slots.len(), 2, "{slots:?}");
        assert!(masked.contains("XUT0X") && masked.contains("XUT1X"));
        assert!(masked.contains("Light"));
        assert!(masked.contains("Squin"));
        assert_eq!(
            unmask_proper_noun_terms(
                &masked
                    .replace("A katana forged by", "一把由")
                    .replace(" in ", "在")
                    .replace(" under ", "于"),
                &slots
            ),
            Some("一把由克洛斯在蒙格勒于Light在Squin.".to_owned())
        );
    }

    #[test]
    fn normalize_cjk_post_strips_stray_spaces_and_normalizes_punct() {
        assert_eq!(
            normalize_cjk_post("沙克 战士, 你好! 等一下.", "zh-Hans"),
            "沙克战士，你好！等一下。"
        );
        // Preserves ellipsis, decimals, filenames, and Korean word spacing.
        assert_eq!(
            normalize_cjk_post("等等... 版本1.5 foo.mod", "zh-Hans"),
            "等等... 版本1.5 foo.mod"
        );
        assert_eq!(
            normalize_cjk_post("안녕하세요 세계", "ko"),
            "안녕하세요 세계"
        );
    }

    #[test]
    fn normalize_cjk_post_handles_space_before_punct_and_space_runs() {
        // 标点前带空格时空格与半角标点一起归一，不再整段原样保留。
        for (input, expected) in [
            ("你好 , 世界", "你好，世界"),
            ("你好 !", "你好！"),
            ("你好 ?", "你好？"),
            ("时间 : 十二点", "时间：十二点"),
            ("你好 ; 世界", "你好；世界"),
            ("你好 .", "你好。"),
            // 连续空格同样是杂散空格。
            ("你  好", "你好"),
            ("你好  。", "你好。"),
            // 省略号带空格仍是省略号，不把第一个点转成句号。
            ("等等 ...", "等等..."),
            ("等等. . .", "等等. . ."),
            // 前一个标点已转全角时，后一个半角标点也转，不留混排。
            ("你好!,世界", "你好！，世界"),
        ] {
            assert_eq!(normalize_cjk_post(input, "zh-Hans"), expected, "{input}");
        }
        // 健康对照：英文标点、中英/中数间距、文件名点号原样保留。
        for input in [
            "hello , world",
            "你好 world",
            "hello 世界",
            "说明.txt 打开",
            "版本 1.5",
        ] {
            assert_eq!(normalize_cjk_post(input, "zh-Hans"), input, "{input}");
        }
    }

    #[test]
    fn finalize_free_mt_repairs_forbidden_terms_and_runs_cjk_qa_and_sanity() {
        let mut cats = Term::new("cats", "凯特币");
        cats.forbidden = vec!["猫咪".into(), "猫".into()];
        let matcher = Matcher::new(vec![cats]);

        // Forbidden mistranslation gets repaired to canonical target and passes QA cleanly.
        let (repaired, warnings) = finalize_free_mt_translation(
            &matcher,
            "Pay 200 cats now.",
            "现在支付 200 猫咪。",
            "en",
            "zh-Hans",
            "TestMod",
        );
        assert_eq!(repaired, "现在支付 200 凯特币。");
        assert!(warnings.is_empty(), "{warnings:?}");

        // Untranslated echo on zh-Hans triggers SanityCheck warning -> doubt = true.
        let (_, echo_warnings) = finalize_free_mt_translation(
            &matcher,
            "Heavy Desert Armor",
            "Heavy Desert Armor",
            "en",
            "zh-Hans",
            "TestMod",
        );
        assert!(
            echo_warnings.iter().any(|w| w.starts_with("SanityCheck:")),
            "{echo_warnings:?}"
        );
    }

    #[test]
    fn repair_forbidden_terms_is_occurrence_wise_not_whole_string() {
        let mut cats = Term::new("cats", "凯特币");
        cats.forbidden = vec!["猫咪".into(), "猫".into()];
        let matcher = Matcher::new(vec![cats]);
        let repair = |translated: &str| {
            repair_mt_forbidden_terms(&matcher, "Pay cats now.", translated)
        };
        // Healthy forms unchanged: forbidden only, target only, neither.
        assert_eq!(repair("现在支付 200 猫咪。"), "现在支付 200 凯特币。");
        assert_eq!(repair("现在支付 200 凯特币。"), "现在支付 200 凯特币。");
        assert_eq!(repair("现在支付 200 金币。"), "现在支付 200 金币。");
        // One correct occurrence must not shield a forbidden one elsewhere
        // (either order, and repeated forbidden occurrences).
        assert_eq!(repair("凯特币和猫咪"), "凯特币和凯特币");
        assert_eq!(repair("猫咪和凯特币"), "凯特币和凯特币");
        assert_eq!(repair("猫咪、猫、凯特币"), "凯特币、凯特币、凯特币");

        // Forbidden substring inside the canonical target: the canonical
        // occurrence stays intact, a standalone forbidden one is repaired,
        // and inserted target text is not rescanned.
        let mut coin = Term::new("coin", "猫咪币");
        coin.forbidden = vec!["猫咪".into()];
        let matcher = Matcher::new(vec![coin]);
        assert_eq!(
            repair_mt_forbidden_terms(&matcher, "coin", "猫咪币"),
            "猫咪币"
        );
        assert_eq!(
            repair_mt_forbidden_terms(&matcher, "coin", "猫咪币与猫咪"),
            "猫咪币与猫咪币"
        );

        // List order must not matter: the longest forbidden phrase at a
        // position wins even when a shorter prefix is listed first.
        let mut cats = Term::new("cats", "凯特币");
        cats.forbidden = vec!["猫".into(), "猫咪".into()];
        let matcher = Matcher::new(vec![cats]);
        assert_eq!(
            repair_mt_forbidden_terms(&matcher, "cats", "猫咪"),
            "凯特币"
        );

        // A forbidden phrase longer than the target at the same start is
        // still the exact mistranslation and gets replaced whole.
        let mut coin = Term::new("coin", "金币");
        coin.forbidden = vec!["金币派".into()];
        let matcher = Matcher::new(vec![coin]);
        assert_eq!(
            repair_mt_forbidden_terms(&matcher, "coin", "金币派"),
            "金币"
        );
        assert_eq!(
            repair_mt_forbidden_terms(&matcher, "coin", "金币"),
            "金币"
        );
    }

    #[test]
    fn units_translate_req_defaults_source_lang_and_accepts_override() {
        let def: UnitsTranslateReq = serde_json::from_value(json!({
            "game": "kenshi",
            "modKey": "m1",
            "modName": "Mod 1",
            "units": []
        }))
        .unwrap();
        assert_eq!(def.source_lang, "en");

        let custom: UnitsTranslateReq = serde_json::from_value(json!({
            "game": "kenshi",
            "modKey": "m1",
            "modName": "Mod 1",
            "sourceLang": "ja",
            "targetLang": "zh-Hans",
            "units": []
        }))
        .unwrap();
        assert_eq!(custom.source_lang, "ja");
    }

    #[test]
    fn qa_check_termbase_suppresses_skipped_lowercase_homonym_only() {
        let matcher = Matcher::new(vec![Term::new("Cross", "克罗斯")]);
        // Lowercase verb usage must NOT trigger a false-positive TermMissing warning.
        assert!(
            qa_check_termbase(
                &matcher,
                "Don't cross the desert alone at night.",
                "不要在夜晚独自穿越沙漠。"
            )
            .is_empty()
        );
        // Capitalized proper-noun usage MUST still trigger TermMissing when absent.
        let issues = qa_check_termbase(
            &matcher,
            "A Meitou blade forged by Cross.",
            "一把未知工匠锻造的铭刀。",
        );
        assert!(
            issues.iter().any(|w| w.starts_with("TermMissing: 'Cross'")),
            "{issues:?}"
        );
    }

    #[test]
    fn normalize_cjk_post_strips_glued_placeholder_plural_suffix() {
        assert_eq!(
            normalize_cjk_post("一群/GUARD/s正在巡逻。", "zh-Hans"),
            "一群/GUARD/正在巡逻。"
        );
        assert_eq!(
            normalize_cjk_post("通知 /ALLY_1/s 和 /FOE/s!", "zh-Hans"),
            "通知 /ALLY_1/ 和 /FOE/!"
        );
        // Must not alter words starting with s after a token or short slash-delimited options.
        assert_eq!(
            normalize_cjk_post("路径 /DIR/sub 与 A/B/C", "zh-Hans"),
            "路径 /DIR/sub 与 A/B/C"
        );
        // Strip MT-mistranslated CJK "秒"/"秒钟"/"秒鐘" glued after placeholder tokens.
        assert_eq!(normalize_cjk_post("/GUARD/秒", "zh-Hans"), "/GUARD/");
        assert_eq!(
            normalize_cjk_post("一群/GUARD/秒正在巡逻。", "zh-Hans"),
            "一群/GUARD/正在巡逻。"
        );
        assert_eq!(normalize_cjk_post("/GUARD/秒钟", "zh-Hans"), "/GUARD/");
        assert_eq!(normalize_cjk_post("/GUARD/秒鐘", "zh-Hant"), "/GUARD/");
        // Must not harm genuine duration strings or unrelated placeholders.
        assert_eq!(
            normalize_cjk_post("持续5秒，冷却10秒钟", "zh-Hans"),
            "持续5秒，冷却10秒钟"
        );
        assert_eq!(
            normalize_cjk_post("/GREASY/ thieves", "zh-Hans"),
            "/GREASY/ thieves"
        );
    }

    #[test]
    fn barotrauma_profile_strips_glued_placeholder_suffix_edge_cases() {
        // Barotrauma/generic profiles share normalize_cjk_post for CJK targets.
        for (input, lang, expected) in [
            ("Watch out for /GUARD/s!", "zh-Hans", "Watch out for /GUARD/!"),
            ("发现/GUARD/s在附近。", "zh-Hans", "发现/GUARD/在附近。"),
            ("发现/GUARD/秒，快跑。", "zh-Hans", "发现/GUARD/，快跑。"),
            ("发现/GUARD/秒钟！", "zh-Hans", "发现/GUARD/！"),
            ("發現/GUARD/秒鐘！", "zh-Hant", "發現/GUARD/！"),
            ("持续12秒", "zh-Hans", "持续12秒"),
        ] {
            assert_eq!(normalize_cjk_post(input, lang), expected, "{input} ({lang})");
        }
    }

    #[test]
    fn normalize_cjk_post_strips_leaked_english_article_before_cjk_term() {
        assert_eq!(normalize_cjk_post("The 王国", "zh-Hans"), "王国");
        assert_eq!(
            normalize_cjk_post("在 the 王国 巡逻", "zh-Hans"),
            "在王国巡逻"
        );
        assert_eq!(
            normalize_cjk_post("他遇到了一名 a 守卫。", "zh-Hans"),
            "他遇到了一名守卫。"
        );
        // Preserves English phrases and label letters like "Option A".
        assert_eq!(
            normalize_cjk_post("The Great Hall", "zh-Hans"),
            "The Great Hall"
        );
        assert_eq!(
            normalize_cjk_post("Option A 选项", "zh-Hans"),
            "Option A 选项"
        );
    }
}
