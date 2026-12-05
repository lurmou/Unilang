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
use unilang_mt::{Batch, EngineError, EnginesConfig, Masker, translate_with_retry};
use unilang_store::{Store, TmNew};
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
    if path.exists() {
        let _ = std::fs::remove_file(path);
    }
    std::fs::rename(&tmp, path)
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
    ) -> Option<(TranslateJobSnapshot, broadcast::Receiver<TranslateJobSnapshot>)> {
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
            "hasEngine": has_engine,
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

pub(crate) async fn v1_translate_sync(
    State(st): S,
    Json(req): Json<TranslateSyncReq>,
) -> R<Value> {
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
    type UnitIndex = HashMap<String, (i64, String)>;
    let mut mod_res_cache: HashMap<String, (i64, UnitIndex)> = HashMap::new();
    let mut entry_unit_ids: HashMap<String, i64> = HashMap::new();

    // Pass 1: resolve existing main-store translations (human edits > reviewed > translated) then exact TM hits.
    let mut translated_pairs: Vec<(unilang_games::kenshi::KenshiStringEntry, String)> = Vec::new();
    let mut pending_mt: Vec<unilang_games::kenshi::KenshiStringEntry> = Vec::new();
    let mut done = 0usize;
    let mut from_store = 0usize;
    let mut from_tm = 0usize;

    for (seq, entry) in analysis.missing.into_iter().enumerate() {
        let unit_key = format!("{}:{}:{:?}", entry.item_type, entry.string_id, entry.field);
        let full_key = format!("{}::{}", entry.mod_id, unit_key);
        let (res_id, existing_units) = mod_res_cache
            .entry(entry.mod_id.clone())
            .or_insert_with(|| {
                let (mname, mpath) = mod_meta
                    .get(&entry.mod_id)
                    .cloned()
                    .unwrap_or_else(|| (entry.mod_id.clone(), format!("sync://kenshi/{}", entry.mod_id)));
                let mid = store.upsert_mod("kenshi", &mname, &mpath).unwrap_or(0);
                let rid = if mid > 0 {
                    store
                        .upsert_resource(mid, 0, "external", &entry.mod_id, PATCH_FILENAME, "en", "zh-Hans")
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
            } else if let Ok(new_id) = store.insert_unit(*res_id, seq as i64, &unit_key, &entry.text, &shash) {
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
        pending_mt.push(entry);
    }

    st.eco_jobs.update(job_id, |s| {
        s.done = done;
        s.message = format!(
            "主库命中 {from_store} 条 / 记忆命中 {from_tm} 条，准备翻译剩余 {} 条...",
            pending_mt.len()
        );
    });

    // Pass 2: translate remaining strings via configured Unilang engine chain.
    if req.options.use_mt && !pending_mt.is_empty() {
        let engines = build_enabled_engines(&st.engines_path);
        if engines.is_empty() {
            if translated_pairs.is_empty() {
                st.eco_jobs.update(job_id, |s| {
                    s.state = "failed".into();
                    s.error = Some("尚未配置或启用任何翻译引擎，请在 Unilang 引擎页配置后再试".into());
                    s.message = "未配置可用翻译引擎".into();
                });
                return;
            }
        } else {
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
            // Single source of truth: pull built-in placeholders from the game's
            // Profile in `Registry` (`profiles/<game>.toml`) so every new game
            // automatically inherits placeholder protection without per-game patches.
            let base_patterns = st
                .reg
                .get(&req.game)
                .map(|p| p.placeholders.as_slice())
                .unwrap_or(&[]);
            let masker = Masker::with_extra(base_patterns, &extra_patterns);

            let mut engine_idx = 0usize;
            for chunk in pending_mt.chunks(20) {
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

                let mut translated_batch: Option<Vec<String>> = None;
                let mut last_err: Option<String> = None;
                while engine_idx < engines.len() {
                    let eng = engines[engine_idx].as_ref();
                    let style = eng.mask_style();
                    let masked_items: Vec<_> =
                        chunk.iter().map(|e| masker.mask(&e.text, style)).collect();
                    let batch = Batch {
                        texts: masked_items.iter().map(|m| m.text.clone()).collect(),
                        source_lang: "en".into(),
                        target_lang: "zh-Hans".into(),
                    };
                    match rt.block_on(translate_with_retry(eng, &batch, 3)) {
                        Ok(out) if out.len() == chunk.len() => {
                            let restored: Vec<String> = out
                                .into_iter()
                                .zip(masked_items.iter())
                                .map(|(zh, m)| Masker::unmask(&zh, m, style).unwrap_or(zh))
                                .collect();
                            translated_batch = Some(restored);
                            break;
                        }
                        Ok(_) => {
                            last_err = Some("翻译引擎返回条数不匹配".into());
                            engine_idx += 1;
                        }
                        Err(e) => {
                            last_err = Some(e.to_string());
                            engine_idx += 1;
                        }
                    }
                }

                let Some(outputs) = translated_batch else {
                    st.eco_jobs.update(job_id, |s| {
                        s.state = "failed".into();
                        s.done = done;
                        s.error = last_err.clone();
                        s.message = format!(
                            "翻译引擎调用失败：{}",
                            last_err.as_deref().unwrap_or("未知错误")
                        );
                    });
                    return;
                };

                for (entry, zh) in chunk.iter().cloned().zip(outputs) {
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
                                doubt: false,
                                has_text: true,
                            },
                            Some(Origin::Mt),
                        );
                    }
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
                    translated_pairs.push((entry, zh));
                    done += 1;
                }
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
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnitsTranslateOptions {
    #[serde(default = "yes")]
    pub use_mt: bool,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UnitsTranslateReq {
    pub game: String,
    pub mod_key: String,
    pub mod_name: String,
    #[serde(default = "default_target_lang")]
    pub target_lang: String,
    #[serde(default)]
    pub units: Vec<StreamUnitIn>,
    #[serde(default)]
    pub options: UnitsTranslateOptions,
}

/// `POST /api/v1/units/translate`: game-agnostic entry stream translation backed by Unilang's SSOT store.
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
        let target_lang = unilang_core::lang::canonical(&req.target_lang);
        let mod_name = if req.mod_name.trim().is_empty() {
            req.mod_key.clone()
        } else {
            req.mod_name.clone()
        };

        // Phase 1: briefly lock the single-writer DB connection to upsert units
        // and resolve existing translations / exact TM hits, then release the
        // lock BEFORE making any external HTTP engine requests (prevents
        // SQLITE_BUSY under high concurrency from BEEP Plus).
        let (mod_id, mut out_units, pending, from_store, from_tm) = {
            let store = st_bg.db.lock().map_err(|_| {
                ApiError(StatusCode::INTERNAL_SERVER_ERROR, "数据库锁损坏".into())
            })?;
            store
                .upsert_game(&game_id, &game_name)
                .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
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
                    "en",
                    &target_lang,
                )
                .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;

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
            let mut from_store = 0usize;
            let mut from_tm = 0usize;

            for u in req.units {
                let shash = norm_hash(&u.source);
                let uid = if let Some(&(eid, ref old_h, old_seq)) = existing_units.get(&u.key) {
                    if old_h != &shash {
                        let _ = store.update_unit(eid, old_seq, &u.source, &shash, false);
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
                    && let Some(txt) = tr.text.filter(|t| !t.trim().is_empty())
                {
                    from_store += 1;
                    out_units.push(json!({
                        "key": u.key,
                        "target": txt,
                        "origin": tr.origin.unwrap_or_else(|| "store".into()),
                        "state": tr.status.state.as_str(),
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
                    }));
                    continue;
                }
                if let Ok(hits) = store.tm_exact(&shash, "en", &target_lang, &game_id)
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
                    }));
                    continue;
                }
                let idx = out_units.len();
                out_units.push(json!({
                    "key": u.key,
                    "target": Value::Null,
                    "origin": Value::Null,
                    "state": "untranslated",
                }));
                pending.push((idx, uid, u));
            }
            (mod_id, out_units, pending, from_store, from_tm)
        };

        let mut from_mt = 0usize;
        let mut untranslated = 0usize;
        let mut to_persist: Vec<(usize, i64, String, String, String)> = Vec::new();
        let mut saw_rate_limit = false;

        // Phase 2: translate pending entries without holding the DB lock,
        // honoring the engine's `max_batch()` (25 for LLM) to avoid 20+5 splits.
        if req.options.use_mt && !pending.is_empty() {
            let engines = build_enabled_engines(&st_bg.engines_path);
            if !engines.is_empty() {
                let rt = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))?;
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
                let chunk_cap = engines.first().map(|e| e.max_batch()).unwrap_or(25).max(1);

                let mut engine_idx = 0usize;
                for chunk in pending.chunks(chunk_cap) {
                    let mut translated_batch: Option<Vec<String>> = None;
                    while engine_idx < engines.len() {
                        let eng = engines[engine_idx].as_ref();
                        let style = eng.mask_style();
                        let masked: Vec<_> = chunk
                            .iter()
                            .map(|(_, _, u)| masker.mask(&u.source, style))
                            .collect();
                        let batch = Batch {
                            texts: masked.iter().map(|m| m.text.clone()).collect(),
                            source_lang: "en".into(),
                            target_lang: target_lang.clone(),
                        };
                        match rt.block_on(translate_with_retry(eng, &batch, 2)) {
                            Ok(out) if out.len() == chunk.len() => {
                                translated_batch = Some(
                                    out.into_iter()
                                        .zip(masked.iter())
                                        .map(|(zh, m)| Masker::unmask(&zh, m, style).unwrap_or(zh))
                                        .collect(),
                                );
                                break;
                            }
                            Err(EngineError::RateLimited { .. }) => {
                                saw_rate_limit = true;
                                engine_idx += 1;
                            }
                            _ => engine_idx += 1,
                        }
                    }
                    if let Some(outputs) = translated_batch {
                        for ((idx, uid, u), zh) in chunk.iter().zip(outputs) {
                            to_persist.push((*idx, *uid, u.key.clone(), u.source.clone(), zh));
                        }
                    } else if saw_rate_limit {
                        return Err(ApiError(
                            StatusCode::TOO_MANY_REQUESTS,
                            "翻译引擎触发限流（429），请稍后重试或降低并发".into(),
                        ));
                    } else {
                        untranslated += chunk.len();
                    }
                }
            } else {
                untranslated = pending.len();
            }
        } else {
            untranslated = pending.len();
        }

        // Phase 3: briefly lock DB to persist all newly translated units + TM.
        if !to_persist.is_empty() {
            let store = st_bg.db.lock().map_err(|_| {
                ApiError(StatusCode::INTERNAL_SERVER_ERROR, "数据库锁损坏".into())
            })?;
            for (idx, uid, key, source, zh) in to_persist {
                let norm = normalize(&source);
                let hash = norm_hash(&source);
                let _ = store.put_translation(
                    uid,
                    &target_lang,
                    Some(&zh),
                    Status {
                        state: UState::Translated,
                        locked: false,
                        doubt: false,
                        has_text: true,
                    },
                    Some(Origin::Mt),
                );
                let _ = store.tm_upsert(&TmNew {
                    source_lang: "en",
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
                });
                from_mt += 1;
            }
        }

        st_bg.runner.notify_changed(Some(mod_id));
        Ok(json!({
            "game": game_id,
            "modId": mod_id,
            "modKey": req.mod_key,
            "modName": mod_name,
            "targetLang": target_lang,
            "units": out_units,
            "stats": {
                "total": out_units.len(),
                "fromStore": from_store,
                "fromTm": from_tm,
                "fromMt": from_mt,
                "untranslated": untranslated,
            }
        }))
    })
    .await
    .map_err(|e| ApiError(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;

    Ok(Json(result))
}

fn build_enabled_engines(engines_path: &Path) -> Vec<std::rc::Rc<dyn unilang_mt::Engine>> {
    let Ok(text) = std::fs::read_to_string(engines_path) else {
        return Vec::new();
    };
    let Ok(cfg) = EnginesConfig::from_toml(&text) else {
        return Vec::new();
    };
    cfg.engines
        .iter()
        .filter(|e| e.enabled)
        .filter_map(|e| e.build().ok().map(|b| b.engine()))
        .collect()
}

pub(crate) async fn v1_job_get(
    State(st): S,
    AxumPath(job_id): AxumPath<String>,
) -> R<Value> {
    let Some(snap) = st.eco_jobs.snapshot(&job_id) else {
        return Err(ApiError(StatusCode::NOT_FOUND, format!("没有任务 {job_id}")));
    };
    Ok(Json(serde_json::to_value(snap).unwrap_or(Value::Null)))
}

pub(crate) async fn v1_job_cancel(
    State(st): S,
    AxumPath(job_id): AxumPath<String>,
) -> R<Value> {
    let Some(cancelling) = st.eco_jobs.cancel(&job_id) else {
        return Err(ApiError(StatusCode::NOT_FOUND, format!("没有任务 {job_id}")));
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
        return Err(ApiError(StatusCode::NOT_FOUND, format!("没有任务 {job_id}")));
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
