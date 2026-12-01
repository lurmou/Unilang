//! 单条译文的状态机（架构文档 §4）。
//!
//! 状态转换是纯函数：调用方传入当前 `Status` 和 `Event`，得到新 `Status` 或拒绝原因。
//! 存储层只持久化结果，不自行判断转换是否合法。

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// 没有译文。
    Untranslated,
    /// 机翻或 LLM 草稿，未经人工确认。
    Draft,
    /// 有译文（人工输入或从现有汉化文件导入）。
    Translated,
    /// 已校对。
    Reviewed,
    /// 定稿。
    Final,
    /// 原文变了，旧译文保留待复核。
    NeedsReview,
    /// 原文已删除，译文保留进 TM。
    Obsolete,
}

impl State {
    pub const ALL: [State; 7] = [
        State::Untranslated,
        State::Draft,
        State::Translated,
        State::Reviewed,
        State::Final,
        State::NeedsReview,
        State::Obsolete,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            State::Untranslated => "untranslated",
            State::Draft => "draft",
            State::Translated => "translated",
            State::Reviewed => "reviewed",
            State::Final => "final",
            State::NeedsReview => "needs_review",
            State::Obsolete => "obsolete",
        }
    }

    pub fn parse(s: &str) -> Option<State> {
        State::ALL.into_iter().find(|st| st.as_str() == s)
    }

    /// 这个状态下的译文能否写进游戏文件。
    pub fn exportable(self) -> bool {
        matches!(
            self,
            State::Draft | State::Translated | State::Reviewed | State::Final | State::NeedsReview
        )
    }
}

/// 一条译文的完整状态。`doubt`（有疑问）是正交标记，不占状态位。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Status {
    pub state: State,
    /// 人工改过：机器流程不得覆盖。
    pub locked: bool,
    pub doubt: bool,
    pub has_text: bool,
}

impl Status {
    pub const NEW: Status = Status {
        state: State::Untranslated,
        locked: false,
        doubt: false,
        has_text: false,
    };
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Event {
    /// 机翻 / LLM / TM 填入。
    MachineFill,
    /// 从已有汉化文件导入。
    Import,
    /// 人工编辑。
    HumanEdit,
    Review,
    Finalize,
    SourceChanged,
    SourceRemoved,
    SourceRestored,
    MarkDoubt,
    ClearDoubt,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TransitionError {
    #[error("译文已被人工锁定，机器流程不能覆盖")]
    Locked,
    #[error("状态 {from:?} 不接受事件 {event:?}")]
    Invalid { from: State, event: Event },
}

pub fn apply(cur: Status, event: Event) -> Result<Status, TransitionError> {
    use State::*;
    let invalid = || TransitionError::Invalid {
        from: cur.state,
        event,
    };
    let mut next = cur;
    match event {
        Event::MachineFill => {
            if cur.locked {
                return Err(TransitionError::Locked);
            }
            match cur.state {
                Untranslated | Draft | NeedsReview => {
                    next.state = Draft;
                    next.has_text = true;
                }
                _ => return Err(invalid()),
            }
        }
        Event::Import => match cur.state {
            Untranslated | Draft | NeedsReview | Translated if !cur.locked => {
                next.state = Translated;
                next.has_text = true;
            }
            _ if cur.locked => return Err(TransitionError::Locked),
            _ => return Err(invalid()),
        },
        Event::HumanEdit => match cur.state {
            Obsolete => return Err(invalid()),
            _ => {
                next.state = Translated;
                next.locked = true;
                next.has_text = true;
            }
        },
        Event::Review => match cur.state {
            Draft | Translated if cur.has_text => next.state = Reviewed,
            _ => return Err(invalid()),
        },
        Event::Finalize => match cur.state {
            Reviewed => next.state = Final,
            _ => return Err(invalid()),
        },
        Event::SourceChanged => match cur.state {
            Untranslated => {}
            Obsolete => return Err(invalid()),
            _ => next.state = NeedsReview,
        },
        Event::SourceRemoved => next.state = Obsolete,
        Event::SourceRestored => match cur.state {
            Obsolete => {
                next.state = if cur.has_text {
                    NeedsReview
                } else {
                    Untranslated
                };
            }
            _ => return Err(invalid()),
        },
        Event::MarkDoubt => next.doubt = true,
        Event::ClearDoubt => next.doubt = false,
    }
    Ok(next)
}

impl Status {
    pub fn apply(self, event: Event) -> Result<Status, TransitionError> {
        apply(self, event)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn machine_then_review_then_final() {
        let s = Status::NEW.apply(Event::MachineFill).unwrap();
        assert_eq!(s.state, State::Draft);
        let s = s
            .apply(Event::Review)
            .unwrap()
            .apply(Event::Finalize)
            .unwrap();
        assert_eq!(s.state, State::Final);
    }

    #[test]
    fn machine_cannot_overwrite_human_or_reviewed() {
        let human = Status::NEW.apply(Event::HumanEdit).unwrap();
        assert_eq!(
            human.apply(Event::MachineFill),
            Err(TransitionError::Locked)
        );
        let changed = human.apply(Event::SourceChanged).unwrap();
        assert_eq!(changed.state, State::NeedsReview);
        assert!(changed.locked, "原文变化不解除人工锁");
        assert_eq!(
            changed.apply(Event::MachineFill),
            Err(TransitionError::Locked)
        );

        let imported = Status::NEW.apply(Event::Import).unwrap();
        let reviewed = imported.apply(Event::Review).unwrap();
        assert!(reviewed.apply(Event::MachineFill).is_err());
    }

    #[test]
    fn source_change_keeps_untranslated() {
        let s = Status::NEW.apply(Event::SourceChanged).unwrap();
        assert_eq!(s.state, State::Untranslated);
    }

    #[test]
    fn remove_and_restore() {
        let s = Status::NEW.apply(Event::Import).unwrap();
        let gone = s.apply(Event::SourceRemoved).unwrap();
        assert_eq!(gone.state, State::Obsolete);
        assert_eq!(
            gone.apply(Event::SourceRestored).unwrap().state,
            State::NeedsReview
        );
        let empty_gone = Status::NEW.apply(Event::SourceRemoved).unwrap();
        assert_eq!(
            empty_gone.apply(Event::SourceRestored).unwrap().state,
            State::Untranslated
        );
    }

    #[test]
    fn doubt_is_orthogonal() {
        let s = Status::NEW
            .apply(Event::Import)
            .unwrap()
            .apply(Event::MarkDoubt)
            .unwrap();
        assert!(s.doubt);
        assert_eq!(s.state, State::Translated);
    }

    #[test]
    fn state_str_roundtrip() {
        for st in State::ALL {
            assert_eq!(State::parse(st.as_str()), Some(st));
        }
    }
}
