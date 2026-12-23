//! OpenAI 兼容的大模型引擎（架构文档 §6 T2）。
//!
//! 一个实现覆盖：OpenAI、DeepSeek、Gemini（OpenAI 兼容端点）、OpenRouter、硅基流动、Groq、
//! 本地 Ollama / llama.cpp server。请求强制 JSON 输出，按 id 对回每一条。

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::engine::{Batch, Engine, EngineError, EngineKind, classify};
use crate::mask::MaskStyle;

/// 归一化 OpenAI 兼容的 Base URL：去首尾空白、去末尾 `/`，并剥离误粘贴的 `/chat/completions`、`/models` 等后缀。
pub fn normalize_base_url(raw: &str) -> String {
    let mut s = raw.trim().trim_end_matches('/').to_owned();
    let suffixes = [
        "/chat/completions",
        "/completions",
        "/models",
        "/embeddings",
    ];
    loop {
        let lower = s.to_ascii_lowercase();
        let mut stripped = false;
        for suf in suffixes {
            if lower.ends_with(suf) {
                let new_len = s.len() - suf.len();
                s.truncate(new_len);
                while s.ends_with('/') {
                    s.pop();
                }
                stripped = true;
                break;
            }
        }
        if !stripped {
            break;
        }
    }
    s
}

