//! 翻译记忆（架构文档 §6 T0）：归一化、匹配度打分、TMX 交换。
//!
//! 本 crate 不碰数据库。存储与候选召回在 `unilang-store`（FTS5 trigram），
//! 这里负责「召回之后怎么打分」和「怎么与 OmegaT / Trados 等工具交换」。

pub mod tmx;

use unilang_core::source_hash;

/// 精确匹配用的归一化：去首尾空白、连续空白合并为一个空格。保留大小写与标点。
pub fn normalize(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// 归一化文本的指纹，用作精确匹配的索引键。
pub fn norm_hash(text: &str) -> String {
    source_hash(&normalize(text))
}

/// 模糊匹配用的分词：小写；按非字母数字切分；数字统一成 `#`（数字不同不影响匹配度）。
pub fn tokens(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(|t| {
            if t.chars().all(|c| c.is_ascii_digit()) {
                "#".to_owned()
            } else {
                t.to_lowercase()
            }
        })
        .collect()
}

/// 召回查询要用的词：长度 ≥ 3（trigram 索引的下限），去重，最多 `max` 个，长词优先。
pub fn recall_terms(text: &str, max: usize) -> Vec<String> {
    let mut words: Vec<String> = tokens(text)
        .into_iter()
        .filter(|t| t.chars().count() >= 3)
        .collect();
    words.sort_by_key(|w| std::cmp::Reverse(w.chars().count()));
    words.dedup();
    let mut seen = std::collections::HashSet::new();
    words.retain(|w| seen.insert(w.clone()));
    words.truncate(max);
    words
}

/// 匹配度 0–101，沿用 CAT 工具的习惯：
/// - 101：上下文完全匹配（同游戏、同 key、原文相同）
/// - 100：归一化后完全相同
/// - 99：只差大小写或标点
/// - 其余：词级编辑距离（≥4 个词）或字符级编辑距离（短文本）
pub fn score(query: &str, candidate: &str) -> u8 {
    let (q, c) = (normalize(query), normalize(candidate));
    if q == c {
        return 100;
    }
    let (tq, tc) = (tokens(&q), tokens(&c));
    if !tq.is_empty() && tq == tc {
        return 99;
    }
    let sim = if tq.len().max(tc.len()) >= 4 {
        let d = strsim::generic_levenshtein(&tq, &tc);
        1.0 - d as f64 / tq.len().max(tc.len()) as f64
    } else {
        strsim::normalized_levenshtein(&q.to_lowercase(), &c.to_lowercase())
    };
    // 非完全相同的上限 98，避免与 99/100 的语义混淆。
    ((sim * 100.0).floor() as i64).clamp(0, 98) as u8
}

/// TM 条目质量等级，用于同分时排序：定稿 > 已校对 > 已翻译 > 草稿。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Quality {
    Draft = 0,
    Translated = 1,
    Reviewed = 2,
    Final = 3,
}

impl Quality {
    pub fn as_str(self) -> &'static str {
        match self {
            Quality::Draft => "draft",
            Quality::Translated => "translated",
            Quality::Reviewed => "reviewed",
            Quality::Final => "final",
        }
    }

    pub fn parse(s: &str) -> Option<Quality> {
        Some(match s {
            "draft" => Quality::Draft,
            "translated" => Quality::Translated,
            "reviewed" => Quality::Reviewed,
            "final" => Quality::Final,
            _ => return None,
        })
    }

    pub fn from_state(s: unilang_core::State) -> Option<Quality> {
        use unilang_core::State;
        Some(match s {
            State::Draft => Quality::Draft,
            State::Translated => Quality::Translated,
            State::Reviewed => Quality::Reviewed,
            State::Final => Quality::Final,
            _ => return None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_collapses_whitespace_only() {
        assert_eq!(normalize("  Power\t &  Core \n"), "Power & Core");
        assert_eq!(norm_hash("a  b"), norm_hash(" a b "));
        assert_ne!(norm_hash("a b"), norm_hash("A b"));
    }

    #[test]
    fn score_tiers() {
        assert_eq!(score("Power Core", " Power  Core"), 100);
        assert_eq!(score("Power core!", "power Core"), 99);
        assert_eq!(
            score("Has 3 items", "Has 12 items"),
            99,
            "只差数字视为同一句"
        );
        let s = score(
            "Select a recipe on the left to queue",
            "Select an item on the left to queue",
        );
        assert!((70..=90).contains(&s), "{s}");
        assert!(score("Logistics Terminal", "Weapon Rack") < 50);
    }

    #[test]
    fn recall_terms_prefer_long_words() {
        assert_eq!(
            recall_terms("Open the storage bus terminal", 3),
            vec!["terminal", "storage", "open"]
        );
    }
}
