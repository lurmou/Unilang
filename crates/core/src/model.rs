use serde::{Deserialize, Serialize};

use crate::state::State;

/// 译文来源。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    Human,
    Import,
    Tm,
    Mt,
    Llm,
}

impl Origin {
    pub fn as_str(self) -> &'static str {
        match self {
            Origin::Human => "human",
            Origin::Import => "import",
            Origin::Tm => "tm",
            Origin::Mt => "mt",
            Origin::Llm => "llm",
        }
    }
}

/// 一个 mod（或一个资源）的各状态计数。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StateCounts {
    pub untranslated: u64,
    pub draft: u64,
    pub translated: u64,
    pub reviewed: u64,
    pub final_: u64,
    pub needs_review: u64,
    pub obsolete: u64,
}

impl StateCounts {
    pub fn add(&mut self, state: State, n: u64) {
        let slot = match state {
            State::Untranslated => &mut self.untranslated,
            State::Draft => &mut self.draft,
            State::Translated => &mut self.translated,
            State::Reviewed => &mut self.reviewed,
            State::Final => &mut self.final_,
            State::NeedsReview => &mut self.needs_review,
            State::Obsolete => &mut self.obsolete,
        };
        *slot += n;
    }

    /// 不含已废弃的有效条数。
    pub fn active(&self) -> u64 {
        self.untranslated
            + self.draft
            + self.translated
            + self.reviewed
            + self.final_
            + self.needs_review
    }

    pub fn done(&self) -> u64 {
        self.translated + self.reviewed + self.final_
    }
}

/// mod 级状态（架构文档 §4）。M1 只根据计数推导；
/// 「有更新 / 已发布 / 停更」依赖维护引擎（M3），届时由 `pending_update` 等输入驱动。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModStatus {
    New,
    InProgress,
    AwaitingReview,
    Complete,
    HasUpdate,
}

impl ModStatus {
    pub fn derive(c: &StateCounts, pending_update: bool) -> ModStatus {
        if pending_update || c.needs_review > 0 {
            return ModStatus::HasUpdate;
        }
        let active = c.active();
        if active == 0 || c.untranslated == active {
            return ModStatus::New;
        }
        if c.untranslated > 0 {
            return ModStatus::InProgress;
        }
        if c.draft > 0 || c.translated > 0 {
            return ModStatus::AwaitingReview;
        }
        ModStatus::Complete
    }

    pub fn as_str(self) -> &'static str {
        match self {
            ModStatus::New => "new",
            ModStatus::InProgress => "in_progress",
            ModStatus::AwaitingReview => "awaiting_review",
            ModStatus::Complete => "complete",
            ModStatus::HasUpdate => "has_update",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derive_mod_status() {
        let mut c = StateCounts::default();
        c.add(State::Untranslated, 10);
        assert_eq!(ModStatus::derive(&c, false), ModStatus::New);
        c.add(State::Translated, 5);
        assert_eq!(ModStatus::derive(&c, false), ModStatus::InProgress);
        c.untranslated = 0;
        assert_eq!(ModStatus::derive(&c, false), ModStatus::AwaitingReview);
        c.translated = 0;
        c.add(State::Final, 5);
        assert_eq!(ModStatus::derive(&c, false), ModStatus::Complete);
        c.add(State::NeedsReview, 1);
        assert_eq!(ModStatus::derive(&c, false), ModStatus::HasUpdate);
    }
}
