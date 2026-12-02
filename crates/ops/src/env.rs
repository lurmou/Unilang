//! CLI 与后台服务共用的运行环境：数据目录、引擎配置、引擎选择。

use std::path::PathBuf;

use anyhow::{Context, Result};
use unilang_mt::config::Kind;
use unilang_mt::{Built, EngineConfig, EnginesConfig};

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
) -> Result<(Vec<MtEngine>, Vec<LlmEngine>, Vec<String>)> {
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
    // 大模型：点名时只用那一个；否则按配置顺序取全部启用的，前一个出错或用完就换下一个。
    let explicit = pick.llm.is_some();
    let llm_ids: Vec<String> = if pick.no_llm {
        Vec::new()
    } else {
        match &pick.llm {
            Some(id) => vec![id.clone()],
            None => cfg
                .engines
                .iter()
                .filter(|e| e.enabled && e.kind == Kind::Openai)
                .map(|e| e.id.clone())
                .collect(),
        }
    };
    let mut llm = Vec::new();
    for id in &llm_ids {
        let c = cfg
            .get(id)
            .with_context(|| format!("配置里没有引擎 `{id}`"))?;
        match c.build() {
            Ok(Built::Llm(e)) => llm.push(LlmEngine {
                config: c.clone(),
                engine: e,
            }),
            Ok(Built::Mt(_)) => anyhow::bail!("`{id}` 不是大模型"),
            Err(e) if explicit => return Err(e.into()),
            Err(e) => notes.push(format!("跳过 {id}：{e}")),
        }
    }
    Ok((mt, llm, notes))
}

// ───────────────────────────── 界面里管理引擎 ─────────────────────────────

/// 界面提交的一个引擎。`key` / `secret` 为空表示不改已保存的密钥。
#[derive(Debug, Clone, Default)]
pub struct EngineInput {
    pub id: String,
    pub kind: Option<Kind>,
    pub enabled: Option<bool>,
    /// `Some(None)` 表示清掉上限（不限）。
    pub monthly_chars: Option<Option<u64>>,
    pub region: Option<String>,
    pub model: Option<String>,
    pub base_url: Option<String>,
    pub json_mode: Option<bool>,
    pub key: Option<String>,
    pub secret: Option<String>,
}

fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 40
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

fn none_if_empty(s: &Option<String>) -> Option<String> {
    s.as_ref()
        .map(|v| v.trim().to_owned())
        .filter(|v| !v.is_empty())
}

/// 读配置；文件不存在时当作空配置。
pub fn load_engines_or_empty(path: &std::path::Path) -> Result<EnginesConfig> {
    if path.exists() {
        load_engines(path)
    } else {
        Ok(EnginesConfig::default())
    }
}

