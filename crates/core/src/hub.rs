//! Game-agnostic Translation Hub key, precedence, static pack schema, and local lookup/cache scaffolding.
//!
//! No I/O or cloud deployment logic lives here; upper layers can back `HubLookup`
//! with SQLite, local snapshots, or an optional remote cache service.

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::hash::source_hash;
use crate::lang::canonical;

/// Current static Translation Hub pack schema version.
pub const HUB_PACK_VERSION: u32 = 1;

/// Deterministic content hash for Translation Hub pack keys.
///
/// Normalization rules (applied in order):
/// 1. Normalize line endings (`CRLF` and stray `CR` -> `LF`).
/// 2. Trim outer whitespace and collapse internal runs of whitespace (spaces, tabs, newlines)
///    to a single ASCII space.
/// 3. Hash the normalized UTF-8 bytes with SHA-256 and return the first 16 lowercase hex characters
///    (8 bytes / 64 bits).
pub fn compute_source_hash(source: &str) -> String {
    let normalized = source
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let digest = Sha256::digest(normalized.as_bytes());
    let mut out = String::with_capacity(16);
    for byte in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

/// Deterministic relative path for a static Translation Hub pack file.
///
/// Format: `v1/{game_id}/{workshop_id}/{target_lang}.json`
pub fn hub_pack_rel_path(game_id: &str, workshop_id: &str, target_lang: &str) -> String {
    format!(
        "v{}/{}/{}/{}.json",
        HUB_PACK_VERSION,
        game_id.trim().to_ascii_lowercase(),
        workshop_id.trim(),
        canonical(target_lang.trim())
    )
}

/// Content-addressed key for a translated string across games and mods.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct HubKey {
    pub game_id: String,
    pub workshop_id: String,
    pub source_hash: String,
    pub target_lang: String,
}

impl HubKey {
    /// Build a canonical key from raw source text and target language tag.
    pub fn new(
        game_id: impl AsRef<str>,
        workshop_id: impl AsRef<str>,
        source_text: &str,
        target_lang: impl AsRef<str>,
    ) -> Self {
        Self::from_hash(game_id, workshop_id, source_hash(source_text), target_lang)
    }

    /// Build a canonical key from a precomputed `source_hash`.
    pub fn from_hash(
        game_id: impl AsRef<str>,
        workshop_id: impl AsRef<str>,
        source_hash: impl Into<String>,
        target_lang: impl AsRef<str>,
    ) -> Self {
        Self {
            game_id: game_id.as_ref().trim().to_ascii_lowercase(),
            workshop_id: workshop_id.as_ref().trim().to_owned(),
            source_hash: source_hash.into().trim().to_ascii_lowercase(),
            target_lang: canonical(target_lang.as_ref().trim()),
        }
    }

    /// Deterministic flat string representation `(game_id, workshop_id, source_hash, target_lang)`.
    pub fn canonical_key(&self) -> String {
        format!(
            "{}:{}:{}:{}",
            self.game_id, self.workshop_id, self.source_hash, self.target_lang
        )
    }
}

/// Source tier with strict precedence ordering: `Manual > Llm > Mt`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HubSourceTier {
    Mt = 1,
    Llm = 2,
    Manual = 3,
}

impl HubSourceTier {
    pub fn as_str(self) -> &'static str {
        match self {
            HubSourceTier::Mt => "mt",
            HubSourceTier::Llm => "llm",
            HubSourceTier::Manual => "manual",
        }
    }
}

/// Single entry inside a static `HubPack`. Intentionally omits original source text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubPackEntry {
    pub target: String,
    pub tier: HubSourceTier,
}

/// Static CDN-friendly Translation Hub pack schema.
///
/// Entries are keyed by `compute_source_hash(source)` with no original source strings stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HubPack {
    pub version: u32,
    pub game_id: String,
    pub workshop_id: String,
    pub target_lang: String,
    pub updated_at: i64,
    pub entries: BTreeMap<String, HubPackEntry>,
}

impl HubPack {
    /// Create an empty v1 static pack with canonicalized metadata.
    pub fn new(
        game_id: impl AsRef<str>,
        workshop_id: impl AsRef<str>,
        target_lang: impl AsRef<str>,
        updated_at: i64,
    ) -> Self {
        Self {
            version: HUB_PACK_VERSION,
            game_id: game_id.as_ref().trim().to_ascii_lowercase(),
            workshop_id: workshop_id.as_ref().trim().to_owned(),
            target_lang: canonical(target_lang.as_ref().trim()),
            updated_at,
            entries: BTreeMap::new(),
        }
    }

