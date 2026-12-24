//! Game-agnostic Translation Hub key, precedence, and local lookup/cache scaffolding.
//!
//! No I/O or cloud deployment logic lives here; upper layers can back `HubLookup`
//! with SQLite, local snapshots, or an optional remote cache service.

use std::collections::HashMap;

use crate::hash::source_hash;
use crate::lang::canonical;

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
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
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
