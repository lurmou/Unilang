//! CLI 与后台服务共用的运行环境：数据目录、引擎配置、引擎选择。

use std::path::PathBuf;

use anyhow::{Context, Result};
use unilang_mt::config::Kind;
use unilang_mt::{Built, EnginesConfig};

use crate::translate::{LlmEngine, MtEngine};

/// 数据目录：`UNILANG_HOME` → 系统数据目录/Unilang。
pub fn data_dir() -> Result<PathBuf> {
    let dir = match std::env::var_os("UNILANG_HOME") {
        Some(d) => PathBuf::from(d),
        None => dirs::data_dir()
            .context("找不到系统数据目录，请设置 UNILANG_HOME")?
            .join("Unilang"),
    };
    std::fs::create_dir_all(&dir).with_context(|| format!("创建 {}", dir.display()))?;
    Ok(dir)
}

pub fn default_db() -> Result<PathBuf> {
    Ok(data_dir()?.join("unilang.db"))
}

pub fn default_engines() -> Result<PathBuf> {
    Ok(data_dir()?.join("engines.toml"))
}

pub fn backup_dir() -> Result<PathBuf> {
    Ok(data_dir()?.join("backups"))
}

pub fn load_engines(path: &std::path::Path) -> Result<EnginesConfig> {
    let text = std::fs::read_to_string(path).with_context(|| {
        format!(
            "读取引擎配置 {}（先运行 `unilang engine init`）",
            path.display()
        )
    })?;
    EnginesConfig::from_toml(&text)
        .map_err(|e| anyhow::anyhow!("引擎配置 {} 无效：{e}", path.display()))
}

/// 引擎选择：显式列出的机翻引擎、显式大模型、是否禁用大模型、是否禁用机翻。
#[derive(Debug, Clone, Default)]
pub struct Pick {
    pub mt: Option<Vec<String>>,
    pub llm: Option<String>,
    pub no_llm: bool,
    pub no_mt: bool,
}

/// 按选择与启用状态构建引擎。密钥缺失的机翻引擎跳过，原因写进返回的提示列表。
pub fn select_engines(
    cfg: &EnginesConfig,
    pick: &Pick,
) -> Result<(Vec<MtEngine>, Option<LlmEngine>, Vec<String>)> {
    let mut notes = Vec::new();
    let mt_ids: Vec<String> = if pick.no_mt {
        Vec::new()
    } else {
        pick.mt.clone().unwrap_or_else(|| {
            cfg.engines
                .iter()
                .filter(|e| e.enabled && e.kind != Kind::Openai)
                .map(|e| e.id.clone())
                .collect()
        })
    };
    let mut mt = Vec::new();
    for id in &mt_ids {
        let c = cfg
            .get(id)
            .with_context(|| format!("配置里没有引擎 `{id}`"))?;
        match c.build() {
            Ok(Built::Mt(e)) => mt.push(MtEngine {
                config: c.clone(),
                engine: e,
            }),
            Ok(Built::Llm(_)) => anyhow::bail!("`{id}` 是大模型，请作为精修引擎指定"),
            Err(e) => notes.push(format!("跳过 {id}：{e}")),
        }
    }
    let llm_id = if pick.no_llm {
        None
    } else {
        pick.llm.clone().or_else(|| {
            cfg.engines
                .iter()
                .find(|e| e.enabled && e.kind == Kind::Openai)
                .map(|e| e.id.clone())
        })
    };
    let llm = match llm_id {
        Some(id) => {
            let c = cfg
                .get(&id)
                .with_context(|| format!("配置里没有引擎 `{id}`"))?;
            match c.build()? {
                Built::Llm(e) => Some(LlmEngine {
                    config: c.clone(),
                    engine: e,
                }),
                Built::Mt(_) => anyhow::bail!("`{id}` 不是大模型"),
            }
        }
        None => None,
    };
    Ok((mt, llm, notes))
}