    /// Merge an entry into this pack enforcing `Manual > Llm > Mt` precedence.
    ///
    /// Empty or whitespace-only targets are ignored. Returns `true` if inserted or updated.
    pub fn merge_entry(
        &mut self,
        source_hash: impl Into<String>,
        target: impl Into<String>,
        tier: HubSourceTier,
    ) -> bool {
        let target = target.into();
        if target.trim().is_empty() {
            return false;
        }
        let key = source_hash.into().trim().to_ascii_lowercase();
        if let Some(existing) = self.entries.get(&key)
            && existing.tier > tier
        {
            return false;
        }
        self.entries.insert(key, HubPackEntry { target, tier });
        true
    }
}

/// Single cached translation record returned by or stored in a Translation Hub.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubEntry {
    pub key: HubKey,
    pub target: String,
    pub tier: HubSourceTier,
    pub provider: Option<String>,
    pub updated_at: i64,
}

/// Local/client interface for Translation Hub lookup and precedence-aware caching.
pub trait HubLookup {
    fn get(&self, key: &HubKey) -> Option<HubEntry>;

    /// Store `entry` if no existing entry has strictly higher precedence (`manual > llm > mt`).
    /// For equal precedence, replaces only when `entry.updated_at >= existing.updated_at`.
    /// Returns `true` if inserted or updated.
    fn put(&mut self, entry: HubEntry) -> bool;
}

/// In-memory reference implementation of `HubLookup` for local caching and tests.
#[derive(Debug, Default, Clone)]
pub struct MemoryHub {
    entries: HashMap<HubKey, HubEntry>,
}

impl MemoryHub {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Look up the winning translation among multiple candidate hubs using `manual > llm > mt`.
    pub fn get_best<'a>(
        key: &HubKey,
        hubs: impl IntoIterator<Item = &'a dyn HubLookup>,
    ) -> Option<HubEntry> {
        let mut best: Option<HubEntry> = None;
        for hub in hubs {
            if let Some(cand) = hub.get(key) {
                let replace = match &best {
                    None => true,
                    Some(cur) => {
                        cand.tier > cur.tier
                            || (cand.tier == cur.tier && cand.updated_at > cur.updated_at)
                    }
                };
                if replace {
                    best = Some(cand);
                }
            }
        }
        best
    }
}

impl HubLookup for MemoryHub {
    fn get(&self, key: &HubKey) -> Option<HubEntry> {
        self.entries.get(key).cloned()
    }

