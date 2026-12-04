//! 引擎接口与错误分类。

use std::time::Duration;

use async_trait::async_trait;

use crate::mask::MaskStyle;

/// 一批待翻译文本（已遮罩）。语言为规范标签（`en`、`zh-Hans`）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Batch {
    pub texts: Vec<String>,
    pub source_lang: String,
    pub target_lang: String,
}

impl Batch {
    pub fn chars(&self) -> u64 {
        self.texts.iter().map(|t| t.chars().count() as u64).sum()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EngineError {
    /// 额度用完：本月不再调用这个引擎。
    #[error("额度已用完：{0}")]
    Quota(String),
    /// 限流：稍后重试。
    #[error("被限流")]
    RateLimited { retry_after: Option<Duration> },
    /// 密钥错误或没有权限：不重试。
    #[error("鉴权失败：{0}")]
    Auth(String),
    /// 服务端错误：可重试。
    #[error("服务端错误 {status}：{body}")]
    Server { status: u16, body: String },
    /// 请求本身有问题（参数、语言不支持等）：不重试。
    #[error("请求被拒绝 {status}：{body}")]
    Client { status: u16, body: String },
    #[error("网络错误：{0}")]
    Network(String),
    #[error("返回内容无法解析：{0}")]
    BadResponse(String),
    /// 内容触发模型安全过滤或拒答：单条隔离，不重试也不停用整条引擎。
    #[error("模型安全策略拒答：{0}")]
    Refused(String),
    #[error("配置错误：{0}")]
    Config(String),
}

impl EngineError {
    pub fn retryable(&self) -> bool {
        matches!(
            self,
            EngineError::RateLimited { .. } | EngineError::Server { .. } | EngineError::Network(_)
        )
    }
}

impl From<reqwest::Error> for EngineError {
    fn from(e: reqwest::Error) -> Self {
        if e.is_timeout() {
            EngineError::Network(format!("请求超时：{e}"))
        } else if e.is_decode() {
            EngineError::BadResponse(e.to_string())
        } else {
            EngineError::Network(e.to_string())
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EngineKind {
    /// 传统机翻：输入原文，输出译文。
    Mt,
    /// 大模型：支持带上下文、候选、术语的精修。
    Llm,
}

#[async_trait(?Send)]
pub trait Engine {
    fn id(&self) -> &str;
    fn kind(&self) -> EngineKind;
    fn mask_style(&self) -> MaskStyle;
    /// 用于缓存键：引擎实现 + 模型。
    fn fingerprint(&self) -> String;
    /// 单次请求最多几条。
    fn max_batch(&self) -> usize {
        50
    }
    /// 返回与 `batch.texts` 一一对应的译文。
    async fn translate(&self, batch: &Batch) -> Result<Vec<String>, EngineError>;
}

/// 带退避的重试：限流 / 服务端 / 网络错误最多重试 `attempts - 1` 次。
pub async fn translate_with_retry(
    engine: &dyn Engine,
    batch: &Batch,
    attempts: u32,
) -> Result<Vec<String>, EngineError> {
    let mut delay = Duration::from_millis(800);
    let mut n = 0;
    loop {
        n += 1;
        match engine.translate(batch).await {
            Ok(v) if v.len() == batch.texts.len() => return Ok(v),
            Ok(v) => {
                return Err(EngineError::BadResponse(format!(
                    "请求 {} 条，返回 {} 条",
                    batch.texts.len(),
                    v.len()
                )));
            }
            Err(e) if e.retryable() && n < attempts => {
                let wait = match &e {
                    EngineError::RateLimited {
                        retry_after: Some(d),
                    } => (*d).min(Duration::from_secs(30)),
                    _ => delay,
                };
                tokio::time::sleep(wait).await;
                delay = (delay * 2).min(Duration::from_secs(20));
            }
            Err(e) => return Err(e),
        }
    }
}

/// 判断 429 响应体是否实际为余额/额度耗尽（例如 OpenAI 返回 429 + `insufficient_quota`）。
pub(crate) fn looks_like_quota(body: &str) -> bool {
    let lower = body.to_lowercase();
    [
        "insufficient_quota",
        "exceeded your current quota",
        "insufficient balance",
        "balance is insufficient",
        "credit balance",
        "out of credits",
        "余额不足",
        "欠费",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

/// 把 HTTP 状态码分类为引擎错误。`quota_statuses` 是该服务表示「额度用完」的状态码。
pub(crate) async fn classify(resp: reqwest::Response, quota_statuses: &[u16]) -> EngineError {
    let status = resp.status().as_u16();
    let retry_after = resp
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .map(Duration::from_secs);
    let body: String = resp
        .text()
        .await
        .unwrap_or_default()
        .chars()
        .take(400)
        .collect();
    if quota_statuses.contains(&status) {
        return EngineError::Quota(body);
    }
    match status {
        401 | 403 => EngineError::Auth(body),
        429 if looks_like_quota(&body) => EngineError::Quota(body),
        429 => EngineError::RateLimited { retry_after },
        500..=599 => EngineError::Server { status, body },
        _ => EngineError::Client { status, body },
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use std::cell::RefCell;

    use super::*;

    /// 测试用引擎：按脚本依次返回结果。
    pub struct Scripted {
        pub id: String,
        pub replies: RefCell<Vec<Result<Vec<String>, EngineError>>>,
        pub calls: RefCell<usize>,
    }

    #[async_trait(?Send)]
    impl Engine for Scripted {
        fn id(&self) -> &str {
            &self.id
        }
        fn kind(&self) -> EngineKind {
            EngineKind::Mt
        }
        fn mask_style(&self) -> MaskStyle {
            MaskStyle::Brackets
        }
        fn fingerprint(&self) -> String {
            self.id.clone()
        }
        async fn translate(&self, _batch: &Batch) -> Result<Vec<String>, EngineError> {
            *self.calls.borrow_mut() += 1;
            self.replies.borrow_mut().remove(0)
        }
    }

    #[tokio::test(start_paused = true)]
    async fn retry_then_succeed_and_stop_on_fatal() {
        let e = Scripted {
            id: "s".into(),
            replies: RefCell::new(vec![
                Err(EngineError::RateLimited { retry_after: None }),
                Err(EngineError::Server {
                    status: 502,
                    body: String::new(),
                }),
                Ok(vec!["好".into()]),
            ]),
            calls: RefCell::new(0),
        };
        let b = Batch {
            texts: vec!["ok".into()],
            source_lang: "en".into(),
            target_lang: "zh-Hans".into(),
        };
        assert_eq!(translate_with_retry(&e, &b, 3).await.unwrap(), vec!["好"]);
        assert_eq!(*e.calls.borrow(), 3);

        let fatal = Scripted {
            id: "f".into(),
            replies: RefCell::new(vec![Err(EngineError::Auth("bad key".into()))]),
            calls: RefCell::new(0),
        };
        assert!(matches!(
            translate_with_retry(&fatal, &b, 3).await,
            Err(EngineError::Auth(_))
        ));
        assert_eq!(*fatal.calls.borrow(), 1);

        let short = Scripted {
            id: "x".into(),
            replies: RefCell::new(vec![Ok(vec![])]),
            calls: RefCell::new(0),
        };
        assert!(matches!(
            translate_with_retry(&short, &b, 3).await,
            Err(EngineError::BadResponse(_))
        ));
    }
}