/// 判断地址是否为本机或局域网服务（Key 选填）。
///
/// 按主机语义判定，不按字符串前缀：`192.168.evil.com` 这类公网域名只是
/// 长得像私网地址，不能算本地；反过来 `127.0.0.2`（整个 127/8 都是回环）、
/// IPv6 唯一本地/链路本地、带 userinfo 的私网地址都是本地服务。
pub fn is_local_base_url(url: &str) -> bool {
    let trimmed = url.trim().to_ascii_lowercase();
    let rest = trimmed
        .strip_prefix("http://")
        .or_else(|| trimmed.strip_prefix("https://"))
        .unwrap_or(&trimmed);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    // userinfo（user:pass@）不是主机的一部分，取最后一个 @ 之后。
    let host_port = authority.rsplit('@').next().unwrap_or("");
    let host = if let Some(h) = host_port.strip_prefix('[') {
        h.split(']').next().unwrap_or("")
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    let host = host.trim_end_matches('.');
    if host == "localhost" || host.ends_with(".localhost") {
        return true;
    }
    match host.parse::<std::net::IpAddr>() {
        Ok(std::net::IpAddr::V4(v4)) => {
            v4.is_loopback() || v4.is_private() || v4.is_link_local() || v4.is_unspecified()
        }
        Ok(std::net::IpAddr::V6(v6)) => {
            v6.is_loopback()
                || v6.is_unique_local()
                || v6.is_unicast_link_local()
                || v6.is_unspecified()
                || v6.to_ipv4_mapped().is_some_and(|v4| {
                    v4.is_loopback() || v4.is_private() || v4.is_link_local()
                })
        }
        Err(_) => false,
    }
}

/// 判断 URL 路径部分是否已包含版本段或 `/openai`。
fn has_version_segment(norm: &str) -> bool {
    let lower = norm.to_ascii_lowercase();
    let after_scheme = lower.split_once("://").map(|(_, r)| r).unwrap_or(&lower);
    let Some((_, path)) = after_scheme.split_once('/') else {
        return false;
    };
    if path.is_empty() {
        return false;
    }
    let last = path.rsplit('/').next().unwrap_or("");
    if last == "openai" {
        return true;
    }
    if let Some(rest) = last.strip_prefix('v') {
        return rest.chars().next().is_some_and(|c| c.is_ascii_digit());
    }
    false
}

fn has_empty_path(norm: &str) -> bool {
    let after_scheme = norm.split_once("://").map(|(_, r)| r).unwrap_or(norm);
    !after_scheme.contains('/')
}

/// 生成用于试探的候选 Base URL 列表（处理缺失 `/v1` 的情况）。
pub fn base_url_candidates(raw: &str) -> Vec<String> {
    let norm = normalize_base_url(raw);
    if norm.is_empty() {
        return Vec::new();
    }
    if has_version_segment(&norm) {
        return vec![norm];
    }
    let with_v1 = format!("{norm}/v1");
    if has_empty_path(&norm) {
        vec![with_v1, norm]
    } else {
        vec![norm, with_v1]
    }
}

/// 过滤非对话模型（Embedding、Rerank、TTS/ASR 语音、生图/生视频、审核、旧版补全等）。
pub fn is_non_chat_model(id: &str) -> bool {
    let low = id.to_ascii_lowercase();
    const PATTERNS: &[&str] = &[
        "embed",
        "bge-",
        "e5-",
        "gte-",
        "rerank",
        "whisper",
        "tts",
        "sensevoice",
        "funasr",
        "cosyvoice",
        "fish-speech",
        "paraformer",
        "transcribe",
        "speech",
        "audio",
        "dall-e",
        "dalle",
        "flux",
        "stable-diffusion",
        "sdxl",
        "sd3",
        "kolors",
        "midjourney",
        "imagen",
        "sora",
        "cogview",
        "wanx",
        "kling",
        "vidu",
        "seedream",
        "recraft",
        "ideogram",
        "moderation",
        "llama-guard",
        "shieldgemma",
        "deepseek-ocr",
        "got-ocr",
        "davinci-002",
        "babbage-002",
        "gpt-3.5-turbo-instruct",
    ];
    PATTERNS.iter().any(|p| low.contains(p))
}

/// 判断是否为推理/思考模型（用于界面标签提示）。
pub fn is_reasoning_model(id: &str) -> bool {
    let low = id.to_ascii_lowercase();
    if low.contains("reasoner")
        || low.contains("reasoning")
        || low.contains("thinking")
        || low.contains("qwq")
        || low.contains("qvq")
        || low.contains("glm-z1")
        || low.contains("hunyuan-t1")
    {
        return true;
    }
    // 匹配按 `/`、`-`、`_`、`:` 分隔的独立词段（避免误命中 `v1`、`ocr1` 等）。
    let tokens: Vec<&str> = low
        .split(['/', '-', '_', ':'])
        .filter(|t| !t.is_empty())
        .collect();
    tokens
        .iter()
        .any(|t| matches!(*t, "r1" | "o1" | "o3" | "o4"))
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelInfo {
    pub id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owned_by: Option<String>,
    pub reasoning: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeModelsResult {
    pub resolved_base_url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub normalized_from: Option<String>,
    pub models: Vec<ModelInfo>,
    pub total_raw: usize,
    pub filtered_out: usize,
    /// `/models` 被禁用或不支持时为 true，前端优雅降级为手动输入。
    pub degraded: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub warning: Option<String>,
}

/// 本机 Ollama (11434) 与 LM Studio (1234) 运行状态及已装模型数。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalServicesStatus {
    pub ollama: bool,
    pub ollama_models: Option<usize>,
    pub lmstudio: bool,
    pub lmstudio_models: Option<usize>,
}

fn local_port_open(port: u16) -> bool {
    std::net::TcpStream::connect_timeout(
        &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
        Duration::from_millis(250),
    )
    .is_ok()
}

fn shared_llm_client() -> reqwest::Client {
    static SHARED: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    SHARED
        .get_or_init(|| {
            reqwest::Client::builder()
                .timeout(Duration::from_secs(180))
                .build()
                .expect("HTTP 客户端构建失败")
        })
        .clone()
}

fn shared_local_client() -> reqwest::Client {
    static SHARED: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    SHARED
        .get_or_init(|| {
            reqwest::Client::builder()
                .no_proxy()
                .timeout(Duration::from_millis(1200))
                .build()
                .expect("本机探测 HTTP 客户端构建失败")
        })
        .clone()
}

async fn count_local_models(url: &str, field: &str) -> Option<usize> {
    let resp = shared_local_client().get(url).send().await.ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let v: Value = resp.json().await.ok()?;
    v.get(field).and_then(Value::as_array).map(Vec::len)
}

/// 探测本机 Ollama (11434) 和 LM Studio (1234) 是否在线，在线时查询已装模型数量。
pub async fn detect_local_services() -> LocalServicesStatus {
    let (ollama, lmstudio) =
        tokio::task::spawn_blocking(|| (local_port_open(11434), local_port_open(1234)))
            .await
            .unwrap_or((false, false));

    let ollama_models = if ollama {
        match count_local_models("http://127.0.0.1:11434/api/tags", "models").await {
            Some(n) => Some(n),
            None => count_local_models("http://127.0.0.1:11434/v1/models", "data").await,
        }
    } else {
        None
    };

    let lmstudio_models = if lmstudio {
        count_local_models("http://127.0.0.1:1234/v1/models", "data").await
    } else {
        None
    };

    LocalServicesStatus {
        ollama,
        ollama_models,
        lmstudio,
        lmstudio_models,
    }
}

fn parse_models_payload(v: &Value) -> Option<Vec<(String, Option<String>)>> {
    // 标准 OpenAI: {"data": [{"id": "...", "owned_by": "..."}]}
    if let Some(arr) = v.get("data").and_then(|x| x.as_array()) {
        let mut out = Vec::new();
        for item in arr {
            if let Some(id) = item.as_str().filter(|s| !s.trim().is_empty()) {
                out.push((id.trim().to_owned(), None));
            } else if let Some(id) = item.get("id").and_then(|x| x.as_str())
                && !id.trim().is_empty()
            {
                let owned = item
                    .get("owned_by")
                    .and_then(|x| x.as_str())
                    .map(|s| s.to_owned());
                out.push((id.trim().to_owned(), owned));
            }
        }
        return Some(out);
    }
    // 部分代理直接返回数组
    if let Some(arr) = v.as_array() {
        let mut out = Vec::new();
        for item in arr {
            if let Some(id) = item.as_str().filter(|s| !s.trim().is_empty()) {
                out.push((id.trim().to_owned(), None));
            } else if let Some(id) = item.get("id").and_then(|x| x.as_str())
                && !id.trim().is_empty()
            {
                out.push((id.trim().to_owned(), None));
            }
        }
        return Some(out);
    }
    // 兼容 Ollama `/api/tags` 风格 {"models": [{"name": "..."}]}
    if let Some(arr) = v.get("models").and_then(|x| x.as_array()) {
        let mut out = Vec::new();
        for item in arr {
            if let Some(id) = item
                .get("id")
                .or_else(|| item.get("name"))
                .and_then(|x| x.as_str())
                && !id.trim().is_empty()
            {
                out.push((id.trim().to_owned(), None));
            }
        }
        return Some(out);
    }
    None
}

/// 给请求附加认证头：默认 `Authorization: Bearer <key>`；若指定自定义头名（如 `api-key` / `x-api-key`），则发送 `<header>: <key>`。
fn apply_auth(
    req: reqwest::RequestBuilder,
    key: Option<&str>,
    auth_header: Option<&str>,
) -> reqwest::RequestBuilder {
    let Some(k) = key.map(str::trim).filter(|k| !k.is_empty()) else {
        return req;
    };
    if let Some(h) = auth_header.map(str::trim).filter(|h| !h.is_empty())
        && !h.eq_ignore_ascii_case("bearer")
        && !h.eq_ignore_ascii_case("authorization")
    {
        return req.header(h, k);
    }
    req.bearer_auth(k)
}

/// 主动探测 `/models`：自动归一化 Base URL、缺失 `/v1` 自动试探、过滤非对话模型、标出推理模型。
/// 若服务商禁用 `/models`（403/404/405/501 或非 JSON），优雅降级返回 `degraded: true`。
pub async fn probe_models(
    base_url: &str,
    key: Option<&str>,
    auth_header: Option<&str>,
) -> Result<ProbeModelsResult, EngineError> {
    let raw_trimmed = base_url.trim();
    let candidates = base_url_candidates(raw_trimmed);
    if candidates.is_empty() {
        return Err(EngineError::Config("请先填写接口地址（Base URL）".into()));
    }
    let timeout_secs = if is_local_base_url(raw_trimmed) {
        30
    } else {
        15
    };
    let http = shared_llm_client();

    let mut last_degraded_reason: Option<String> = None;
    let mut last_err: Option<EngineError> = None;

    for cand in &candidates {
        let url = format!("{cand}/models");
        let req = apply_auth(
            http.get(&url).timeout(Duration::from_secs(timeout_secs)),
            key,
            auth_header,
        );
        let resp = match req.send().await {
            Ok(r) => r,
            Err(e) => {
                last_err = Some(EngineError::from(e));
                continue;
            }
        };
        let status = resp.status().as_u16();
        if resp.status().is_success() {
            let text = resp.text().await.unwrap_or_default();
            if let Ok(v) = serde_json::from_str::<Value>(&text)
                && let Some(raw_list) = parse_models_payload(&v)
            {
                let total_raw = raw_list.len();
                let mut seen = HashSet::new();
                let mut models = Vec::new();
                let mut filtered_out = 0;
                for (id, owned_by) in raw_list {
                    if !seen.insert(id.clone()) {
                        continue;
                    }
                    if is_non_chat_model(&id) {
                        filtered_out += 1;
                        continue;
                    }
                    let reasoning = is_reasoning_model(&id);
                    models.push(ModelInfo {
                        id,
                        owned_by,
                        reasoning,
                    });
                }
                models.sort_by(|a, b| a.id.cmp(&b.id));
                let normalized_from = (cand != raw_trimmed).then(|| raw_trimmed.to_owned());
                let (degraded, warning) = if models.is_empty() {
                    let msg = if filtered_out > 0 {
                        format!(
                            "接口返回了 {filtered_out} 个模型但均被识别为非对话模型，请直接手动输入模型名后点「测活」"
                        )
                    } else {
                        "接口返回的模型列表为空，请直接手动输入模型名后点「测活」验证".into()
                    };
                    (true, Some(msg))
                } else {
                    (false, None)
                };
                return Ok(ProbeModelsResult {
                    resolved_base_url: cand.clone(),
                    normalized_from,
                    models,
                    total_raw,
                    filtered_out,
                    degraded,
                    warning,
                });
            }
            last_degraded_reason = Some("接口未返回标准模型列表，已自动降级为手动输入".into());
            continue;
        }
        match status {
            401 => {
                let err = classify(resp, &[402]).await;
                return Err(err);
            }
            402 => {
                let err = classify(resp, &[402]).await;
                return Err(err);
            }
            429 => {
                let err = classify(resp, &[402]).await;
                return Err(err);
            }
            400 | 403 | 404 | 405 | 501 => {
                last_degraded_reason = Some(format!(
                    "该服务商未开放 /models 列表（HTTP {status}），已自动降级，请直接手动输入模型名后点「测活」"
                ));
                continue;
            }
            _ => {
                last_err = Some(classify(resp, &[402]).await);
                continue;
            }
        }
    }

    if let Some(reason) = last_degraded_reason {
        let norm = normalize_base_url(raw_trimmed);
        let normalized_from = (norm != raw_trimmed).then(|| raw_trimmed.to_owned());
        return Ok(ProbeModelsResult {
            resolved_base_url: norm,
            normalized_from,
            models: Vec::new(),
            total_raw: 0,
            filtered_out: 0,
            degraded: true,
            warning: Some(reason),
        });
    }

    Err(last_err.unwrap_or_else(|| EngineError::Network("无法拉取模型列表".into())))
}

/// 单模型快速测活：发一条极短对话请求验证中转站真实权限与延迟（ms）。
/// 若原地址返回 404 且缺少 `/v1`，会自动试探 `/v1`。
pub async fn ping_model(
    base_url: &str,
    model: &str,
    key: Option<&str>,
    auth_header: Option<&str>,
) -> Result<(u64, String), EngineError> {
    let raw_trimmed = base_url.trim();
    let candidates = base_url_candidates(raw_trimmed);
    if candidates.is_empty() {
        return Err(EngineError::Config("请先填写接口地址（Base URL）".into()));
    }
    if model.trim().is_empty() {
        return Err(EngineError::Config("请先填写或选择模型名".into()));
    }
    let timeout_secs = if is_local_base_url(raw_trimmed) {
        30
    } else {
        20
    };
    let http = shared_llm_client();

    let mut last_err: Option<EngineError> = None;
    for (idx, cand) in candidates.iter().enumerate() {
        let url = format!("{cand}/chat/completions");
        let t0 = Instant::now();
        let body = json!({
            "model": model.trim(),
            "messages": [{"role": "user", "content": "HP: {0}"}],
            "max_tokens": 16,
        });
        let req = apply_auth(
            http.post(&url)
                .timeout(Duration::from_secs(timeout_secs))
                .json(&body),
            key,
            auth_header,
        );
        let resp = match req.send().await {
            Ok(r) => r,
            Err(e) => {
                last_err = Some(EngineError::from(e));
                continue;
            }
        };
        if resp.status().is_success() {
            let ms = t0.elapsed().as_millis() as u64;
            let v: Value = resp.json().await?;
            if v["choices"].as_array().is_some_and(|a| !a.is_empty()) {
                return Ok((ms, cand.clone()));
            }
            return Err(EngineError::BadResponse("返回内容缺少 choices 字段".into()));
        }
        let status = resp.status().as_u16();
        let err = classify(resp, &[402]).await;
        // 部分新模型/推理模型（如 o1/o3/o4）拒绝 max_tokens：遇到 400 且提示 max_tokens 时自动回退为 max_completion_tokens。
        if status == 400
            && let EngineError::Client { ref body, .. } = err
            && (body.contains("max_tokens") || body.contains("max_completion_tokens"))
        {
            let retry_body = json!({
                "model": model.trim(),
                "messages": [{"role": "user", "content": "HP: {0}"}],
                "max_completion_tokens": 16,
            });
            let t1 = Instant::now();
            let r2 = apply_auth(http.post(&url).json(&retry_body), key, auth_header);
            let resp2 = r2.send().await?;
            if resp2.status().is_success() {
                let ms = t1.elapsed().as_millis() as u64;
                let v: Value = resp2.json().await?;
                if v["choices"].as_array().is_some_and(|a| !a.is_empty()) {
                    return Ok((ms, cand.clone()));
                }
                return Err(EngineError::BadResponse("返回内容缺少 choices 字段".into()));
            }
            return Err(classify(resp2, &[402]).await);
        }
        // 404 时继续尝试下一个候选（如补上 `/v1`）
        if status == 404 && idx + 1 < candidates.len() {
            last_err = Some(err);
            continue;
        }
        return Err(err);
    }
    Err(last_err.unwrap_or_else(|| EngineError::Network("测活失败".into())))
}

/// 提示词版本：改提示词时加一，让旧缓存失效。
pub const PROMPT_VERSION: u32 = 3;

/// 一条精修 / 翻译任务。文本里的占位符已遮罩成 `⟦n⟧`。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Item {
    pub id: String,
    pub source: String,
    /// 机翻候选（可为空：直接由模型翻译）。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub candidates: Vec<String>,
    /// 上一次输出没通过检查的原因（重试时给模型看）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
    /// 这条文本的 key，常能提示用途（如 `entityname.*` 是物品名）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// 同一文件里前后相邻的条目（只作参考，不翻译）。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub nearby: Vec<String>,
    /// 同游戏实体的关联条目（如物品描述/名称，由适配器显式声明；只作参考消除歧义，不翻译）。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub related: Vec<String>,
}

/// 整批共享的上下文。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Context {
    pub game: Option<String>,
    /// 游戏级官方背景说明（如从 Steam 商店拉取）。
    pub game_brief: Option<String>,
    pub mod_name: Option<String>,
    /// Mod 级背景与风格设定（用户编写或从 Steam 工坊拉取）。
    pub mod_brief: Option<String>,
    /// 本批命中的术语（原文 → 译文）。
    pub terms: Vec<(String, String)>,
    /// 本批命中术语的禁用译法（原文 → 禁止使用的译文列表）。
    pub forbidden_terms: Vec<(String, Vec<String>)>,
    /// 相似的已有译文（原文 → 译文）。
    pub examples: Vec<(String, String)>,
}