/// 先校验再写：写临时文件后改名，写一半不会弄坏原配置。
pub fn save_engines(path: &std::path::Path, cfg: &EnginesConfig) -> Result<()> {
    let text = cfg.to_toml().map_err(|e| anyhow::anyhow!("生成配置失败：{e}"))?;
    EnginesConfig::from_toml(&text).map_err(|e| anyhow::anyhow!("{e}"))?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).with_context(|| format!("创建 {}", dir.display()))?;
    }
    let tmp = path.with_extension("toml.tmp");
    std::fs::write(&tmp, text).with_context(|| format!("写入 {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("替换 {}", path.display()))?;
    Ok(())
}

/// 把界面的修改合并进一个引擎配置（不写盘、不存密钥）。新引擎必须给出类型。
/// 填了新密钥时放进 `value`，供「试一句」使用；保存时由 [`upsert_engine`] 存进钥匙串。
pub fn merge_engine(existing: Option<&EngineConfig>, inp: &EngineInput) -> Result<EngineConfig> {
    if !valid_id(&inp.id) {
        anyhow::bail!("名称只能用字母、数字、- 和 _（最多 40 个）");
    }
    let mut c = match existing {
        Some(e) => e.clone(),
        None => unilang_mt::EngineConfig {
            id: inp.id.clone(),
            kind: inp.kind.context("新引擎要选类型")?,
            enabled: true,
            monthly_chars: None,
            key: None,
            secret: None,
            base_url: None,
            region: None,
            model: None,
            temperature: None,
            json_mode: None,
        },
    };
    if let Some(k) = inp.kind
        && existing.is_some_and(|e| e.kind != k)
    {
        anyhow::bail!("不能改已有引擎的类型；删掉重新添加");
    }
    if let Some(v) = inp.enabled {
        c.enabled = v;
    }
    if let Some(v) = inp.monthly_chars {
        c.monthly_chars = v;
    }
    if inp.region.is_some() {
        c.region = none_if_empty(&inp.region);
    }
    if inp.model.is_some() {
        c.model = none_if_empty(&inp.model);
    }
    if inp.base_url.is_some() {
        c.base_url = none_if_empty(&inp.base_url);
    }
    if inp.json_mode.is_some() {
        c.json_mode = inp.json_mode;
    }
    let slot = |cur: &Option<unilang_mt::config::Secret>, new: &Option<String>, name: String| {
        let mut s = cur.clone().unwrap_or_default();
        if s.keyring.is_none() {
            s.keyring = Some(name);
        }
        if let Some(v) = none_if_empty(new) {
            s.value = Some(v);
        }
        (s.keyring.is_some() || s.env.is_some()).then_some(s)
    };
    // 大模型（本地 Ollama 等）可以没有密钥：没填过、也没给新值时不建密钥槽。
    if !(c.kind == Kind::Openai && c.key.is_none() && none_if_empty(&inp.key).is_none()) {
        c.key = slot(&c.key, &inp.key, c.id.clone());
    }
    if matches!(c.kind, Kind::Tencent | Kind::Baidu) {
        c.secret = slot(&c.secret, &inp.secret, format!("{}-secret", c.id));
    }
    Ok(c)
}

/// 新增或修改一个引擎，存好密钥后写回配置。返回保存后的配置。
pub fn upsert_engine(path: &std::path::Path, inp: &EngineInput) -> Result<EngineConfig> {
    let mut cfg = load_engines_or_empty(path)?;
    let pos = cfg.engines.iter().position(|e| e.id == inp.id);
    let mut c = merge_engine(pos.map(|i| &cfg.engines[i]), inp)?;
    for s in [c.key.as_mut(), c.secret.as_mut()].into_iter().flatten() {
        if let (Some(v), Some(name)) = (s.value.take(), s.keyring.as_ref()) {
            unilang_mt::config::store_secret(name, &v)?;
        }
    }
    match pos {
        Some(i) => cfg.engines[i] = c.clone(),
        None => cfg.engines.push(c.clone()),
    }
    save_engines(path, &cfg)?;
    Ok(c)
}

/// 删除引擎（钥匙串里的密钥保留，重新添加同名引擎可直接用）。
pub fn delete_engine(path: &std::path::Path, id: &str) -> Result<bool> {
    let mut cfg = load_engines_or_empty(path)?;
    let n = cfg.engines.len();
    cfg.engines.retain(|e| e.id != id);
    if cfg.engines.len() == n {
        return Ok(false);
    }
    save_engines(path, &cfg)?;
    Ok(true)
}

/// 按给定顺序重排；没列出的放在后面、保持原顺序。
pub fn reorder_engines(path: &std::path::Path, ids: &[String]) -> Result<()> {
    let mut cfg = load_engines_or_empty(path)?;
    cfg.engines.sort_by_key(|e| {
        ids.iter()
            .position(|i| *i == e.id)
            .unwrap_or(usize::MAX)
    });
    save_engines(path, &cfg)
}

/// 「试一句」：用给定配置翻译一句，返回（译文，毫秒）。
pub fn test_engine(
    c: &EngineConfig,
    text: &str,
    target_lang: &str,
) -> std::result::Result<(String, u128), unilang_mt::EngineError> {
    let built = c.build()?;
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| unilang_mt::EngineError::Config(e.to_string()))?;
    let engine = built.engine();
    let batch = unilang_mt::Batch {
        texts: vec![text.to_owned()],
        source_lang: "en".into(),
        target_lang: unilang_core::lang::canonical(target_lang),
    };
    let t0 = std::time::Instant::now();
    let out = rt.block_on(unilang_mt::translate_with_retry(engine.as_ref(), &batch, 1))?;
    let shown = match engine.mask_style() {
        unilang_mt::MaskStyle::XmlTag => unilang_mt::mask::html_unescape(&out[0]),
        unilang_mt::MaskStyle::Brackets => out[0].clone(),
    };
    Ok((shown, t0.elapsed().as_millis()))
}

#[cfg(test)]
mod engine_tests {
    use super::*;

    fn inp(id: &str, kind: Option<Kind>) -> EngineInput {
        EngineInput {
            id: id.into(),
            kind,
            ..Default::default()
        }
    }

    #[test]
    fn upsert_reorder_delete_without_secrets() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("engines.toml");
        // 本地大模型不需要密钥：不碰钥匙串。
        let mut o = inp("ollama", Some(Kind::Openai));
        o.base_url = Some("http://127.0.0.1:11434/v1".into());
        o.model = Some("qwen2.5:7b".into());
        upsert_engine(&p, &o).unwrap();
        let mut o2 = inp("ollama2", Some(Kind::Openai));
        o2.base_url = o.base_url.clone();
        o2.model = Some("m".into());
        o2.monthly_chars = Some(Some(1000));
        upsert_engine(&p, &o2).unwrap();
        let c = load_engines(&p).unwrap();
        assert_eq!(c.engines.len(), 2);
        assert!(c.engines[0].key.is_none());
        assert_eq!(c.engines[1].monthly_chars, Some(1000));

        reorder_engines(&p, &["ollama2".into()]).unwrap();
        let c = load_engines(&p).unwrap();
        assert_eq!(c.engines[0].id, "ollama2");

        let mut off = inp("ollama", None);
        off.enabled = Some(false);
        off.monthly_chars = Some(None);
        upsert_engine(&p, &off).unwrap();
        assert!(!load_engines(&p).unwrap().get("ollama").unwrap().enabled);

        assert!(merge_engine(None, &inp("x y", Some(Kind::Deepl))).is_err(), "名称不合法");
        assert!(merge_engine(None, &inp("x", None)).is_err(), "新引擎要类型");
        let mut bad = inp("bad", Some(Kind::Openai));
        bad.model = Some("m".into());
        assert!(upsert_engine(&p, &bad).is_err(), "大模型缺地址");
        assert!(delete_engine(&p, "ollama").unwrap());
        assert!(!delete_engine(&p, "ollama").unwrap());
    }

    #[test]
    fn merge_puts_new_key_in_memory_only() {
        let mut i = inp("deepl", Some(Kind::Deepl));
        i.key = Some(" abc:fx ".into());
        let c = merge_engine(None, &i).unwrap();
        let k = c.key.as_ref().unwrap();
        assert_eq!(
            (k.keyring.as_deref(), k.value.as_deref()),
            (Some("deepl"), Some("abc:fx"))
        );
        let file = EnginesConfig { engines: vec![c] }.to_toml().unwrap();
        assert!(!file.contains("abc"), "密钥不进文件");
    }
}
