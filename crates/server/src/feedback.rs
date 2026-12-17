//! 内置反馈转发接口：将用户反馈与压缩截图脱敏后发往统一反馈网关（免代理直连优先，失败自动回退系统代理）。

use std::time::Duration;

use axum::Json;
use axum::extract::Path;
use axum::http::StatusCode;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::api::{ApiError, R, S};

const DEFAULT_FEEDBACK_ENDPOINT: &str = "https://feedback.944695239.xyz";
const FEEDBACK_APP_ID: &str = "unilang";
const MAX_SCREENSHOTS: usize = 4;
const MAX_SINGLE_SHOT_CHARS: usize = 2_000_000;
const REQUEST_TIMEOUT_SECS: u64 = 25;

#[derive(Debug, Deserialize)]
pub(crate) struct FeedbackSubmitRequest {
    #[serde(default = "default_category")]
    pub category: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub locale: String,
    #[serde(default)]
    pub diagnostics: String,
    #[serde(default)]
    pub screenshots_b64: Vec<String>,
    #[serde(default)]
    pub force_create: bool,
}

fn default_category() -> String {
    "bug".into()
}

fn resolve_endpoint() -> String {
    let raw = std::env::var("UNILANG_FEEDBACK_ENDPOINT")
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_FEEDBACK_ENDPOINT.to_owned());
    raw.trim_end_matches('/').to_owned()
}

fn is_token_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-')
}