/// 大模型单次或累计请求的真实 Token 消耗。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TokenUsage {
    pub prompt: u64,
    pub completion: u64,
}

impl TokenUsage {
    pub fn add(&mut self, other: TokenUsage) {
        self.prompt += other.prompt;
        self.completion += other.completion;
    }

    pub fn total(self) -> u64 {
        self.prompt + self.completion
    }
}

pub struct OpenAiCompat {
    pub id: String,
    pub base_url: String,
    pub model: String,
    key: Option<String>,
    auth_header: Option<String>,
    thinking: Option<String>,
    custom_prompt: Option<String>,
    temperature: f32,
    json_mode: bool,
    http: reqwest::Client,
}

fn lang_name(tag: &str) -> &str {
    match tag {
        "zh-Hans" => "Simplified Chinese",
        "zh-Hant" => "Traditional Chinese",
        "en" => "English",
        "ja" => "Japanese",
        "ko" => "Korean",
        "ru" => "Russian",
        "es" => "Spanish",
        "fr" => "French",
        "de" => "German",
        "pt-BR" => "Brazilian Portuguese",
        "pt" => "Portuguese",
        "pl" => "Polish",
        "tr" => "Turkish",
        "it" => "Italian",
        "uk" => "Ukrainian",
        t => t,
    }
}

#[derive(Deserialize)]
struct Out {
    translations: Vec<OutItem>,
}

#[derive(Deserialize)]
struct OutItem {
    id: String,
    text: String,
}

/// 剥离推理模型（如 DeepSeek-R1 / Qwen3）输出的 `<think>...</think>` 思考过程，
/// 避免思考内容中夹杂的 `{...}` 干扰 JSON 提取。
fn strip_think(s: &str) -> String {
    let lower = s.to_ascii_lowercase();
    let mut out = String::with_capacity(s.len());
    let mut pos = 0;
    while let Some(rel) = lower[pos..].find("<think>") {
        let start = pos + rel;
        out.push_str(&s[pos..start]);
        let after_open = start + "<think>".len();
        if let Some(end_rel) = lower[after_open..].find("</think>") {
            pos = after_open + end_rel + "</think>".len();
        } else {
            // 未闭合的 <think>，丢弃其后内容
            return out;
        }
    }
    out.push_str(&s[pos..]);
    out
}

/// 上游 400 且错误信息点名了可选参数（思考控制 / `response_format`）时，
/// 把这些字段一并剥离以便重试一次；无关 400 不动请求体、返回 false。
/// 一并剥离而非只剥点名的那个：上游可能两个都不支持，只剥一个会在
/// 重试时再吃一个 400，而重试只有一次。
fn strip_unsupported_params(body: &mut Value, err_body: &str) -> bool {
    const OPTIONAL: [&str; 4] = [
        "chat_template_kwargs",
        "reasoning_effort",
        "enable_thinking",
        "response_format",
    ];
    if !OPTIONAL.iter().any(|k| err_body.contains(k)) {
        return false;
    }
    if let Some(obj) = body.as_object_mut() {
        obj.remove("chat_template_kwargs");
        obj.remove("reasoning_effort");
        obj.remove("response_format");
    }
    true
}

