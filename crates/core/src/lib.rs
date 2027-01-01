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
pub use hub::{
    HUB_PACK_VERSION, HubEntry, HubKey, HubLookup, HubPack, HubPackEntry, HubSourceTier, MemoryHub,
    compute_source_hash, hub_pack_rel_path,
};
pub use model::{ModStatus, Origin, Signals, StateCounts};
pub use state::{Event, State, Status, TransitionError};
