//! 引擎配置（`engines.toml`）与密钥读取。
//!
//! 密钥只从环境变量或系统钥匙串读取，配置文件里不允许写明文密钥（架构文档 §13）。

use std::rc::Rc;

use serde::{Deserialize, Serialize};

use crate::engine::{Engine, EngineError};
use crate::engines::{Baidu, DeepL, Google, Microsoft, Tencent};
use crate::llm::OpenAiCompat;

pub const KEYRING_SERVICE: &str = "unilang";

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Secret {
    /// 环境变量名。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env: Option<String>,
    /// 钥匙串条目名（服务名固定为 `unilang`）。用 `unilang engine set-key` 写入。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub keyring: Option<String>,
    /// 只在内存里：界面「试一句」时用还没保存的密钥。不会读写配置文件。
    #[serde(skip)]
    pub value: Option<String>,
}

impl Secret {
    /// 钥匙串里有没有这个条目（不读出内容的用途：界面显示「已保存」）。
    pub fn is_set(&self) -> bool {
        self.value.is_some() || self.resolve().is_ok()
    }

    pub fn resolve(&self) -> Result<String, EngineError> {
        if let Some(v) = &self.value
            && !v.trim().is_empty()
        {
            return Ok(v.trim().to_owned());
        }
        if let Some(name) = &self.env
            && let Ok(v) = std::env::var(name)
            && !v.trim().is_empty()
        {
            return Ok(v.trim().to_owned());
        }
        if let Some(name) = &self.keyring {
            let entry = keyring::Entry::new(KEYRING_SERVICE, name)
                .map_err(|e| EngineError::Config(e.to_string()))?;
            match entry.get_password() {
                Ok(v) => return Ok(v),
                Err(keyring::Error::NoEntry) => {}
                Err(e) => {
                    return Err(EngineError::Config(format!(
                        "读取钥匙串 `{name}` 失败：{e}"
                    )));
                }
            }
        }
        Err(EngineError::Config(format!(
            "找不到密钥：{}",
            self.describe()
        )))
    }

    pub fn describe(&self) -> String {
        let mut parts = Vec::new();
        if let Some(e) = &self.env {
            parts.push(format!("环境变量 {e}"));
        }
        if let Some(k) = &self.keyring {
            parts.push(format!("钥匙串 {k}"));
        }
        if parts.is_empty() {
            "未配置".into()
        } else {
            parts.join(" 或 ")
        }
    }
}

