//! Unilang 内核的领域模型：文本单元、译文状态机、源文本指纹。
//!
//! 本 crate 不做 I/O，不依赖存储与格式，所有上层模式（工作室 / 个人）共用。

pub mod entities;
pub mod hash;
pub mod hub;
pub mod lang;
pub mod loose;
pub mod model;
pub mod state;

pub use hash::source_hash;
pub use hub::{HubEntry, HubKey, HubLookup, HubSourceTier, MemoryHub};
pub use model::{ModStatus, Origin, Signals, StateCounts};
pub use state::{Event, State, Status, TransitionError};
