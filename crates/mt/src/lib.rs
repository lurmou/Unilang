//! 翻译引擎层（架构文档 §6）：占位符遮罩、引擎接口、机翻与大模型实现、配置与密钥。
//!
//! 本 crate 不碰数据库；配额账本与缓存在 `unilang-store`，调度在 `unilang-ops::translate`。

pub mod config;
pub mod engine;
pub mod engines;
pub mod llm;
pub mod mask;
pub mod quick;

pub use config::{Built, EngineConfig, EnginesConfig};
pub use engine::{Batch, Engine, EngineError, EngineKind, translate_with_retry};
pub use mask::{MaskError, MaskStyle, Masked, Masker};
