//! CLI 与后台服务共用的运行环境：数据目录、引擎配置、引擎选择。

use std::path::PathBuf;

use anyhow::{Context, Result};
use unilang_mt::config::Kind;
use unilang_mt::{Built, EngineConfig, EnginesConfig};

use crate::translate::{LlmEngine, MtEngine};

/// 数据目录：`UNILANG_DATA_DIR` → `UNILANG_HOME` → 系统数据目录/Unilang。
pub fn data_dir() -> Result<PathBuf> {
    resolve_data_dir(None)
}

/// 解析数据目录：显式参数 → `UNILANG_DATA_DIR` → `UNILANG_HOME` → 系统数据目录/Unilang。
pub fn resolve_data_dir(explicit: Option<PathBuf>) -> Result<PathBuf> {
    let dir = match explicit
        .or_else(|| {
            std::env::var_os("UNILANG_DATA_DIR")
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
        })
        .or_else(|| {
            std::env::var_os("UNILANG_HOME")
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
        }) {
        Some(d) => d,
        None => dirs::data_dir()
            .context("找不到系统数据目录，请设置 UNILANG_DATA_DIR 或 UNILANG_HOME")?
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
    pub auth_header: Option<String>,
    pub thinking: Option<String>,
    pub system_prompt: Option<String>,
    pub min_interval_ms: Option<u64>,
    pub max_batch: Option<usize>,
    pub key: Option<String>,
    pub secret: Option<String>,
    /// 新建 OpenAI 兼容引擎时，复用已有引擎的密钥槽（同 URL + Key 快速添加第二个模型）。
    pub reuse_key_from: Option<String>,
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

/// 序列化并按读取口径校验一遍；校验不过不产生任何副作用。
fn validated_toml(cfg: &EnginesConfig) -> Result<String> {
    let text = cfg
        .to_toml()
        .map_err(|e| anyhow::anyhow!("生成配置失败：{e}"))?;
    EnginesConfig::from_toml(&text).map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(text)
}

/// 先校验再写：写临时文件后改名，写一半不会弄坏原配置。
pub fn save_engines(path: &std::path::Path, cfg: &EnginesConfig) -> Result<()> {
    let text = validated_toml(cfg)?;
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
            auth_header: None,
            thinking: None,
            system_prompt: None,
            min_interval_ms: None,
            max_batch: None,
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
        c.base_url = none_if_empty(&inp.base_url).map(|u| {
            if c.kind == Kind::Openai {
                unilang_mt::llm::normalize_base_url(&u)
            } else {
                u
            }
        });
    }
    if inp.json_mode.is_some() {
        c.json_mode = inp.json_mode;
    }
    if inp.auth_header.is_some() {
        c.auth_header = none_if_empty(&inp.auth_header);
    }
    if inp.thinking.is_some() {
        c.thinking = none_if_empty(&inp.thinking).filter(|t| t != "auto");
    }
    if inp.system_prompt.is_some() {
        c.system_prompt = none_if_empty(&inp.system_prompt);
    }
    if let Some(ms) = inp.min_interval_ms {
        c.min_interval_ms = (ms > 0).then_some(ms);
    }
    if let Some(mb) = inp.max_batch {
        c.max_batch = (mb > 0).then_some(mb.clamp(1, 50));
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
    upsert_engine_with(path, inp, unilang_mt::config::store_secret)
}

fn upsert_engine_with(
    path: &std::path::Path,
    inp: &EngineInput,
    store: impl Fn(&str, &str) -> std::result::Result<(), unilang_mt::EngineError>,
) -> Result<EngineConfig> {
    let cfg = load_engines_or_empty(path)?;
    let pos = cfg.engines.iter().position(|e| e.id == inp.id);
    let mut c = merge_engine(pos.map(|i| &cfg.engines[i]), inp)?;
    if c.kind == Kind::Openai
        && c.key.is_none()
        && let Some(src_id) = none_if_empty(&inp.reuse_key_from)
        && let Some(src) = cfg.get(&src_id)
    {
        c.key = src.key.clone();
    }
    // 先组装并校验候选配置，再写钥匙串：校验失败时密钥与原配置都不动，
    // 不能让一次被拒绝的保存先把旧密钥覆盖掉。
    let mut candidate = cfg;
    match pos {
        Some(i) => candidate.engines[i] = c.clone(),
        None => candidate.engines.push(c.clone()),
    }
    validated_toml(&candidate)?;
    for s in [c.key.as_mut(), c.secret.as_mut()].into_iter().flatten() {
        if let (Some(v), Some(name)) = (s.value.take(), s.keyring.as_ref()) {
            store(name, &v)?;
        }
    }
    save_engines(path, &candidate)?;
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
    cfg.engines
        .sort_by_key(|e| ids.iter().position(|i| *i == e.id).unwrap_or(usize::MAX));
    save_engines(path, &cfg)
}

/// 「试一句」返回结果：译文、耗时（毫秒）、占位符校验结果与自动归一化后的地址。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TestResult {
    pub text: String,
    pub ms: u128,
    pub placeholders_checked: usize,
    pub placeholders_ok: bool,
    pub placeholder_warning: Option<String>,
    pub resolved_base_url: Option<String>,
}

/// 「试一句」：用给定配置翻译一句（自动遮罩并校验 `{0}` / `<color>` 等 Mod 占位符），返回 [`TestResult`]。
pub fn test_engine(
    c: &EngineConfig,
    text: &str,
    target_lang: &str,
) -> std::result::Result<TestResult, unilang_mt::EngineError> {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| unilang_mt::EngineError::Config(e.to_string()))?;

    // OpenAI 兼容引擎在缺失 `/v1` 返回 404 时自动试探 `/v1`
    let mut cfg = c.clone();
    let mut resolved_base_url: Option<String> = None;
    let candidates: Vec<Option<String>> = if cfg.kind == Kind::Openai {
        let raw = cfg.base_url.as_deref().unwrap_or("");
        let cands = unilang_mt::llm::base_url_candidates(raw);
        if cands.is_empty() {
            vec![cfg.base_url.clone()]
        } else {
            cands.into_iter().map(Some).collect()
        }
    } else {
        vec![cfg.base_url.clone()]
    };

    let masker = unilang_mt::Masker::default_mod_placeholders();
    let mut last_err: Option<unilang_mt::EngineError> = None;

    for (idx, cand) in candidates.iter().enumerate() {
        if cfg.kind == Kind::Openai {
            cfg.base_url = cand.clone();
        }
        let built = cfg.build()?;
        let engine = built.engine();
        let style = engine.mask_style();
        let masked = masker.mask(text, style);
        let batch = unilang_mt::Batch {
            texts: vec![masked.text.clone()],
            source_lang: "en".into(),
            target_lang: unilang_core::lang::canonical(target_lang),
        };
        let t0 = std::time::Instant::now();
        match rt.block_on(unilang_mt::translate_with_retry(engine.as_ref(), &batch, 1)) {
            Ok(out) => {
                let ms = t0.elapsed().as_millis();
                if cfg.kind == Kind::Openai
                    && let Some(used) = cand
                    && c.base_url.as_deref().map(str::trim) != Some(used.as_str())
                {
                    resolved_base_url = Some(used.clone());
                }
                let placeholders_checked = masked.spans.len();
                if placeholders_checked == 0 {
                    let shown = match style {
                        unilang_mt::MaskStyle::XmlTag => unilang_mt::mask::html_unescape(&out[0]),
                        unilang_mt::MaskStyle::Brackets => out[0].clone(),
                    };
                    return Ok(TestResult {
                        text: shown,
                        ms,
                        placeholders_checked: 0,
                        placeholders_ok: true,
                        placeholder_warning: None,
                        resolved_base_url,
                    });
                }
                match unilang_mt::Masker::unmask(&out[0], &masked, style) {
                    Ok(restored) => {
                        return Ok(TestResult {
                            text: restored,
                            ms,
                            placeholders_checked,
                            placeholders_ok: true,
                            placeholder_warning: None,
                            resolved_base_url,
                        });
                    }
                    Err(me) => {
                        let shown = match style {
                            unilang_mt::MaskStyle::XmlTag => {
                                unilang_mt::mask::html_unescape(&out[0])
                            }
                            unilang_mt::MaskStyle::Brackets => out[0].clone(),
                        };
                        return Ok(TestResult {
                            text: shown,
                            ms,
                            placeholders_checked,
                            placeholders_ok: false,
                            placeholder_warning: Some(me.to_string()),
                            resolved_base_url,
                        });
                    }
                }
            }
            Err(e) => {
                let is_404 = matches!(e, unilang_mt::EngineError::Client { status: 404, .. });
                if cfg.kind == Kind::Openai && is_404 && idx + 1 < candidates.len() {
                    last_err = Some(e);
                    continue;
                }
                return Err(e);
            }
        }
    }
    Err(last_err.unwrap_or_else(|| unilang_mt::EngineError::Network("试翻失败".into())))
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

        assert!(
            merge_engine(None, &inp("x y", Some(Kind::Deepl))).is_err(),
            "名称不合法"
        );
        assert!(merge_engine(None, &inp("x", None)).is_err(), "新引擎要类型");
        let mut bad = inp("bad", Some(Kind::Openai));
        bad.model = Some("m".into());
        assert!(upsert_engine(&p, &bad).is_err(), "大模型缺地址");
        assert!(delete_engine(&p, "ollama").unwrap());
        assert!(!delete_engine(&p, "ollama").unwrap());
    }

    #[test]
    fn invalid_upsert_touches_neither_keyring_nor_config() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("engines.toml");
        let mut o = inp("ollama", Some(Kind::Openai));
        o.base_url = Some("http://127.0.0.1:11434/v1".into());
        o.model = Some("qwen2.5:7b".into());
        upsert_engine(&p, &o).unwrap();
        let before = std::fs::read_to_string(&p).unwrap();

        let stored = std::cell::RefCell::new(Vec::new());
        let record = |name: &str, value: &str| {
            stored.borrow_mut().push((name.to_owned(), value.to_owned()));
            Ok(())
        };

        // 新建大模型缺地址、却带了新密钥：保存被拒绝，密钥不得先被覆盖。
        let mut bad = inp("bad", Some(Kind::Openai));
        bad.model = Some("m".into());
        bad.key = Some("new-key".into());
        assert!(upsert_engine_with(&p, &bad, record).is_err());
        // 编辑已有引擎时清掉地址、同时换密钥：同样不得先动钥匙串。
        let mut clear = inp("ollama", None);
        clear.base_url = Some(String::new());
        clear.key = Some("new-key".into());
        assert!(upsert_engine_with(&p, &clear, record).is_err());
        assert!(stored.borrow().is_empty(), "校验失败时不写钥匙串");
        assert_eq!(std::fs::read_to_string(&p).unwrap(), before, "原配置不变");

        // 健康形态：配置有效时密钥照常存入钥匙串槽，文件里不出现明文。
        let mut good = inp("good", Some(Kind::Openai));
        good.base_url = Some("https://example.com/v1".into());
        good.model = Some("m".into());
        good.key = Some(" new-key ".into());
        upsert_engine_with(&p, &good, record).unwrap();
        assert_eq!(
            stored.borrow().as_slice(),
            [("good".to_owned(), "new-key".to_owned())]
        );
        let saved = std::fs::read_to_string(&p).unwrap();
        assert!(!saved.contains("new-key"), "密钥不进文件");
        assert!(load_engines(&p).unwrap().get("good").is_some());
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
