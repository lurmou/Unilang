//! Game-agnostic tiered translation routing policy.
//!
//! Free MT / TM / glossary remains the default (0 MB download, zero LLM calls).
//! Optional OpenAI-compatible endpoints (including local Ollama / LM Studio URLs)
//! are only targeted for hard, multiline, or dialogue-like strings when configured.

/// Target translation tier selected for a single string unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TranslationTier {
    /// Use exact TM, glossary match, or free/configured MT first.
    FreeOrGlossary,
    /// Prefer an optional configured LLM (OpenAI-compatible / Ollama / LM Studio).
    LlmPreferred,
}

/// Game-agnostic metadata describing a string unit to be routed.
#[derive(Debug, Clone, Default)]
pub struct RouteContext {
    pub source: String,
    pub item_type: Option<String>,
    pub has_placeholders: bool,
    pub has_exact_tm: bool,
    pub has_exact_glossary: bool,
}

/// Configurable routing policy; no game-specific terms or item types are hardcoded.
#[derive(Debug, Clone)]
pub struct TierPolicy {
    /// Whether an optional OpenAI-compatible / local LLM endpoint is configured.
    pub llm_configured: bool,
    /// Minimum character count for prose-like strings to prefer LLM routing.
    pub min_dialogue_chars: usize,
    /// Route multiline strings to LLM when configured.
    pub route_multiline_to_llm: bool,
    /// Caller-supplied item type labels (case-insensitive) that should prefer LLM.
    pub route_types: Vec<String>,
}

impl Default for TierPolicy {
    fn default() -> Self {
        Self {
            llm_configured: false,
            min_dialogue_chars: 40,
            route_multiline_to_llm: true,
            route_types: Vec::new(),
        }
    }
}

/// Classify whether a unit should stay on free MT/TM/glossary or route to an optional LLM.
pub fn classify_tier(ctx: &RouteContext, policy: &TierPolicy) -> TranslationTier {
    if !policy.llm_configured {
        return TranslationTier::FreeOrGlossary;
    }
    if ctx.has_exact_tm || ctx.has_exact_glossary {
        return TranslationTier::FreeOrGlossary;
    }
    if let Some(kind) = ctx.item_type.as_deref() {
        let kind_lc = kind.trim().to_ascii_lowercase();
        if !kind_lc.is_empty()
            && policy
                .route_types
                .iter()
                .any(|t| t.trim().eq_ignore_ascii_case(&kind_lc))
        {
            return TranslationTier::LlmPreferred;
        }
    }
    let text = ctx.source.trim();
    if policy.route_multiline_to_llm && text.contains('\n') {
        return TranslationTier::LlmPreferred;
    }
    if text.chars().count() >= policy.min_dialogue_chars {
        return TranslationTier::LlmPreferred;
    }
    // Sentence-like punctuation with at least a few words usually signals dialogue or lore.
    let word_count = text.split_whitespace().count();
    let has_sentence_punct = text.contains('.')
        || text.contains('!')
        || text.contains('?')
        || text.contains('"')
        || text.contains('\u{201c}')
        || text.contains('\u{201d}');
    if word_count >= 4 && has_sentence_punct {
        return TranslationTier::LlmPreferred;
    }
    TranslationTier::FreeOrGlossary
}

/// Returns `true` when `base_url` points to a local/LAN OpenAI-compatible server
/// (e.g. Ollama on `127.0.0.1:11434/v1` or LM Studio on `localhost:1234/v1`).
pub fn is_local_llm_url(base_url: &str) -> bool {
    unilang_mt::llm::is_local_base_url(base_url)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_to_free_or_glossary_when_no_llm_configured() {
        let policy = TierPolicy::default();
        let ctx = RouteContext {
            source: "Long dramatic sentence with plenty of words and emotion!".into(),
            item_type: Some("dialogue".into()),
            ..Default::default()
        };
        assert_eq!(
            classify_tier(&ctx, &policy),
            TranslationTier::FreeOrGlossary
        );
    }

    #[test]
    fn keeps_short_ui_and_exact_hits_on_free_tier_even_with_llm() {
        let policy = TierPolicy {
            llm_configured: true,
            route_types: vec!["dialogue".into()],
            ..Default::default()
        };

        let short_ui = RouteContext {
            source: "Save Game".into(),
            ..Default::default()
        };
        assert_eq!(
            classify_tier(&short_ui, &policy),
            TranslationTier::FreeOrGlossary
        );

        let exact_tm = RouteContext {
            source: "Long dramatic sentence with plenty of words and emotion!".into(),
            has_exact_tm: true,
            ..Default::default()
        };
        assert_eq!(
            classify_tier(&exact_tm, &policy),
            TranslationTier::FreeOrGlossary
        );

        let exact_glossary = RouteContext {
            source: "Sample Term".into(),
            item_type: Some("dialogue".into()),
            has_exact_glossary: true,
            ..Default::default()
        };
        assert_eq!(
            classify_tier(&exact_glossary, &policy),
            TranslationTier::FreeOrGlossary
        );
    }

    #[test]
    fn routes_hard_dialogue_multiline_and_configured_types_to_llm() {
        let policy = TierPolicy {
            llm_configured: true,
            route_types: vec!["dialogue".into()],
            ..Default::default()
        };

        let by_type = RouteContext {
            source: "Hey there".into(),
            item_type: Some("Dialogue".into()),
            ..Default::default()
        };
        assert_eq!(
            classify_tier(&by_type, &policy),
            TranslationTier::LlmPreferred
        );

        let multiline = RouteContext {
            source: "Line one\nLine two".into(),
            ..Default::default()
        };
        assert_eq!(
            classify_tier(&multiline, &policy),
            TranslationTier::LlmPreferred
        );

        let sentence = RouteContext {
            source: "We need to leave now!".into(),
            ..Default::default()
        };
        assert_eq!(
            classify_tier(&sentence, &policy),
            TranslationTier::LlmPreferred
        );
    }

    #[test]
    fn recognizes_local_openai_compatible_endpoints() {
        assert!(is_local_llm_url("http://127.0.0.1:11434/v1"));
        assert!(is_local_llm_url("http://localhost:1234/v1"));
        assert!(!is_local_llm_url("https://api.openai.com/v1"));
    }
}
