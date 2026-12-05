use serde::{Deserialize, Serialize};

use crate::state::State;

/// 译文来源。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    Human,
    Import,
    Tm,
    Glossary,
    Mt,
    Llm,
}

impl Origin {
    pub fn as_str(self) -> &'static str {
        match self {
            Origin::Human => "human",
            Origin::Import => "import",
            Origin::Tm => "tm",
            Origin::Glossary => "glossary",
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

/// mod 级状态（架构文档 §4）：由译文计数和维护引擎的信号推导，不手工设置。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModStatus {
    New,
    InProgress,
    AwaitingReview,
    Complete,
    HasUpdate,
    /// 最近一次导出 / 打包对应的就是当前原文，且没有未翻译条目。
    Published,
    /// 创意工坊上已找不到（删除或下架）。
    Removed,
}

/// 维护引擎提供的信号。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Signals {
    /// 远程有新版本还没下载，或原文变化尚未处理。
    pub pending_update: bool,
    /// 发布记录的原文指纹等于当前指纹。
    pub published_current: bool,
    pub remote_missing: bool,
}

impl ModStatus {
    pub fn derive(c: &StateCounts, sig: Signals) -> ModStatus {
        if sig.remote_missing {
            return ModStatus::Removed;
        }
        if sig.pending_update || c.needs_review > 0 {
            return ModStatus::HasUpdate;
        }
        if sig.published_current && c.untranslated == 0 && c.active() > 0 {
            return ModStatus::Published;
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
            ModStatus::Published => "published",
            ModStatus::Removed => "removed",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn derive_mod_status() {
        let none = Signals::default();
        let mut c = StateCounts::default();
        c.add(State::Untranslated, 10);
        assert_eq!(ModStatus::derive(&c, none), ModStatus::New);
        c.add(State::Translated, 5);
        assert_eq!(ModStatus::derive(&c, none), ModStatus::InProgress);
        c.untranslated = 0;
        assert_eq!(ModStatus::derive(&c, none), ModStatus::AwaitingReview);
        let published = Signals {
            published_current: true,
            ..none
        };
        assert_eq!(ModStatus::derive(&c, published), ModStatus::Published);
        c.translated = 0;
        c.add(State::Final, 5);
        assert_eq!(ModStatus::derive(&c, none), ModStatus::Complete);
        assert_eq!(
            ModStatus::derive(
                &c,
                Signals {
                    pending_update: true,
                    ..published
                }
            ),
            ModStatus::HasUpdate
        );
        c.add(State::NeedsReview, 1);
        assert_eq!(ModStatus::derive(&c, none), ModStatus::HasUpdate);
        assert_eq!(
            ModStatus::derive(
                &c,
                Signals {
                    remote_missing: true,
                    ..none
                }
            ),
            ModStatus::Removed
        );
    }
}
