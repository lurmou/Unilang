//! Read-only static Translation Hub HTTP client (`HttpHub`) and SQLite pack exporter.
//!
//! Fetches `v1/{game_id}/{workshop_id}/{target_lang}.json` with local JSON + ETag sidecar
//! caching (`If-None-Match` / `304 Not Modified`). Treats `404`, network errors, and timeouts
//! gracefully as cache fallback or miss without failing callers.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result};
use reqwest::header::{ETAG, IF_NONE_MATCH};
use unilang_core::lang::canonical;
use unilang_core::{HubPack, HubSourceTier, compute_source_hash, hub_pack_rel_path};
use unilang_store::Store;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(10);

/// Read-only HTTP client for static CDN-hosted Translation Hub packs.
#[derive(Debug, Clone)]
pub struct HttpHub {
    base_url: String,
    cache_dir: PathBuf,
    client: reqwest::Client,
}

impl HttpHub {
    /// Construct a new `HttpHub` with a default 10-second request timeout.
    pub fn new(base_url: impl Into<String>, cache_dir: impl Into<PathBuf>) -> Result<Self> {
        Self::with_timeout(base_url, cache_dir, DEFAULT_TIMEOUT)
    }

    /// Construct a new `HttpHub` with a custom request timeout.
    pub fn with_timeout(
        base_url: impl Into<String>,
        cache_dir: impl Into<PathBuf>,
        timeout: Duration,
    ) -> Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(timeout)
            .build()
            .context("构建 Translation Hub HTTP 客户端失败")?;
        Ok(Self {
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            cache_dir: cache_dir.into(),
            client,
        })
    }

    /// Fetch a static `HubPack` using conditional `If-None-Match` caching.
    ///
    /// - `200 OK`: validates JSON, writes cache file + `.etag` sidecar, returns `Some(pack)`.
    /// - `304 Not Modified`: returns cached `HubPack` if valid.
    /// - `404 Not Found`: returns `None` (clean miss).
    /// - Network error, timeout, or other error status: falls back to valid local cache or `None`.
    pub async fn fetch_pack(
        &self,
        game_id: &str,
        workshop_id: &str,
        target_lang: &str,
    ) -> Option<HubPack> {
        let rel = hub_pack_rel_path(game_id, workshop_id, target_lang);
        let url = format!("{}/{}", self.base_url, rel);
        let cache_path = self.cache_dir.join(&rel);
        let etag_path = etag_sidecar_path(&cache_path);

        let mut req = self.client.get(&url);
        if let Some(etag) = read_trimmed_file(&etag_path) {
            req = req.header(IF_NONE_MATCH, etag);
        }

        let resp = match req.send().await {
            Ok(r) => r,
            Err(_) => return read_cached_pack(&cache_path),
        };

        let status = resp.status();
        if status == reqwest::StatusCode::NOT_MODIFIED {
            return read_cached_pack(&cache_path);
        }
        if status == reqwest::StatusCode::NOT_FOUND {
            return None;
        }
        if !status.is_success() {
            return read_cached_pack(&cache_path);
        }

        let new_etag = resp
            .headers()
            .get(ETAG)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);

        let body = match resp.text().await {
            Ok(b) => b,
            Err(_) => return read_cached_pack(&cache_path),
        };

        let pack: HubPack = match serde_json::from_str(&body) {
            Ok(p) => p,
            Err(_) => return read_cached_pack(&cache_path),
        };

        let cache_path_w = cache_path.clone();
        let etag_path_w = etag_path.clone();
        let _ = tokio::task::spawn_blocking(move || {
            if let Some(parent) = cache_path_w.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::write(&cache_path_w, &body);
            if let Some(etag) = new_etag {
                let _ = std::fs::write(&etag_path_w, etag);
            }
        })
        .await;

        Some(pack)
    }

    /// Synchronously read a previously cached `HubPack` from disk without issuing HTTP requests.
    pub fn read_cached(
        &self,
        game_id: &str,
        workshop_id: &str,
        target_lang: &str,
    ) -> Option<HubPack> {
        let rel = hub_pack_rel_path(game_id, workshop_id, target_lang);
        read_cached_pack(&self.cache_dir.join(rel))
    }
}

fn etag_sidecar_path(cache_path: &Path) -> PathBuf {
    let file_name = cache_path
        .file_name()
        .map(|n| format!("{}.etag", n.to_string_lossy()))
        .unwrap_or_else(|| "pack.json.etag".to_owned());
    cache_path.with_file_name(file_name)
}