/// 把密钥存进系统钥匙串。
pub fn store_secret(name: &str, value: &str) -> Result<(), EngineError> {
    keyring::Entry::new(KEYRING_SERVICE, name)
        .and_then(|e| e.set_password(value))
        .map_err(|e| EngineError::Config(format!("写入钥匙串失败：{e}")))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Deepl,
    Microsoft,
    Google,
    Tencent,
    Baidu,
    /// OpenAI 兼容的大模型接口。
    Openai,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EngineConfig {
    pub id: String,
    pub kind: Kind,
    /// 默认关闭的引擎不参与 `translate`，可以用 `--mt` / `--llm` 显式点名。
    #[serde(default = "yes")]
    pub enabled: bool,
    /// 每月免费字符额度；超过后本月跳过。不填表示不限。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub monthly_chars: Option<u64>,
    /// 主密钥：DeepL / 微软 / Google 的 key，腾讯的 SecretId，百度的 appid，大模型的 API key。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub key: Option<Secret>,
    /// 第二密钥：腾讯的 SecretKey、百度的密钥。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub secret: Option<Secret>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    /// 微软 / 腾讯的地域。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    /// 大模型名。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    /// 大模型是否发送 `response_format: json_object`（部分本地模型不支持时关掉）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub json_mode: Option<bool>,
    /// 大模型自定义认证请求头名（留空默认 `Authorization: Bearer`；如 Dots / Azure 填 `api-key`）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auth_header: Option<String>,
    /// 推理模型思考开关/等级：`off`（关闭思考）、`low` / `medium` / `high`；留空为默认。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    /// 附加在系统提示词末尾的自定义风格指令（如科幻硬核、简洁 UI）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system_prompt: Option<String>,
    /// 两次请求之间的最小间隔（毫秒），防止触发中转站/本地服务限速。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_interval_ms: Option<u64>,
    /// 单批最大条数上限（留空按引擎默认值）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_batch: Option<usize>,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Default, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct EnginesConfig {
    #[serde(default, rename = "engine")]
    pub engines: Vec<EngineConfig>,
}

/// 构建好的引擎：既可当普通引擎用，大模型还能做精修。
pub enum Built {
    Mt(Rc<dyn Engine>),
    Llm(Rc<OpenAiCompat>),
}

impl Built {
    pub fn engine(&self) -> Rc<dyn Engine> {
        match self {
            Built::Mt(e) => e.clone(),
            Built::Llm(l) => l.clone(),
        }
    }
}

impl EnginesConfig {
    pub fn from_toml(text: &str) -> Result<EnginesConfig, String> {
        let c: EnginesConfig = toml::from_str(text).map_err(|e| e.to_string())?;
        let mut seen = std::collections::HashSet::new();
        for e in &c.engines {
            if !seen.insert(e.id.as_str()) {
                return Err(format!("引擎 id `{}` 重复", e.id));
            }
            if e.kind == Kind::Openai && (e.base_url.is_none() || e.model.is_none()) {
                return Err(format!("引擎 `{}`（openai）必须填 base_url 和 model", e.id));
            }
        }
        Ok(c)
    }

    pub fn get(&self, id: &str) -> Option<&EngineConfig> {
        self.engines.iter().find(|e| e.id == id)
    }

    /// 写回 `engines.toml`（界面修改后保存）。原文件里的注释不保留。
    pub fn to_toml(&self) -> Result<String, String> {
        let body = toml::to_string(self).map_err(|e| e.to_string())?;
        Ok(format!(
            "# Unilang 翻译引擎配置（界面里修改会写回这里；密钥在系统钥匙串，不在这个文件）\n\
             # 机翻引擎按顺序使用，额度用完或出错时剩下的条目交给下一个；大模型同理。\n\n{body}"
        ))
    }
}

fn need(s: &Option<Secret>, id: &str, what: &str) -> Result<String, EngineError> {
    s.as_ref()
        .ok_or_else(|| EngineError::Config(format!("引擎 `{id}` 缺少 {what}")))?
        .resolve()
}

impl EngineConfig {
    pub fn build(&self) -> Result<Built, EngineError> {
        let id = self.id.as_str();
        let base = self.base_url.clone();
        Ok(match self.kind {
            Kind::Deepl => Built::Mt(Rc::new(DeepL::new(id, need(&self.key, id, "key")?, base))),
            Kind::Microsoft => Built::Mt(Rc::new(Microsoft::new(
                id,
                need(&self.key, id, "key")?,
                self.region.clone(),
                base,
            ))),
            Kind::Google => Built::Mt(Rc::new(Google::new(id, need(&self.key, id, "key")?, base))),
            Kind::Tencent => Built::Mt(Rc::new(Tencent::new(
                id,
                need(&self.key, id, "key（SecretId）")?,
                need(&self.secret, id, "secret（SecretKey）")?,
                self.region.clone(),
                base,
            ))),
            Kind::Baidu => Built::Mt(Rc::new(Baidu::new(
                id,
                need(&self.key, id, "key（appid）")?,
                need(&self.secret, id, "secret（密钥）")?,
                base,
            ))),
            Kind::Openai => Built::Llm(Rc::new(self.build_llm()?)),
        })
    }

    /// 直接构建 `Send + Sync` 的大模型客户端，供异步 HTTP handler 直接 `.await` 使用（无需 `Rc` 或嵌套运行时）。
    pub fn build_llm(&self) -> Result<OpenAiCompat, EngineError> {
        if self.kind != Kind::Openai {
            return Err(EngineError::Config(format!(
                "引擎 `{}` 不是大模型（openai）",
                self.id
            )));
        }
        let id = self.id.as_str();
        let base_url = self
            .base_url
            .clone()
            .ok_or_else(|| EngineError::Config(format!("引擎 `{id}` 缺少 base_url")))?;
        let model = self
            .model
            .clone()
            .ok_or_else(|| EngineError::Config(format!("引擎 `{id}` 缺少 model")))?;
        let key = match &self.key {
            Some(s) => match s.resolve() {
                Ok(v) => Some(v),
                Err(_) if crate::llm::is_local_base_url(&base_url) => None,
                Err(e) => return Err(e),
            },
            None => None,
        };
        let mut e = OpenAiCompat::new(id, base_url, model, key);
        if let Some(t) = self.temperature {
            e = e.with_temperature(t);
        }
        if let Some(j) = self.json_mode {
            e = e.with_json_mode(j);
        }
        if let Some(h) = &self.auth_header {
            e = e.with_auth_header(Some(h.clone()));
        }
        if let Some(th) = &self.thinking {
            e = e.with_thinking(Some(th.clone()));
        }
        if let Some(sp) = &self.system_prompt {
            e = e.with_custom_prompt(Some(sp.clone()));
        }
        Ok(e)
    }
}

/// `unilang engine init` 写出的模板：列出全部支持的引擎，默认都关闭，填好密钥后改 `enabled = true`。
pub const TEMPLATE: &str = r#"# Unilang 翻译引擎配置
# 密钥不写在这里：用环境变量，或运行 `unilang engine set-key <钥匙串条目名>` 存进系统钥匙串。
# translate 会按这里的顺序依次使用已启用的机翻引擎；某个引擎本月额度用完或报额度错误时自动换下一个。
# 免费额度会变，以各服务商官网为准。

[[engine]]
id = "microsoft"
kind = "microsoft"
enabled = false
monthly_chars = 2000000          # F0 免费层
region = "eastasia"              # 你的资源所在地域
key = { env = "UNILANG_MS_KEY", keyring = "microsoft" }

[[engine]]
id = "tencent"
kind = "tencent"
enabled = false
monthly_chars = 5000000
region = "ap-guangzhou"
key = { env = "UNILANG_TENCENT_ID", keyring = "tencent-id" }        # SecretId
secret = { env = "UNILANG_TENCENT_KEY", keyring = "tencent-key" }   # SecretKey

[[engine]]
id = "deepl"
kind = "deepl"
enabled = false
monthly_chars = 500000           # 免费版密钥以 :fx 结尾
key = { env = "UNILANG_DEEPL_KEY", keyring = "deepl" }

[[engine]]
id = "google"
kind = "google"
enabled = false
monthly_chars = 500000
key = { env = "UNILANG_GOOGLE_KEY", keyring = "google" }

[[engine]]
id = "baidu"
kind = "baidu"
enabled = false
monthly_chars = 50000
key = { env = "UNILANG_BAIDU_APPID", keyring = "baidu-appid" }
secret = { env = "UNILANG_BAIDU_KEY", keyring = "baidu-key" }

# ── 大模型（精修用；OpenAI 兼容接口）──

[[engine]]
id = "deepseek"
kind = "openai"
enabled = false
base_url = "https://api.deepseek.com/v1"
model = "deepseek-chat"
key = { env = "UNILANG_DEEPSEEK_KEY", keyring = "deepseek" }

[[engine]]
id = "gemini"
kind = "openai"
enabled = false
base_url = "https://generativelanguage.googleapis.com/v1beta/openai"
model = "gemini-2.5-flash"
key = { env = "UNILANG_GEMINI_KEY", keyring = "gemini" }

[[engine]]
id = "ollama"
kind = "openai"
enabled = false
base_url = "http://127.0.0.1:11434/v1"
model = "qwen2.5:7b"
json_mode = true
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_parses_and_builds_keyless_llm() {
        let c = EnginesConfig::from_toml(TEMPLATE).unwrap();
        assert_eq!(c.engines.len(), 8);
        assert!(c.engines.iter().all(|e| !e.enabled));
        assert!(matches!(
            c.get("ollama").unwrap().build().unwrap(),
            Built::Llm(_)
        ));
    }

    #[test]
    fn env_secret_and_missing_secret() {
        // SAFETY: 测试进程内单线程设置一个专用变量名。
        unsafe { std::env::set_var("UNILANG_TEST_SECRET_X", " abc ") };
        let s = Secret {
            env: Some("UNILANG_TEST_SECRET_X".into()),
            ..Default::default()
        };
        assert_eq!(s.resolve().unwrap(), "abc");
        let none = Secret {
            env: Some("UNILANG_TEST_SECRET_NOPE".into()),
            ..Default::default()
        };
        assert!(matches!(none.resolve(), Err(EngineError::Config(_))));
        let inline = Secret {
            env: Some("UNILANG_TEST_SECRET_NOPE".into()),
            value: Some(" k ".into()),
            ..Default::default()
        };
        assert_eq!(inline.resolve().unwrap(), "k", "试一句用的临时密钥优先");
    }

    #[test]
    fn to_toml_round_trips_without_inline_secret() {
        let mut c = EnginesConfig::from_toml(TEMPLATE).unwrap();
        c.engines[0].key.as_mut().unwrap().value = Some("明文".into());
        let text = c.to_toml().unwrap();
        assert!(!text.contains("明文"), "临时密钥不能写进文件");
        let mut back = EnginesConfig::from_toml(&text).unwrap();
        back.engines[0].key.as_mut().unwrap().value = Some("明文".into());
        assert_eq!(back, c);
    }

    #[test]
    fn rejects_duplicates_and_incomplete_llm() {
        let dup = "[[engine]]\nid='a'\nkind='deepl'\n[[engine]]\nid='a'\nkind='google'\n";
        assert!(EnginesConfig::from_toml(dup).is_err());
        let llm = "[[engine]]\nid='x'\nkind='openai'\n";
        assert!(EnginesConfig::from_toml(llm).is_err());
        let literal = "[[engine]]\nid='x'\nkind='deepl'\nkey='明文'\n";
        assert!(EnginesConfig::from_toml(literal).is_err(), "不允许明文密钥");
    }
}