    fn put(&mut self, entry: HubEntry) -> bool {
        match self.entries.get(&entry.key) {
            Some(existing) if existing.tier > entry.tier => false,
            Some(existing)
                if existing.tier == entry.tier && existing.updated_at > entry.updated_at =>
            {
                false
            }
            _ => {
                self.entries.insert(entry.key.clone(), entry);
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(key: &HubKey, target: &str, tier: HubSourceTier, updated_at: i64) -> HubEntry {
        HubEntry {
            key: key.clone(),
            target: target.to_owned(),
            tier,
            provider: Some(tier.as_str().to_owned()),
            updated_at,
        }
    }

    #[test]
    fn compute_source_hash_normalizes_whitespace_and_truncates_sha256() {
        let h1 = compute_source_hash("Hello   world\r\n  from\tUnilang");
        let h2 = compute_source_hash("  Hello world\nfrom Unilang  ");
        assert_eq!(h1, h2);
        assert_eq!(h1.len(), 16);
        assert!(
            h1.chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        );
        assert_ne!(h1, compute_source_hash("Hello world from Other"));
    }

    #[test]
    fn hub_pack_rel_path_canonicalizes_segments() {
        assert_eq!(
            hub_pack_rel_path("SampleGame", " 123456 ", "zh-CN"),
            "v1/samplegame/123456/zh-Hans.json"
        );
    }

    #[test]
    fn hub_pack_merge_entry_enforces_precedence() {
        let mut pack = HubPack::new("DemoGame", "42", "zh-CN", 1_700_000_000);
        let h = compute_source_hash("Open the gate");

        assert!(!pack.merge_entry(&h, "   ", HubSourceTier::Manual));
        assert!(pack.entries.is_empty());

        assert!(pack.merge_entry(&h, "mt_v1", HubSourceTier::Mt));
        assert_eq!(pack.entries[&h].target, "mt_v1");

        assert!(pack.merge_entry(&h, "llm_v1", HubSourceTier::Llm));
        assert_eq!(pack.entries[&h].target, "llm_v1");

        assert!(!pack.merge_entry(&h, "mt_v2", HubSourceTier::Mt));
        assert_eq!(pack.entries[&h].target, "llm_v1");

        assert!(pack.merge_entry(&h, "manual_v1", HubSourceTier::Manual));
        assert_eq!(pack.entries[&h].target, "manual_v1");
        assert_eq!(pack.entries[&h].tier, HubSourceTier::Manual);

        assert!(!pack.merge_entry(&h, "llm_v2", HubSourceTier::Llm));
        assert_eq!(pack.entries[&h].target, "manual_v1");

        assert!(pack.merge_entry(&h, "manual_v2", HubSourceTier::Manual));
        assert_eq!(pack.entries[&h].target, "manual_v2");
    }

    #[test]
    fn key_canonicalizes_game_lang_and_hashes_source() {
        let a = HubKey::new("SampleGame", "123456", "Hello world", "zh-CN");
        let b = HubKey::new("samplegame", " 123456 ", "Hello world", "zh-Hans");
        assert_eq!(a, b);
        assert_eq!(a.game_id, "samplegame");
        assert_eq!(a.workshop_id, "123456");
        assert_eq!(a.target_lang, "zh-Hans");
        assert_eq!(a.source_hash.len(), 32);
        assert_eq!(
            a.canonical_key(),
            format!("samplegame:123456:{}:zh-Hans", a.source_hash)
        );
    }

    #[test]
    fn precedence_manual_over_llm_over_mt() {
        assert!(HubSourceTier::Manual > HubSourceTier::Llm);
        assert!(HubSourceTier::Llm > HubSourceTier::Mt);

        let key = HubKey::new("demo", "999", "Open the gate.", "zh-Hans");
        let mut hub = MemoryHub::new();

        assert!(hub.put(entry(&key, "mt_v1", HubSourceTier::Mt, 100)));
        assert_eq!(hub.get(&key).unwrap().target, "mt_v1");

        // Upgrade MT -> LLM
        assert!(hub.put(entry(&key, "llm_v1", HubSourceTier::Llm, 90)));
        assert_eq!(hub.get(&key).unwrap().target, "llm_v1");

        // Never downgrade LLM -> MT
        assert!(!hub.put(entry(&key, "mt_v2", HubSourceTier::Mt, 500)));
        assert_eq!(hub.get(&key).unwrap().target, "llm_v1");

        // Upgrade LLM -> Manual
        assert!(hub.put(entry(&key, "manual_v1", HubSourceTier::Manual, 120)));
        assert_eq!(hub.get(&key).unwrap().target, "manual_v1");

        // Never downgrade Manual -> LLM
        assert!(!hub.put(entry(&key, "llm_v2", HubSourceTier::Llm, 999)));
        assert_eq!(hub.get(&key).unwrap().target, "manual_v1");

        // Same-tier older timestamp ignored; newer accepted
        assert!(!hub.put(entry(&key, "manual_old", HubSourceTier::Manual, 110)));
        assert!(hub.put(entry(&key, "manual_v2", HubSourceTier::Manual, 130)));
        assert_eq!(hub.get(&key).unwrap().target, "manual_v2");
    }

    #[test]
    fn get_best_merges_multiple_hubs_by_precedence() {
        let key = HubKey::new("demo", "42", "Save game", "zh-Hans");
        let mut mt_hub = MemoryHub::new();
        let mut llm_hub = MemoryHub::new();
        let mut manual_hub = MemoryHub::new();

        mt_hub.put(entry(&key, "mt", HubSourceTier::Mt, 300));
        llm_hub.put(entry(&key, "llm", HubSourceTier::Llm, 200));
        assert_eq!(
            MemoryHub::get_best(&key, [&mt_hub as &dyn HubLookup, &llm_hub])
                .unwrap()
                .target,
            "llm"
        );

        manual_hub.put(entry(&key, "manual", HubSourceTier::Manual, 100));
        assert_eq!(
            MemoryHub::get_best(&key, [&mt_hub as &dyn HubLookup, &llm_hub, &manual_hub])
                .unwrap()
                .target,
            "manual"
        );
    }
}