fn looks_like_refusal(s: &str) -> bool {
    let lower = s.to_lowercase();
    [
        "i cannot fulfill",
        "i cannot assist",
        "i can't assist",
        "i'm sorry, but i",
        "i apologize, but i cannot",
        "against my safety",
        "content policy",
        "抱歉，我无法",
        "我无法翻译",
        "无法协助翻译",
        "违反安全",
        "敏感内容",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

/// 当大模型回复中途截断时，从半截 JSON 中抢救已经完整闭合的 `{"id":...,"text":...}` 条目，
/// 让上层 `refine_adaptive` 只重发漏掉的部分而不再浪费前面已完成句子的 Token。
fn salvage_truncated_json(s: &str) -> Option<Out> {
    let start = s.find('[')?;
    let bytes = s.as_bytes();
    let mut i = start + 1;
    let mut items = Vec::new();
    while i < bytes.len() {
        while i < bytes.len() && bytes[i] != b'{' {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let obj_start = i;
        let mut depth = 0usize;
        let mut in_str = false;
        let mut esc = false;
        while i < bytes.len() {
            let b = bytes[i];
            if in_str {
                if esc {
                    esc = false;
                } else if b == b'\\' {
                    esc = true;
                } else if b == b'"' {
                    in_str = false;
                }
            } else {
                match b {
                    b'"' => in_str = true,
                    b'{' => depth += 1,
                    b'}' => {
                        depth = depth.saturating_sub(1);
                        if depth == 0 {
                            if let Ok(it) = serde_json::from_str::<OutItem>(&s[obj_start..=i]) {
                                items.push(it);
                            }
                            i += 1;
                            break;
                        }
                    }
                    _ => {}
                }
            }
            i += 1;
        }
    }
    if items.is_empty() {
        None
    } else {
        Some(Out {
            translations: items,
        })
    }
}

/// 从模型回复里取 JSON：先剥离 `<think>`，再整体解析，不行再取第一个 `{` 到最后一个 `}`，
/// 若被截断则抢救其中已经完整闭合的条目。
fn extract_json(s: &str) -> Option<Out> {
    let cleaned = strip_think(s);
    let trimmed = cleaned.trim();
    serde_json::from_str(trimmed)
        .ok()
        .or_else(|| {
            let (a, b) = (trimmed.find('{')?, trimmed.rfind('}')?);
            serde_json::from_str(&trimmed[a..=b]).ok()
        })
        .or_else(|| salvage_truncated_json(trimmed))
}

impl OpenAiCompat {
    pub fn new(id: &str, base_url: String, model: String, key: Option<String>) -> OpenAiCompat {
        OpenAiCompat {
            id: id.into(),
            base_url: normalize_base_url(&base_url),
            model,
            key,
            auth_header: None,
            thinking: None,
            custom_prompt: None,
            temperature: 0.2,
            json_mode: true,
            http: shared_llm_client(),
        }
    }

    pub fn with_auth_header(mut self, header: Option<String>) -> Self {
        self.auth_header = header
            .map(|h| h.trim().to_owned())
            .filter(|h| !h.is_empty());
        self
    }

    pub fn with_thinking(mut self, thinking: Option<String>) -> Self {
        self.thinking = thinking
            .map(|t| t.trim().to_ascii_lowercase())
            .filter(|t| !t.is_empty() && t != "auto");
        self
    }

    pub fn with_custom_prompt(mut self, prompt: Option<String>) -> Self {
        self.custom_prompt = prompt
            .map(|p| p.trim().to_owned())
            .filter(|p| !p.is_empty());
        self
    }

    pub fn with_json_mode(mut self, on: bool) -> Self {
        self.json_mode = on;
        self
    }

    pub fn with_temperature(mut self, t: f32) -> Self {
        self.temperature = t;
        self
    }

    /// 生成完整系统提示词（供真实请求与界面 Prompt 预览共用）。
    ///
    /// 仅包含跨批次稳定的静态部分（规则、自定义风格、游戏名与官方背景），
    /// 让 OpenAI / DeepSeek / Gemini 等网关的前缀缓存（Prompt Caching）跨批次 100% 命中；
    /// 随批次变化的 `mod_name`、`mod_brief`、`terms`、`examples` 放在 `build_user_payload`。
    pub fn default_system_prompt(
        source_lang: &str,
        target_lang: &str,
        ctx: &Context,
        custom_prompt: Option<&str>,
    ) -> String {
        let mut p = format!(
            "You are an expert game localization translator. Translate game mod strings from {} to {}.\n\
             Rules:\n\
             1. Keep code placeholders like ⟦0⟧ verbatim with the exact same count; reorder only to fit target grammar.\n\
             2. If user JSON includes `terms`, strictly follow those glossary translations and NEVER use any translation listed in `forbidden_terms`; if `examples` are given, match their style.\n\
             3. If `candidates` are provided, refine them for accuracy and naturalness; otherwise translate directly.\n\
             4. If `problem` is provided, fix that issue from the previous attempt.\n\
             5. Keep UI labels concise; use noun phrases without trailing periods for item/skill/faction names; preserve line breaks and leading/trailing spaces.\n\
             6. ONLY translate each item's `source` field. `mod`, `mod_brief`, `key`, `nearby`, and `related` are read-only metadata/context for disambiguation; NEVER translate them, copy them into `text`, or merge descriptions into names.\n\
             7. Return ONLY valid JSON: {{\"translations\":[{{\"id\":\"...\",\"text\":\"...\"}}]}} with exactly one entry per input id and no commentary.",
            lang_name(source_lang),
            lang_name(target_lang)
        );
        if let Some(custom) = custom_prompt.map(str::trim).filter(|s| !s.is_empty()) {
            p.push_str(&format!("\n\nStyle instructions:\n{custom}"));
        }
        if let Some(g) = &ctx.game {
            p.push_str(&format!("\nGame: {g}"));
        }
        if let Some(gb) = ctx
            .game_brief
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            p.push_str(&format!("\nGame overview: {gb}"));
        }
        p
    }

    /// 构造 user JSON 载荷：携带每批动态上下文（mod 名、本批命中术语、相似译例）与待译条目。
    pub fn build_user_payload(items: &[Item], ctx: &Context) -> Value {
        let mut obj = serde_json::Map::new();
        if let Some(m) = ctx
            .mod_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            obj.insert("mod".into(), json!(m));
        }
        if let Some(brief) = ctx
            .mod_brief
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            obj.insert("mod_brief".into(), json!(brief));
        }
        if !ctx.terms.is_empty() {
            obj.insert("terms".into(), json!(ctx.terms));
        }
        if !ctx.forbidden_terms.is_empty() {
            obj.insert("forbidden_terms".into(), json!(ctx.forbidden_terms));
        }
        if !ctx.examples.is_empty() {
            obj.insert("examples".into(), json!(ctx.examples));
        }
        obj.insert("items".into(), json!(items));
        Value::Object(obj)
    }

    /// 构造本次请求的 `(system_prompt, user_message)`，供调用和界面预览共用。
    pub fn build_prompt(
        &self,
        items: &[Item],
        source_lang: &str,
        target_lang: &str,
        ctx: &Context,
    ) -> (String, String) {
        let sys = Self::default_system_prompt(
            source_lang,
            target_lang,
            ctx,
            self.custom_prompt.as_deref(),
        );
        let user =
            serde_json::to_string(&Self::build_user_payload(items, ctx)).expect("序列化不会失败");
        (sys, user)
    }

    /// 精修 / 翻译一批，返回 `(id → 译文, TokenUsage)`。
    pub async fn refine_with_usage(
        &self,
        items: &[Item],
        source_lang: &str,
        target_lang: &str,
        ctx: &Context,
    ) -> Result<(HashMap<String, String>, TokenUsage), EngineError> {
        let (sys, user) = self.build_prompt(items, source_lang, target_lang, ctx);
        let mut body = json!({
            "model": self.model,
            "temperature": self.temperature,
            "messages": [
                {"role": "system", "content": sys},
                {"role": "user", "content": user},
            ],
        });
        if self.json_mode {
            body["response_format"] = json!({"type": "json_object"});
        }
        if let Some(th) = &self.thinking {
            match th.as_str() {
                "off" => {
                    body["chat_template_kwargs"] = json!({ "enable_thinking": false });
                }
                "low" | "medium" | "high" => {
                    body["reasoning_effort"] = json!(th);
                }
                _ => {}
            }
        }
        let url = format!("{}/chat/completions", self.base_url);
        let resp = apply_auth(
            self.http.post(&url).json(&body),
            self.key.as_deref(),
            self.auth_header.as_deref(),
        )
        .send()
        .await?;
        let resp = if !resp.status().is_success() {
            let status = resp.status().as_u16();
            let err = classify(resp, &[402]).await;
            // 若上游不支持思考控制 / response_format 参数导致 400，剥离后重试一次。
            if status == 400
                && let EngineError::Client { body: ref eb, .. } = err
                && strip_unsupported_params(&mut body, eb)
            {
                let retry = apply_auth(
                    self.http.post(&url).json(&body),
                    self.key.as_deref(),
                    self.auth_header.as_deref(),
                )
                .send()
                .await?;
                if !retry.status().is_success() {
                    return Err(classify(retry, &[402]).await);
                }
                retry
            } else {
                return Err(err);
            }
        } else {
            resp
        };
        let v: Value = resp.json().await?;
        let usage = TokenUsage {
            prompt: v["usage"]["prompt_tokens"]
                .as_u64()
                .or_else(|| v["usage"]["input_tokens"].as_u64())
                .unwrap_or(0),
            completion: v["usage"]["completion_tokens"]
                .as_u64()
                .or_else(|| v["usage"]["output_tokens"].as_u64())
                .unwrap_or(0),
        };
        let finish_reason = v["choices"][0]["finish_reason"].as_str().unwrap_or("");
        if matches!(finish_reason, "content_filter" | "safety") {
            return Err(EngineError::Refused(format!(
                "内容触发安全过滤（finish_reason={finish_reason}）"
            )));
        }
        if let Some(refusal) = v["choices"][0]["message"]["refusal"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
        {
            return Err(EngineError::Refused(refusal.chars().take(200).collect()));
        }
        let content = v["choices"][0]["message"]["content"]
            .as_str()
            .ok_or_else(|| EngineError::BadResponse("缺少 choices[0].message.content".into()))?;
        let out = extract_json(content).ok_or_else(|| {
            let preview: String = content.chars().take(200).collect();
            if looks_like_refusal(content) {
                EngineError::Refused(preview)
            } else {
                EngineError::BadResponse(format!("模型没有返回有效 JSON：{preview}"))
            }
        })?;
        Ok((
            out.translations
                .into_iter()
                .map(|t| (t.id, t.text))
                .collect(),
            usage,
        ))
    }

    /// 精修 / 翻译一批。返回 id → 译文；模型漏掉的 id 不在结果里，由调用方处理。
    pub async fn refine(
        &self,
        items: &[Item],
        source_lang: &str,
        target_lang: &str,
        ctx: &Context,
    ) -> Result<HashMap<String, String>, EngineError> {
        self.refine_with_usage(items, source_lang, target_lang, ctx)
            .await
            .map(|(m, _)| m)
    }

    /// 单条校对 AI 微助手：润色（polish）、换 3 种译法（alternatives）、解释原文语境与俚语（explain），支持用户自定义短指令。
    #[allow(clippy::too_many_arguments)]
    pub async fn assist(
        &self,
        mode: &str,
        source: &str,
        draft: &str,
        source_lang: &str,
        target_lang: &str,
        ctx: &Context,
        related: &[String],
        instruction: Option<&str>,
    ) -> Result<(AssistResult, TokenUsage), EngineError> {
        let task = match mode {
            "polish" => {
                "对「当前译文」进行润色，使其更符合游戏本地化表达；给出 1~2 个更自然的版本。"
            }
            "explain" => {
                "简明扼要地解释原文中的游戏语境、俚语、双关或难点（2~4 句话），再给出 1~2 个推荐译法。"
            }
            _ => "给出 3 种不同风格的候选译法（如：准确直译、地道自然、简洁干练），供校对挑选。",
        };
        let mut sys = format!(
            "你是资深游戏本地化校对助手（{source_lang} → {target_lang}）。\n\
             {task}\n\
             必须严格保留原文中的所有占位符与格式标签（如 {{0}}、[name]、<color>、%s、\\n 等）。\n\
             只返回一个 JSON 对象，格式如下：\n\
             {{\"explanation\":\"简短说明（可为空字符串）\",\"suggestions\":[{{\"style\":\"风格标签\",\"text\":\"完整译文\"}}]}}"
        );
        if let Some(g) = &ctx.game {
            sys.push_str(&format!("\n游戏：{g}"));
        }
        if let Some(gb) = ctx
            .game_brief
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            sys.push_str(&format!("\n游戏官方背景：{gb}"));
        }
        if let Some(m) = &ctx.mod_name {
            sys.push_str(&format!("，Mod：{m}"));
        }
        if let Some(brief) = ctx
            .mod_brief
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            sys.push_str(&format!("\nMod 背景与风格说明：{brief}"));
        }
        if !ctx.terms.is_empty() {
            sys.push_str("\n必须遵守的术语：");
            for (s, t) in ctx.terms.iter().take(20) {
                sys.push_str(&format!(" {s}→{t}；"));
            }
        }
        let mut user = if draft.trim().is_empty() {
            format!("原文：{source}")
        } else {
            format!("原文：{source}\n当前译文：{draft}")
        };
        if !related.is_empty() {
            user.push_str("\n同实体关联参考（仅供参考消除歧义，无需翻译）：");
            for r in related.iter().take(3) {
                user.push_str(&format!("\n- {r}"));
            }
        }
        if let Some(inst) = instruction.map(str::trim).filter(|s| !s.is_empty()) {
            user.push_str(&format!("\n用户补充要求：{inst}"));
        }
        let mut body = json!({
            "model": self.model,
            "temperature": 0.4,
            "messages": [
                { "role": "system", "content": sys },
                { "role": "user", "content": user },
            ],
        });
        if self.json_mode {
            body["response_format"] = json!({ "type": "json_object" });
        }
        if let Some(t) = self.thinking.as_deref() {
            if t == "off" {
                body["chat_template_kwargs"] = json!({ "enable_thinking": false });
            } else if matches!(t, "low" | "medium" | "high") {
                body["reasoning_effort"] = json!(t);
            }
        }
        let url = format!("{}/chat/completions", self.base_url.trim_end_matches('/'));
        let resp = apply_auth(
            self.http.post(&url).json(&body),
            self.key.as_deref(),
            self.auth_header.as_deref(),
        )
        .send()
        .await?;
        let resp = if !resp.status().is_success() {
            let status = resp.status().as_u16();
            let err = classify(resp, &[402]).await;
            if status == 400
                && let EngineError::Client { body: ref eb, .. } = err
                && strip_unsupported_params(&mut body, eb)
            {
                let retry = apply_auth(
                    self.http.post(&url).json(&body),
                    self.key.as_deref(),
                    self.auth_header.as_deref(),
                )
                .send()
                .await?;
                if !retry.status().is_success() {
                    return Err(classify(retry, &[402]).await);
                }
                retry
            } else {
                return Err(err);
            }
        } else {
            resp
        };
        let v: Value = resp.json().await?;
        let usage = TokenUsage {
            prompt: v["usage"]["prompt_tokens"]
                .as_u64()
                .or_else(|| v["usage"]["input_tokens"].as_u64())
                .unwrap_or(0),
            completion: v["usage"]["completion_tokens"]
                .as_u64()
                .or_else(|| v["usage"]["output_tokens"].as_u64())
                .unwrap_or(0),
        };
        let finish_reason = v["choices"][0]["finish_reason"].as_str().unwrap_or("");
        if matches!(finish_reason, "content_filter" | "safety") {
            return Err(EngineError::Refused(format!(
                "内容触发安全过滤（finish_reason={finish_reason}）"
            )));
        }
        if let Some(refusal) = v["choices"][0]["message"]["refusal"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
        {
            return Err(EngineError::Refused(refusal.chars().take(200).collect()));
        }
        let content = v["choices"][0]["message"]["content"]
            .as_str()
            .ok_or_else(|| EngineError::BadResponse("缺少 choices[0].message.content".into()))?;
        let cleaned = strip_think(content);
        let trimmed = cleaned.trim();
        let parsed: Option<AssistResult> = serde_json::from_str(trimmed).ok().or_else(|| {
            let (a, b) = (trimmed.find('{')?, trimmed.rfind('}')?);
            serde_json::from_str(&trimmed[a..=b]).ok()
        });
        let result = parsed.unwrap_or_else(|| AssistResult {
            explanation: trimmed.to_owned(),
            suggestions: Vec::new(),
        });
        Ok((result, usage))
    }

    /// 批量 AI 巡检：结合游戏官方背景、Mod 背景与术语表，只挑出明显有问题的译文并给出简短原因与建议，不改动好译文。
    pub async fn audit_batch(
        &self,
        items: &[AuditItem],
        source_lang: &str,
        target_lang: &str,
        ctx: &Context,
    ) -> Result<(Vec<AuditFlag>, TokenUsage), EngineError> {
        if items.is_empty() {
            return Ok((Vec::new(), TokenUsage::default()));
        }
        let mut sys = format!(
            "你是资深游戏本地化审校专家（{source_lang} → {target_lang}）。\n\
             请结合下方游戏背景、Mod 背景与术语表，审阅这批已译条目。\n\
             只挑出**确实存在明显问题**的条目（严重机翻腔/生硬、明显误译或漏译、误把 mod 名或 key 当成原文翻译、违反术语表、与游戏/Mod 世界观或口吻明显冲突）。\n\
             译文准确自然的条目绝对不要列出；如果整批都没问题，返回空数组 {{\"flags\":[]}}。\n\
             只返回一个 JSON 对象：{{\"flags\":[{{\"id\":条目数字ID,\"reason\":\"简短问题点（15字内）\",\"suggestion\":\"建议译文\"}}]}}"
        );
        if let Some(g) = &ctx.game {
            sys.push_str(&format!("\n游戏：{g}"));
        }
        if let Some(gb) = ctx
            .game_brief
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            sys.push_str(&format!("\n游戏官方背景：{gb}"));
        }
        if let Some(m) = &ctx.mod_name {
            sys.push_str(&format!("，Mod：{m}"));
        }
        if let Some(brief) = ctx
            .mod_brief
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            sys.push_str(&format!("\nMod 背景与风格说明：{brief}"));
        }
        if !ctx.terms.is_empty() {
            sys.push_str("\n必须遵守的术语：");
            for (s, t) in ctx.terms.iter().take(40) {
                sys.push_str(&format!(" {s}→{t}；"));
            }
        }
        let payload = json!({
            "items": items.iter().map(|i| json!({
                "id": i.id,
                "key": i.key,
                "source": i.source,
                "translation": i.text,
            })).collect::<Vec<_>>()
        });
        let mut body = json!({
            "model": self.model,
            "temperature": 0.2,
            "messages": [
                { "role": "system", "content": sys },
                { "role": "user", "content": payload.to_string() },
            ],
        });
        if self.json_mode {
            body["response_format"] = json!({ "type": "json_object" });
        }
        if let Some(t) = self.thinking.as_deref() {
            if t == "off" {
                body["chat_template_kwargs"] = json!({ "enable_thinking": false });
            } else if matches!(t, "low" | "medium" | "high") {
                body["reasoning_effort"] = json!(t);
            }
        }
        let url = format!("{}/chat/completions", self.base_url.trim_end_matches('/'));
        let resp = apply_auth(
            self.http.post(&url).json(&body),
            self.key.as_deref(),
            self.auth_header.as_deref(),
        )
        .send()
        .await?;
        let resp = if !resp.status().is_success() {
            let status = resp.status().as_u16();
            let err = classify(resp, &[402]).await;
            if status == 400
                && let EngineError::Client { body: ref eb, .. } = err
                && strip_unsupported_params(&mut body, eb)
            {
                let retry = apply_auth(
                    self.http.post(&url).json(&body),
                    self.key.as_deref(),
                    self.auth_header.as_deref(),
                )
                .send()
                .await?;
                if !retry.status().is_success() {
                    return Err(classify(retry, &[402]).await);
                }
                retry
            } else {
                return Err(err);
            }
        } else {
            resp
        };
        let v: Value = resp.json().await?;
        let usage = TokenUsage {
            prompt: v["usage"]["prompt_tokens"]
                .as_u64()
                .or_else(|| v["usage"]["input_tokens"].as_u64())
                .unwrap_or(0),
            completion: v["usage"]["completion_tokens"]
                .as_u64()
                .or_else(|| v["usage"]["output_tokens"].as_u64())
                .unwrap_or(0),
        };
        let content = v["choices"][0]["message"]["content"]
            .as_str()
            .ok_or_else(|| EngineError::BadResponse("缺少 choices[0].message.content".into()))?;
        let cleaned = strip_think(content);
        let trimmed = cleaned.trim();
        #[derive(Deserialize)]
        struct AuditResp {
            #[serde(default)]
            flags: Vec<AuditFlag>,
        }
        let parsed: Option<AuditResp> = serde_json::from_str(trimmed).ok().or_else(|| {
            let (a, b) = (trimmed.find('{')?, trimmed.rfind('}')?);
            serde_json::from_str(&trimmed[a..=b]).ok()
        });
        let valid_ids: std::collections::HashSet<i64> = items.iter().map(|i| i.id).collect();
        let flags = parsed
            .map(|r| {
                r.flags
                    .into_iter()
                    .filter(|f| valid_ids.contains(&f.id) && !f.reason.trim().is_empty())
                    .collect()
            })
            .unwrap_or_default();
        Ok((flags, usage))
    }

    /// AI 辅助术语预提取：从代表性原文样本中提取专有名词、装备/派系/机制术语及建议译法。
    pub async fn extract_terms(
        &self,
        samples: &[String],
        source_lang: &str,
        target_lang: &str,
        game: Option<&str>,
        mod_name: Option<&str>,
    ) -> Result<(Vec<ExtractedTerm>, TokenUsage), EngineError> {
        let mut sys = format!(
            "你是资深游戏本地化术语专家（{source_lang} → {target_lang}）。\n\
             从给定的 Mod 原文样本中提取最值得统一译名的 10~25 个专有名词（物品、武器、生物、角色、派系、地点、机制术语）。\n\
             忽略普通高频词、纯数字与占位符。\n\
             只返回一个 JSON 对象：{{\"terms\":[{{\"source\":\"英文原词\",\"target\":\"建议中文译名\",\"note\":\"简短类别或语境说明\"}}]}}"
        );
        if let Some(g) = game {
            sys.push_str(&format!("\n游戏：{g}"));
        }
        if let Some(m) = mod_name {
            sys.push_str(&format!("，Mod：{m}"));
        }
        let user = samples
            .iter()
            .enumerate()
            .map(|(i, s)| format!("{}. {}", i + 1, s.chars().take(160).collect::<String>()))
            .collect::<Vec<_>>()
            .join("\n");
        let mut body = json!({
            "model": self.model,
            "temperature": 0.2,
            "messages": [
                { "role": "system", "content": sys },
                { "role": "user", "content": user },
            ],
        });
        if self.json_mode {
            body["response_format"] = json!({ "type": "json_object" });
        }
        if let Some(t) = self.thinking.as_deref() {
            if t == "off" {
                body["chat_template_kwargs"] = json!({ "enable_thinking": false });
            } else if matches!(t, "low" | "medium" | "high") {
                body["reasoning_effort"] = json!(t);
            }
        }
        let url = format!("{}/chat/completions", self.base_url.trim_end_matches('/'));
        let resp = apply_auth(
            self.http.post(&url).json(&body),
            self.key.as_deref(),
            self.auth_header.as_deref(),
        )
        .send()
        .await?;
        let resp = if !resp.status().is_success() {
            let status = resp.status().as_u16();
            let err = classify(resp, &[402]).await;
            if status == 400
                && let EngineError::Client { body: ref eb, .. } = err
                && strip_unsupported_params(&mut body, eb)
            {
                let retry = apply_auth(
                    self.http.post(&url).json(&body),
                    self.key.as_deref(),
                    self.auth_header.as_deref(),
                )
                .send()
                .await?;
                if !retry.status().is_success() {
                    return Err(classify(retry, &[402]).await);
                }
                retry
            } else {
                return Err(err);
            }
        } else {
            resp
        };
        let v: Value = resp.json().await?;
        let usage = TokenUsage {
            prompt: v["usage"]["prompt_tokens"]
                .as_u64()
                .or_else(|| v["usage"]["input_tokens"].as_u64())
                .unwrap_or(0),
            completion: v["usage"]["completion_tokens"]
                .as_u64()
                .or_else(|| v["usage"]["output_tokens"].as_u64())
                .unwrap_or(0),
        };
        let finish_reason = v["choices"][0]["finish_reason"].as_str().unwrap_or("");
        if matches!(finish_reason, "content_filter" | "safety") {
            return Err(EngineError::Refused(format!(
                "内容触发安全过滤（finish_reason={finish_reason}）"
            )));
        }
        if let Some(refusal) = v["choices"][0]["message"]["refusal"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
        {
            return Err(EngineError::Refused(refusal.chars().take(200).collect()));
        }
        let content = v["choices"][0]["message"]["content"]
            .as_str()
            .ok_or_else(|| EngineError::BadResponse("缺少 choices[0].message.content".into()))?;
        let cleaned = strip_think(content);
        let trimmed = cleaned.trim();
        #[derive(Deserialize)]
        struct ExtractOut {
            #[serde(default)]
            terms: Vec<ExtractedTerm>,
        }
        let parsed: ExtractOut = serde_json::from_str(trimmed)
            .ok()
            .or_else(|| {
                let (a, b) = (trimmed.find('{')?, trimmed.rfind('}')?);
                serde_json::from_str(&trimmed[a..=b]).ok()
            })
            .ok_or_else(|| {
                EngineError::BadResponse(format!(
                    "术语提取未返回有效 JSON：{}",
                    trimmed.chars().take(160).collect::<String>()
                ))
            })?;
        Ok((
            parsed
                .terms
                .into_iter()
                .filter(|t| !t.source.trim().is_empty() && !t.target.trim().is_empty())
                .collect(),
            usage,
        ))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditItem {
    pub id: i64,
    pub key: String,
    pub source: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditFlag {
    pub id: i64,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub suggestion: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExtractedTerm {
    pub source: String,
    pub target: String,
    #[serde(default)]
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssistSuggestion {
    #[serde(default)]
    pub style: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AssistResult {
    #[serde(default)]
    pub explanation: String,
    #[serde(default)]
    pub suggestions: Vec<AssistSuggestion>,
}

#[async_trait(?Send)]
impl Engine for OpenAiCompat {
    fn id(&self) -> &str {
        &self.id
    }
    fn kind(&self) -> EngineKind {
        EngineKind::Llm
    }
    fn mask_style(&self) -> MaskStyle {
        MaskStyle::Brackets
    }
    fn fingerprint(&self) -> String {
        let mut fp = format!("openai:{}:{}:p{PROMPT_VERSION}", self.base_url, self.model);
        // 采样参数（temperature/json_mode/thinking）改变输出，非默认时须进缓存
        // 指纹；全默认保持旧指纹，存量缓存不失效。auth_header 只影响鉴权，不进。
        if self.temperature.to_bits() != 0.2f32.to_bits()
            || !self.json_mode
            || self.thinking.is_some()
        {
            fp.push_str(&format!(
                ":t{}:j{}:th{}",
                self.temperature.to_bits(),
                self.json_mode as u8,
                self.thinking.as_deref().unwrap_or("")
            ));
        }
        if let Some(sp) = &self.custom_prompt {
            let h = unilang_core::hash::source_hash(sp);
            fp.push_str(&format!(":cp{}", &h[..8.min(h.len())]));
        }
        fp
    }
    fn max_batch(&self) -> usize {
        25
    }
    /// 作为普通引擎使用：没有候选、没有上下文。
    async fn translate(&self, b: &Batch) -> Result<Vec<String>, EngineError> {
        let items: Vec<Item> = b
            .texts
            .iter()
            .enumerate()
            .map(|(i, t)| Item {
                id: i.to_string(),
                source: t.clone(),
                ..Default::default()
            })
            .collect();
        let got = self
            .refine(&items, &b.source_lang, &b.target_lang, &Context::default())
            .await?;
        (0..items.len())
            .map(|i| {
                got.get(&i.to_string())
                    .cloned()
                    .ok_or_else(|| EngineError::BadResponse(format!("模型漏掉了第 {i} 条")))
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    fn reply(content: &str) -> ResponseTemplate {
        ResponseTemplate::new(200).set_body_json(
            json!({"choices": [{"message": {"role": "assistant", "content": content}}]}),
        )
    }

    #[tokio::test]
    async fn refine_sends_context_and_parses_fenced_json() {
        let s = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .and(header("Authorization", "Bearer sk"))
            .and(|r: &Request| {
                let v: Value = serde_json::from_slice(&r.body).unwrap();
                let sys = v["messages"][0]["content"].as_str().unwrap();
                let user = v["messages"][1]["content"].as_str().unwrap();
                v["response_format"]["type"] == "json_object"
                    && !sys.contains("Storage Bus")
                    && sys.contains("Simplified Chinese")
                    && user.contains("\"terms\":[[\"Storage Bus\",\"存储总线\"]]")
                    && user.contains("\"candidates\":[\"存储巴士 ⟦0⟧\"]")
            })
            .respond_with(reply(
                "```json\n{\"translations\":[{\"id\":\"a\",\"text\":\"存储总线 ⟦0⟧\"}]}\n```",
            ))
            .mount(&s)
            .await;
        let e = OpenAiCompat::new(
            "ds",
            format!("{}/v1", s.uri()),
            "deepseek-chat".into(),
            Some("sk".into()),
        );
        let items = vec![Item {
            id: "a".into(),
            source: "Storage Bus ⟦0⟧".into(),
            candidates: vec!["存储巴士 ⟦0⟧".into()],
            ..Default::default()
        }];
        let ctx = Context {
            terms: vec![("Storage Bus".into(), "存储总线".into())],
            ..Default::default()
        };
        let got = e.refine(&items, "en", "zh-Hans", &ctx).await.unwrap();
        assert_eq!(got["a"], "存储总线 ⟦0⟧");
    }

    #[tokio::test]
    async fn translate_reports_missing_ids_and_bad_json() {
        let s = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(reply("{\"translations\":[{\"id\":\"0\",\"text\":\"甲\"}]}"))
            .up_to_n_times(1)
            .mount(&s)
            .await;
        Mock::given(method("POST"))
            .respond_with(reply("抱歉，我不能"))
            .mount(&s)
            .await;
        let e = OpenAiCompat::new("o", s.uri(), "m".into(), None);
        let b = Batch {
            texts: vec!["a".into(), "b".into()],
            source_lang: "en".into(),
            target_lang: "zh-Hans".into(),
        };
        assert!(
            matches!(e.translate(&b).await, Err(EngineError::BadResponse(m)) if m.contains("第 1 条"))
        );
        assert!(
            matches!(e.translate(&b).await, Err(EngineError::BadResponse(m)) if m.contains("有效 JSON"))
        );
    }

    #[test]
    fn strip_unsupported_params_covers_all_optional_fields() {
        // 任一可选参数被点名，三类字段一并剥离（上游可能两个都不支持，
        // 只剥点名的那个会在唯一一次重试时再吃 400）。
        for eb in [
            "Unsupported parameter: response_format",
            "reasoning_effort is not supported",
            "unknown field chat_template_kwargs",
            "enable_thinking not allowed",
        ] {
            let mut body = json!({
                "model": "m",
                "response_format": {"type": "json_object"},
                "reasoning_effort": "low",
                "chat_template_kwargs": {"enable_thinking": false},
            });
            assert!(strip_unsupported_params(&mut body, eb), "{eb}");
            assert_eq!(body, json!({"model": "m"}), "{eb}");
        }
        // 健康形态：无关 400 不动请求体、不触发重试。
        let mut body = json!({"model": "m", "response_format": {"type": "json_object"}});
        assert!(!strip_unsupported_params(&mut body, "model not found"));
        assert_eq!(
            body,
            json!({"model": "m", "response_format": {"type": "json_object"}})
        );
    }

    #[tokio::test]
    async fn refine_retries_without_response_format_when_upstream_rejects_it() {
        // 主翻译路径与 assist/audit/extract 同口径：上游不支持
        // response_format 时剥离重试，而不是整批失败。
        let s = MockServer::start().await;
        Mock::given(method("POST"))
            .and(|r: &Request| {
                serde_json::from_slice::<Value>(&r.body)
                    .is_ok_and(|v| v.get("response_format").is_some())
            })
            .respond_with(
                ResponseTemplate::new(400)
                    .set_body_string("Unsupported parameter: response_format"),
            )
            .mount(&s)
            .await;
        Mock::given(method("POST"))
            .and(|r: &Request| {
                serde_json::from_slice::<Value>(&r.body)
                    .is_ok_and(|v| v.get("response_format").is_none())
            })
            .respond_with(reply(
                "{\"translations\":[{\"id\":\"0\",\"text\":\"甲\"}]}",
            ))
            .mount(&s)
            .await;
        let e = OpenAiCompat::new("o", s.uri(), "m".into(), None);
        let b = Batch {
            texts: vec!["a".into()],
            source_lang: "en".into(),
            target_lang: "zh-Hans".into(),
        };
        assert_eq!(e.translate(&b).await.unwrap(), vec!["甲"]);
    }

    #[test]
    fn fingerprint_changes_with_model() {
        let a = OpenAiCompat::new("x", "http://h".into(), "m1".into(), None).fingerprint();
        let b = OpenAiCompat::new("x", "http://h".into(), "m2".into(), None).fingerprint();
        assert_ne!(a, b);
    }

    #[test]
    fn fingerprint_covers_sampling_params_not_auth_header() {
        let base = || OpenAiCompat::new("x", "http://h".into(), "m".into(), None);
        // 改采样参数后不得命中旧参数的翻译缓存。
        assert_ne!(base().fingerprint(), base().with_temperature(1.0).fingerprint());
        assert_ne!(base().fingerprint(), base().with_json_mode(false).fingerprint());
        assert_ne!(
            base().fingerprint(),
            base().with_thinking(Some("off".into())).fingerprint()
        );
        // 健康形态：同配置指纹稳定，显式写默认值与默认相同（存量缓存不失效）；
        // 只换鉴权头不失效缓存。
        assert_eq!(base().fingerprint(), base().fingerprint());
        assert_eq!(
            base().fingerprint(),
            base().with_temperature(0.2).with_json_mode(true).fingerprint()
        );
        assert_eq!(
            base().fingerprint(),
            base()
                .with_auth_header(Some("X-Api-Key".into()))
                .fingerprint()
        );
    }

    #[test]
    fn extract_json_strips_think_block() {
        let raw = "<think>我先试试输出格式 {\"bad\": 1} 再决定</think>\n```json\n{\"translations\":[{\"id\":\"0\",\"text\":\"你好\"}]}\n```";
        let out = extract_json(raw).expect("应能忽略 think 中的花括号并提取有效 JSON");
        assert_eq!(out.translations.len(), 1);
        assert_eq!(out.translations[0].id, "0");
        assert_eq!(out.translations[0].text, "你好");
    }

    #[test]
    fn extract_json_salvages_completed_items_from_truncated_output() {
        let truncated = r#"{"translations":[{"id":"0","text":"潜水服"},{"id":"1","text":"含\"引号\"与{花括号}"},{"id":"2","text":"被截断的一半"#;
        let out = extract_json(truncated).expect("应抢救出前两条完整译文");
        assert_eq!(out.translations.len(), 2);
        assert_eq!(out.translations[0].id, "0");
        assert_eq!(out.translations[0].text, "潜水服");
        assert_eq!(out.translations[1].id, "1");
        assert_eq!(out.translations[1].text, "含\"引号\"与{花括号}");
    }

    #[test]
    fn normalize_base_url_strips_endpoints_and_detects_local() {
        assert_eq!(
            normalize_base_url(" https://api.deepseek.com/v1/chat/completions/ "),
            "https://api.deepseek.com/v1"
        );
        assert_eq!(
            normalize_base_url("http://127.0.0.1:1234/v1/models"),
            "http://127.0.0.1:1234/v1"
        );
        assert_eq!(
            base_url_candidates("https://api.deepseek.com"),
            vec![
                "https://api.deepseek.com/v1".to_owned(),
                "https://api.deepseek.com".to_owned(),
            ]
        );
        assert_eq!(
            base_url_candidates("https://ark.cn-beijing.volces.com/api/v3"),
            vec!["https://ark.cn-beijing.volces.com/api/v3".to_owned()]
        );
        assert!(is_local_base_url("http://127.0.0.1:11434/v1"));
        assert!(is_local_base_url("http://localhost:1234/v1"));
        assert!(is_local_base_url("http://192.168.1.50:8000/v1"));
        assert!(!is_local_base_url("https://api.siliconflow.cn/v1"));
    }

    #[test]
    fn local_detection_uses_host_semantics_not_prefixes() {
        // 健康形态：私网三段、回环、localhost。
        for u in [
            "http://10.0.0.5/v1",
            "http://172.16.0.5/v1",
            "http://172.31.255.5/v1",
            "http://[::1]:11434/v1",
            "http://0.0.0.0:8000/v1",
        ] {
            assert!(is_local_base_url(u), "{u} 应为本地");
        }
        // 长得像私网的公网域名与无效 IP 不是本地。
        for u in [
            "https://192.168.evil.com/v1",
            "https://10.evil.com/v1",
            "https://172.16.evil.com/v1",
            "https://192.168.1.5.evil.com/v1",
            "https://localhost.evil.com/v1",
            "http://192.168.999.1/v1",
            "http://10.0.0.999/v1",
            "http://172.32.0.5/v1",
            "http://8.8.8.8/v1",
            "http://[2606:4700:4700::1111]/v1",
        ] {
            assert!(!is_local_base_url(u), "{u} 不应为本地");
        }
        // 旧前缀判定漏掉的本地形态：127/8 其余回环、IPv6 私网/链路本地、
        // IPv4 映射、userinfo、localhost 尾点与子域、私网 IP 尾点。
        for u in [
            "http://127.0.0.2:11434/v1",
            "http://169.254.1.5:8000/v1",
            "http://[fd00::1]:8000/v1",
            "http://[fe80::1]:8000/v1",
            "http://[::ffff:192.168.1.5]:8000/v1",
            "http://user:pass@192.168.1.5:8000/v1",
            "http://localhost.:1234/v1",
            "http://foo.localhost:1234/v1",
            "http://192.168.1.5.:8000/v1",
        ] {
            assert!(is_local_base_url(u), "{u} 应为本地");
        }
    }

    #[test]
    fn filters_non_chat_and_tags_reasoning_models() {
        assert!(is_non_chat_model("BAAI/bge-m3"));
        assert!(is_non_chat_model("text-embedding-3-large"));
        assert!(is_non_chat_model("whisper-1"));
        assert!(is_non_chat_model("gpt-4o-audio-preview"));
        assert!(is_non_chat_model("black-forest-labs/FLUX.1-schnell"));
        assert!(!is_non_chat_model("deepseek-chat"));
        assert!(!is_non_chat_model("Qwen/Qwen2.5-72B-Instruct"));

        assert!(is_reasoning_model("deepseek-reasoner"));
        assert!(is_reasoning_model("deepseek-ai/DeepSeek-R1"));
        assert!(is_reasoning_model("o3-mini"));
        assert!(is_reasoning_model("Qwen/QwQ-32B"));
        assert!(is_reasoning_model("gemini-2.5-flash-thinking"));
        assert!(!is_reasoning_model("deepseek-chat"));
        assert!(!is_reasoning_model("gpt-4o-mini"));
    }

    #[tokio::test]
    async fn probe_models_auto_adds_v1_filters_and_tags() {
        let s = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "data": [
                    {"id": "deepseek-chat", "owned_by": "deepseek"},
                    {"id": "deepseek-reasoner", "owned_by": "deepseek"},
                    {"id": "text-embedding-3-small", "owned_by": "openai"},
                    {"id": "whisper-1", "owned_by": "openai"}
                ]
            })))
            .mount(&s)
            .await;
        let r = probe_models(&s.uri(), Some("sk"), None).await.unwrap();
        assert!(!r.degraded);
        assert_eq!(r.resolved_base_url, format!("{}/v1", s.uri()));
        assert_eq!(r.total_raw, 4);
        assert_eq!(r.filtered_out, 2);
        assert_eq!(r.models.len(), 2);
        assert!(!r.models[0].reasoning);
        assert!(r.models[1].reasoning);
    }

    #[tokio::test]
    async fn probe_models_degrades_gracefully_on_404() {
        let s = MockServer::start().await;
        Mock::given(method("GET"))
            .respond_with(ResponseTemplate::new(404))
            .mount(&s)
            .await;
        let r = probe_models(&format!("{}/v1", s.uri()), None, None)
            .await
            .unwrap();
        assert!(r.degraded);
        assert!(r.models.is_empty());
        assert!(r.warning.is_some());
    }

    #[tokio::test]
    async fn ping_model_succeeds_and_probes_v1() {
        let s = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(reply("OK"))
            .mount(&s)
            .await;
        let (ms, resolved) = ping_model(&s.uri(), "gpt-4o-mini", Some("sk"), None)
            .await
            .unwrap();
        assert!(ms < 5000);
        assert_eq!(resolved, format!("{}/v1", s.uri()));
    }

    #[tokio::test]
    async fn custom_auth_header_sends_raw_key_for_dots_style_api() {
        let s = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .and(header("api-key", "dots-secret-123"))
            .respond_with(reply("OK"))
            .mount(&s)
            .await;
        let (ms, _) = ping_model(
            &format!("{}/v1", s.uri()),
            "dots3-note-prev",
            Some("dots-secret-123"),
            Some("api-key"),
        )
        .await
        .unwrap();
        assert!(ms < 5000);
    }

    #[tokio::test]
    async fn ping_model_falls_back_to_max_completion_tokens() {
        let s = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .and(wiremock::matchers::body_string_contains("\"max_tokens\""))
            .respond_with(ResponseTemplate::new(400).set_body_string(
                "Unsupported parameter: 'max_tokens'. Use 'max_completion_tokens' instead.",
            ))
            .mount(&s)
            .await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .and(wiremock::matchers::body_string_contains(
                "\"max_completion_tokens\":16",
            ))
            .respond_with(reply("HP: {0}"))
            .mount(&s)
            .await;
        let (ms, resolved) = ping_model(&format!("{}/v1", s.uri()), "o3-mini", Some("sk"), None)
            .await
            .unwrap();
        assert!(ms < 5000);
        assert_eq!(resolved, format!("{}/v1", s.uri()));
    }
}