fn read_trimmed_file(path: &Path) -> Option<String> {
    let s = std::fs::read_to_string(path).ok()?;
    let trimmed = s.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn read_cached_pack(path: &Path) -> Option<HubPack> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

/// Map Unilang's `(state, origin, locked)` tuple into `HubSourceTier`.
///
/// Locked, `reviewed`, `final`, `human`, and `import` entries map to `Manual`;
/// `llm` maps to `Llm`; `mt`, `tm`, `glossary`, and other machine sources map to `Mt`.
pub fn map_row_tier(state: &str, origin: Option<&str>, locked: bool) -> HubSourceTier {
    if locked || matches!(state, "reviewed" | "final") {
        return HubSourceTier::Manual;
    }
    match origin {
        Some("human") | Some("import") => HubSourceTier::Manual,
        Some("llm") => HubSourceTier::Llm,
        _ => HubSourceTier::Mt,
    }
}

/// Export a static `HubPack` from a SQLite database opened strictly read-only.
///
/// Zero original source strings are included in the returned pack; keys are computed with
/// `compute_source_hash` and merged using `Manual > Llm > Mt` precedence.
pub fn export_hub_pack(
    db_path: &Path,
    game_id: &str,
    target_lang: &str,
    workshop_id: &str,
    mod_ref: Option<&str>,
) -> Result<HubPack> {
    let store = Store::open_readonly(db_path)
        .with_context(|| format!("以只读方式打开数据库 {}", db_path.display()))?;
    let game = game_id.trim().to_ascii_lowercase();
    let lang = canonical(target_lang.trim());
    let ws = workshop_id.trim();

    let rows = store
        .hub_export_rows(&game, &lang, Some(ws), mod_ref)
        .context("查询待导出的 Hub 译文失败")?;

    let updated_at = rows
        .iter()
        .map(|r| r.updated_at)
        .max()
        .unwrap_or_else(now_unix);

    let mut pack = HubPack::new(&game, ws, &lang, updated_at);
    for row in rows {
        let hash = compute_source_hash(&row.source);
        let tier = map_row_tier(&row.state, row.origin.as_deref(), row.locked);
        pack.merge_entry(hash, row.target, tier);
    }
    Ok(pack)
}

fn now_unix() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn sample_pack() -> HubPack {
        let mut pack = HubPack::new("demo", "12345", "zh-Hans", 1_700_000_001);
        pack.merge_entry(
            compute_source_hash("Open door"),
            "开门",
            HubSourceTier::Manual,
        );
        pack
    }

    #[tokio::test]
    async fn fetch_200_writes_cache_and_etag_then_304_hits_cache() {
        let server = MockServer::start().await;
        let tmp = tempfile::tempdir().unwrap();
        let pack = sample_pack();
        let body = serde_json::to_string(&pack).unwrap();

        Mock::given(method("GET"))
            .and(path("/v1/demo/12345/zh-Hans.json"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_string(body)
                    .insert_header("etag", "\"abc-123\""),
            )
            .expect(1)
            .mount(&server)
            .await;

        let hub = HttpHub::new(server.uri(), tmp.path()).unwrap();
        let got = hub.fetch_pack("demo", "12345", "zh-CN").await.unwrap();
        assert_eq!(got, pack);

        let cache_file = tmp.path().join("v1/demo/12345/zh-Hans.json");
        let etag_file = tmp.path().join("v1/demo/12345/zh-Hans.json.etag");
        assert!(cache_file.exists());
        assert_eq!(std::fs::read_to_string(&etag_file).unwrap(), "\"abc-123\"");
        assert_eq!(hub.read_cached("demo", "12345", "zh-Hans").unwrap(), pack);

        server.reset().await;
        Mock::given(method("GET"))
            .and(path("/v1/demo/12345/zh-Hans.json"))
            .and(header("if-none-match", "\"abc-123\""))
            .respond_with(ResponseTemplate::new(304))
            .expect(1)
            .mount(&server)
            .await;

        let got_304 = hub.fetch_pack("demo", "12345", "zh-Hans").await.unwrap();
        assert_eq!(got_304, pack);
    }

    #[tokio::test]
    async fn fetch_404_returns_none_gracefully() {
        let server = MockServer::start().await;
        let tmp = tempfile::tempdir().unwrap();

        Mock::given(method("GET"))
            .and(path("/v1/demo/99999/zh-Hans.json"))
            .respond_with(ResponseTemplate::new(404))
            .expect(1)
            .mount(&server)
            .await;

        let hub = HttpHub::new(server.uri(), tmp.path()).unwrap();
        assert!(hub.fetch_pack("demo", "99999", "zh-Hans").await.is_none());
    }

    #[tokio::test]
    async fn fetch_network_error_falls_back_to_cache_or_none() {
        let tmp = tempfile::tempdir().unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let dead_uri = format!("http://{}", listener.local_addr().unwrap());
        drop(listener);

        let hub = HttpHub::with_timeout(dead_uri, tmp.path(), Duration::from_millis(500)).unwrap();
        assert!(hub.fetch_pack("demo", "555", "zh-Hans").await.is_none());

        let pack = sample_pack();
        let cache_file = tmp.path().join("v1/demo/12345/zh-Hans.json");
        std::fs::create_dir_all(cache_file.parent().unwrap()).unwrap();
        std::fs::write(&cache_file, serde_json::to_string(&pack).unwrap()).unwrap();

        let fallback = hub.fetch_pack("demo", "12345", "zh-Hans").await.unwrap();
        assert_eq!(fallback, pack);
    }

    #[test]
    fn pack_merge_precedence_manual_over_llm_over_mt() {
        let mut pack = HubPack::new("demo", "77", "zh-Hans", 10);
        let h = compute_source_hash("Close gate");
        assert!(pack.merge_entry(&h, "mt", HubSourceTier::Mt));
        assert!(pack.merge_entry(&h, "llm", HubSourceTier::Llm));
        assert!(!pack.merge_entry(&h, "mt-stale", HubSourceTier::Mt));
        assert!(pack.merge_entry(&h, "manual", HubSourceTier::Manual));
        assert!(!pack.merge_entry(&h, "llm-stale", HubSourceTier::Llm));
        assert_eq!(pack.entries[&h].target, "manual");
        assert_eq!(pack.entries[&h].tier, HubSourceTier::Manual);
    }

    #[test]
    fn export_hub_pack_populates_rows_with_precedence_and_no_source_strings() {
        use unilang_core::{Origin, State, Status};

        let tmp = tempfile::tempdir().unwrap();
        let db = tmp.path().join("hub_export.sqlite");
        let store = Store::open(&db).unwrap();
        store.upsert_game("demo", "Demo Game").unwrap();
        let mod_id = store.upsert_mod("demo", "Sample Mod", "sample_root").unwrap();
        let res_id = store
            .upsert_resource(mod_id, 0, "xml", "en.xml", "zh.xml", "en", "zh-Hans")
            .unwrap();

        let status = |state: State| Status {
            state,
            locked: false,
            doubt: false,
            has_text: true,
        };

        // Populate duplicate sources across units to verify Manual > Llm > Mt precedence.
        let u_mt = store
            .insert_unit(res_id, 0, "k_mt", "Secret door phrase", "h1")
            .unwrap();
        let u_llm = store
            .insert_unit(res_id, 1, "k_llm", "Secret door phrase", "h1")
            .unwrap();
        let u_manual = store
            .insert_unit(res_id, 2, "k_manual", "Secret door phrase", "h1")
            .unwrap();
        let u_llm_only = store
            .insert_unit(res_id, 3, "k_llm_only", "Reactor core warning", "h2")
            .unwrap();
        let u_draft = store
            .insert_unit(res_id, 4, "k_draft", "Draft only source", "h3")
            .unwrap();

        store
            .put_translation(
                u_mt,
                "zh-Hans",
                Some("密门机翻"),
                status(State::Translated),
                Some(Origin::Mt),
            )
            .unwrap();
        store
            .put_translation(
                u_llm,
                "zh-Hans",
                Some("密门模型"),
                status(State::Translated),
                Some(Origin::Llm),
            )
            .unwrap();
        store
            .put_translation(
                u_manual,
                "zh-Hans",
                Some("暗门"),
                status(State::Reviewed),
                Some(Origin::Human),
            )
            .unwrap();
        store
            .put_translation(
                u_llm_only,
                "zh-Hans",
                Some("反应堆核心警告"),
                status(State::Translated),
                Some(Origin::Llm),
            )
            .unwrap();
        store
            .put_translation(
                u_draft,
                "zh-Hans",
                Some("不应导出草稿"),
                status(State::Draft),
                Some(Origin::Mt),
            )
            .unwrap();
        drop(store);

        let pack = export_hub_pack(&db, "demo", "zh-Hans", "987654", Some("sample_root"))
            .unwrap();
        assert_eq!(pack.version, 1);
        assert_eq!(pack.game_id, "demo");
        assert_eq!(pack.workshop_id, "987654");
        assert_eq!(pack.target_lang, "zh-Hans");
        assert_eq!(pack.entries.len(), 2);

        let h_door = compute_source_hash("Secret door phrase");
        let h_core = compute_source_hash("Reactor core warning");
        assert_eq!(pack.entries[&h_door].target, "暗门");
        assert_eq!(pack.entries[&h_door].tier, HubSourceTier::Manual);
        assert_eq!(pack.entries[&h_core].target, "反应堆核心警告");
        assert_eq!(pack.entries[&h_core].tier, HubSourceTier::Llm);

        for k in pack.entries.keys() {
            assert_eq!(k.len(), 16, "source_hash must be 16 hex chars: {k}");
            assert!(k.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        }

        let json = serde_json::to_string(&pack).unwrap();
        let val: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(val["version"], 1);
        assert!(val["entries"].is_object());
        for forbidden_src in [
            "Secret door phrase",
            "Reactor core warning",
            "Draft only source",
        ] {
            assert!(
                !json.contains(forbidden_src),
                "exported HubPack must not leak source string: {forbidden_src}"
            );
        }
    }
}