fn redact_token_prefix(input: &str, prefix: &str, min_tail: usize) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = rest.find(prefix) {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + prefix.len()..];
        let tail_len = after
            .char_indices()
            .take_while(|&(_, c)| is_token_char(c))
            .last()
            .map(|(idx, c)| idx + c.len_utf8())
            .unwrap_or(0);
        if tail_len >= min_tail {
            out.push_str("[REDACTED_TOKEN]");
            rest = &after[tail_len..];
        } else {
            out.push_str(prefix);
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

fn redact_home_segment(input: &str, marker: &str, replacement: &str, sep: char) -> String {
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    while let Some(pos) = rest.find(marker) {
        out.push_str(&rest[..pos]);
        let after = &rest[pos + marker.len()..];
        if let Some(end) =
            after.find(|c: char| c == sep || c.is_whitespace() || matches!(c, '"' | '\'' | ')'))
            && end > 0
        {
            out.push_str(replacement);
            rest = &after[end..];
            continue;
        }
        out.push_str(marker);
        rest = after;
    }
    out.push_str(rest);
    out
}

/// 脱敏本地用户名路径与常见 API/GitHub 令牌，避免反馈日志泄露隐私。
pub(crate) fn scrub_sensitive_text(input: &str) -> String {
    let mut s = redact_home_segment(input, r":\Users\", r":\Users\%USER%", '\\');
    s = redact_home_segment(&s, ":/Users/", ":/Users/%USER%", '/');
    s = redact_home_segment(&s, "/home/", "/home/$USER", '/');
    s = redact_home_segment(&s, "/Users/", "/Users/$USER", '/');
    for (prefix, min_tail) in [
        ("github_pat_", 16),
        ("ghp_", 16),
        ("gho_", 16),
        ("AIza", 16),
        ("sk-", 16),
    ] {
        s = redact_token_prefix(&s, prefix, min_tail);
    }
    s
}

fn build_client(no_proxy: bool) -> Result<reqwest::Client, ApiError> {
    let mut b = reqwest::Client::builder()
        .timeout(Duration::from_secs(REQUEST_TIMEOUT_SECS))
        .user_agent(format!("Unilang/{}", env!("CARGO_PKG_VERSION")));
    if no_proxy {
        b = b.no_proxy();
    }
    b.build().map_err(|e| {
        ApiError(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("初始化网络客户端失败：{e}"),
        )
    })
}

async fn post_json_direct_then_proxy(url: &str, body: &Value) -> Result<(u16, String), ApiError> {
    let direct = build_client(true)?;
    let resp = match direct
        .post(url)
        .header("X-Feedback-App", FEEDBACK_APP_ID)
        .json(body)
        .send()
        .await
    {
        Ok(r) => r,
        Err(direct_err) => {
            let proxied = build_client(false)?;
            proxied
                .post(url)
                .header("X-Feedback-App", FEEDBACK_APP_ID)
                .json(body)
                .send()
                .await
                .map_err(|proxy_err| {
                    ApiError(
                        StatusCode::BAD_GATEWAY,
                        format!("无法连接反馈网关（直连：{direct_err}；代理：{proxy_err}）"),
                    )
                })?
        }
    };
    let status = resp.status().as_u16();
    let text = resp.text().await.map_err(|e| {
        ApiError(
            StatusCode::BAD_GATEWAY,
            format!("读取反馈网关响应失败：{e}"),
        )
    })?;
    Ok((status, text))
}

async fn get_direct_then_proxy(url: &str) -> Result<(u16, String), ApiError> {
    let direct = build_client(true)?;
    let resp = match direct
        .get(url)
        .header("X-Feedback-App", FEEDBACK_APP_ID)
        .send()
        .await
    {
        Ok(r) => r,
        Err(direct_err) => {
            let proxied = build_client(false)?;
            proxied
                .get(url)
                .header("X-Feedback-App", FEEDBACK_APP_ID)
                .send()
                .await
                .map_err(|proxy_err| {
                    ApiError(
                        StatusCode::BAD_GATEWAY,
                        format!("查询反馈状态失败（直连：{direct_err}；代理：{proxy_err}）"),
                    )
                })?
        }
    };
    let status = resp.status().as_u16();
    let text = resp
        .text()
        .await
        .map_err(|e| ApiError(StatusCode::BAD_GATEWAY, format!("读取状态响应失败：{e}")))?;
    Ok((status, text))
}

fn is_valid_receipt_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

pub(crate) async fn feedback_submit(
    axum::extract::State(st): S,
    Json(req): Json<FeedbackSubmitRequest>,
) -> R<Value> {
    let title = scrub_sensitive_text(req.title.trim());
    if title.chars().count() < 2 {
        return Err(ApiError(
            StatusCode::BAD_REQUEST,
            "反馈标题至少需要 2 个字符".into(),
        ));
    }
    let category = match req.category.trim().to_ascii_lowercase().as_str() {
        "feature" | "suggestion" => "feature",
        "question" => "question",
        _ => "bug",
    };
    let description = scrub_sensitive_text(req.description.trim());
    let diagnostics = scrub_sensitive_text(req.diagnostics.trim());
    let screenshots: Vec<String> = req
        .screenshots_b64
        .into_iter()
        .filter(|s| !s.trim().is_empty() && s.len() <= MAX_SINGLE_SHOT_CHARS)
        .take(MAX_SCREENSHOTS)
        .collect();

    let channel = if st.server_mode { "server" } else { "desktop" };
    let payload = json!({
        "app": FEEDBACK_APP_ID,
        "category": category,
        "title": title,
        "description": description,
        "app_version": env!("CARGO_PKG_VERSION"),
        "channel": channel,
        "os": format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
        "locale": if req.locale.trim().is_empty() { "zh" } else { req.locale.trim() },
        "diagnostics": diagnostics,
        "screenshots_b64": screenshots,
        "force_create": req.force_create,
    });

    let url = format!("{}/submit", resolve_endpoint());
    let (status, text) = post_json_direct_then_proxy(&url, &payload).await?;
    let parsed: Value =
        serde_json::from_str(&text).unwrap_or_else(|_| json!({ "ok": false, "error": text }));
    if status >= 400 {
        let msg = parsed
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("反馈提交失败")
            .to_owned();
        let sc = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
        return Err(ApiError(sc, msg));
    }
    Ok(Json(parsed))
}

pub(crate) async fn feedback_status(Path(id): Path<String>) -> R<Value> {
    let trimmed = id.trim();
    if !is_valid_receipt_id(trimmed) {
        return Err(ApiError(StatusCode::BAD_REQUEST, "无效的反馈单号".into()));
    }
    let url = format!("{}/status/{FEEDBACK_APP_ID}/{trimmed}", resolve_endpoint());
    let (status, text) = get_direct_then_proxy(&url).await?;
    let parsed: Value =
        serde_json::from_str(&text).unwrap_or_else(|_| json!({ "ok": false, "error": text }));
    if status >= 400 {
        let msg = parsed
            .get("error")
            .and_then(Value::as_str)
            .unwrap_or("未找到该反馈记录")
            .to_owned();
        let sc = StatusCode::from_u16(status).unwrap_or(StatusCode::BAD_GATEWAY);
        return Err(ApiError(sc, msg));
    }
    Ok(Json(parsed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrub_redacts_paths_and_tokens() {
        let raw = r"Error at C:\Users\MuMu\AppData\Local\Unilang and /home/alice/mods with ghp_1234567890abcdef123456 and AIzaSyDummyKey1234567890";
        let clean = scrub_sensitive_text(raw);
        assert!(!clean.contains("MuMu"), "clean={clean}");
        assert!(!clean.contains("alice"), "clean={clean}");
        assert!(!clean.contains("ghp_123456"), "clean={clean}");
        assert!(!clean.contains("AIzaSyDummy"), "clean={clean}");
        assert!(clean.contains(r"C:\Users\%USER%\AppData"));
        assert!(clean.contains("/home/$USER/mods"));
        assert!(clean.contains("[REDACTED_TOKEN]"));
    }

    #[test]
    fn receipt_id_validation() {
        assert!(is_valid_receipt_id("FB-MXRETBYZ-3FBF"));
        assert!(!is_valid_receipt_id(""));
        assert!(!is_valid_receipt_id("../etc/passwd"));
    }
}
