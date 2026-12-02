//! OpenAI 兼容的大模型引擎（架构文档 §6 T2）。
//!
//! 一个实现覆盖：OpenAI、DeepSeek、Gemini（OpenAI 兼容端点）、OpenRouter、硅基流动、Groq、
//! 本地 Ollama / llama.cpp server。请求强制 JSON 输出，按 id 对回每一条。

use std::collections::HashMap;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::engine::{Batch, Engine, EngineError, EngineKind, classify};
use crate::mask::MaskStyle;

/// 提示词版本：改提示词时加一，让旧缓存失效。
pub const PROMPT_VERSION: u32 = 2;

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
}

/// 整批共享的上下文。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Context {
    pub game: Option<String>,
    pub mod_name: Option<String>,
    /// 本批命中的术语（原文 → 译文）。
    pub terms: Vec<(String, String)>,
    /// 相似的已有译文（原文 → 译文）。
    pub examples: Vec<(String, String)>,
}

pub struct OpenAiCompat {
    pub id: String,
    pub base_url: String,
    pub model: String,
    key: Option<String>,
    temperature: f32,
    json_mode: bool,
    http: reqwest::Client,
}

fn lang_name(tag: &str) -> &str {
    match tag {
        "zh-Hans" => "简体中文",
        "zh-Hant" => "繁體中文",
        "en" => "English",
        "ja" => "日本語",
        "ko" => "한국어",
        "ru" => "Русский",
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

/// 从模型回复里取 JSON：先整体解析，不行再取第一个 `{` 到最后一个 `}`（兼容带 ```json 包裹的输出）。
fn extract_json(s: &str) -> Option<Out> {
    serde_json::from_str(s).ok().or_else(|| {
        let (a, b) = (s.find('{')?, s.rfind('}')?);
        serde_json::from_str(&s[a..=b]).ok()
    })
}

impl OpenAiCompat {
    pub fn new(id: &str, base_url: String, model: String, key: Option<String>) -> OpenAiCompat {
        OpenAiCompat {
            id: id.into(),
            base_url: base_url.trim_end_matches('/').to_owned(),
            model,
            key,
            temperature: 0.2,
            json_mode: true,
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(180))
                .build()
                .expect("HTTP 客户端构建失败"),
        }
    }

    pub fn with_json_mode(mut self, on: bool) -> Self {
        self.json_mode = on;
        self
    }

    pub fn with_temperature(mut self, t: f32) -> Self {
        self.temperature = t;
        self
    }

    fn system_prompt(&self, source_lang: &str, target_lang: &str, ctx: &Context) -> String {
        let mut p = format!(
            "你是资深游戏本地化译者，把游戏 mod 文本从{}译成{}。\n\
             规则：\n\
             1. 形如 ⟦0⟧ 的记号是代码占位符，必须原样保留，个数一致，可按目标语言语序调整位置。\n\
             2. 术语表里的词必须使用给定译法。\n\
             3. 有 candidates 时它们是机器译文，请修正错误、统一术语、让表达自然；没有时直接翻译。\n\
             4. 有 problem 时说明上一次的译文没通过检查，必须修正这个问题。\n\
             5. 界面短语简洁；物品名、技能名用名词短语，不加句号；保留原文的换行与首尾空格。\n\
             6. nearby 是同一文件里相邻的条目（可能带已有译文），只用来理解上下文、保持一致，不要翻译它们。\n\
             7. 只输出 JSON：{{\"translations\":[{{\"id\":\"...\",\"text\":\"...\"}}]}}，每个输入 id 恰好一条，不要解释。",
            lang_name(source_lang),
            lang_name(target_lang)
        );
        if let Some(g) = &ctx.game {
            p.push_str(&format!("\n游戏：{g}"));
        }
        if let Some(m) = &ctx.mod_name {
            p.push_str(&format!("\nmod：{m}"));
        }
        if !ctx.terms.is_empty() {
            p.push_str("\n术语表：");
            for (s, t) in &ctx.terms {
                p.push_str(&format!("\n- {s} → {t}"));
            }
        }
        if !ctx.examples.is_empty() {
            p.push_str("\n已有译文参考（保持风格一致）：");
            for (s, t) in &ctx.examples {
                p.push_str(&format!("\n- {s} → {t}"));
            }
        }
        p
    }

    /// 精修 / 翻译一批。返回 id → 译文；模型漏掉的 id 不在结果里，由调用方处理。
    pub async fn refine(
        &self,
        items: &[Item],
        source_lang: &str,
        target_lang: &str,
        ctx: &Context,
    ) -> Result<HashMap<String, String>, EngineError> {
        let mut body = json!({
            "model": self.model,
            "temperature": self.temperature,
            "messages": [
                {"role": "system", "content": self.system_prompt(source_lang, target_lang, ctx)},
                {"role": "user", "content": serde_json::to_string(&json!({ "items": items })).expect("序列化不会失败")},
            ],
        });
        if self.json_mode {
            body["response_format"] = json!({"type": "json_object"});
        }
        let mut req = self
            .http
            .post(format!("{}/chat/completions", self.base_url))
            .json(&body);
        if let Some(k) = &self.key {
            req = req.bearer_auth(k);
        }
        let resp = req.send().await?;
        if !resp.status().is_success() {
            let e = classify(resp, &[402]).await;
            // OpenRouter / 部分服务额度用完时返回 429 + 特定正文；按正文判断。
            return Err(e);
        }
        let v: Value = resp.json().await?;
        let content = v["choices"][0]["message"]["content"]
            .as_str()
            .ok_or_else(|| EngineError::BadResponse("缺少 choices[0].message.content".into()))?;
        let out = extract_json(content).ok_or_else(|| {
            EngineError::BadResponse(format!(
                "模型没有返回有效 JSON：{}",
                content.chars().take(200).collect::<String>()
            ))
        })?;
        Ok(out
            .translations
            .into_iter()
            .map(|t| (t.id, t.text))
            .collect())
    }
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
        format!("openai:{}:{}:p{PROMPT_VERSION}", self.base_url, self.model)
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
                v["response_format"]["type"] == "json_object"
                    && sys.contains("Storage Bus → 存储总线")
                    && sys.contains("简体中文")
                    && v["messages"][1]["content"]
                        .as_str()
                        .unwrap()
                        .contains("\"candidates\":[\"存储巴士 ⟦0⟧\"]")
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
    fn fingerprint_changes_with_model() {
        let a = OpenAiCompat::new("x", "http://h".into(), "m1".into(), None).fingerprint();
        let b = OpenAiCompat::new("x", "http://h".into(), "m2".into(), None).fingerprint();
        assert_ne!(a, b);
    }
}
