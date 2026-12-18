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

/// 脱敏用户目录名：按宿主路径语义匹配，不枚举字面形态。
///
/// Windows 路径大小写不敏感、两种分隔符等价，盘符任意，用户名可含空格
/// （取到下一个分隔符为止）；UNC `\\server\Users\<name>` 同理。POSIX
/// 路径大小写敏感，只认 `/home/` 与 `/Users/` 的确切形态，避免误伤
/// URL 里的 `/users/` 段。
fn redact_user_paths(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = String::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        let rest = &input[i..];
        // Windows 盘符路径：C:\Users\<name> / c:/users/<name> 等任意组合。
        let drive_users = bytes.len() - i >= 9
            && bytes[i].is_ascii_alphabetic()
            && bytes[i + 1] == b':'
            && matches!(bytes[i + 2], b'\\' | b'/')
            && rest
                .get(3..8)
                .is_some_and(|u| u.eq_ignore_ascii_case("users"))
            && matches!(bytes[i + 8], b'\\' | b'/');
        // UNC 路径：\\server\Users\<name>。
        let unc_users_len = if let Some(after) = rest.strip_prefix("\\\\") {
            after.find('\\').and_then(|sep| {
                let tail = &after[sep + 1..];
                (tail.len() > 6
                    && tail
                        .get(..5)
                        .is_some_and(|u| u.eq_ignore_ascii_case("users"))
                    && matches!(tail.as_bytes()[5], b'\\' | b'/'))
                .then_some(2 + sep + 1 + 6)
            })
        } else {
            None
        };
        let (prefix_len, marker) = if drive_users {
            (9, "%USER%")
        } else if let Some(len) = unc_users_len {
            (len, "%USER%")
        } else if rest.starts_with("/home/") {
            (6, "$USER")
        } else if rest.starts_with("/Users/") {
            (7, "$USER")
        } else {
            (0, "")
        };
        if prefix_len > 0 {
            let name = &rest[prefix_len..];
            let name_len = name
                .find(['\\', '/', '"', '\'', ')', ']', '\n'])
                .unwrap_or(name.len());
            if name_len > 0 {
                out.push_str(&rest[..prefix_len]);
                out.push_str(marker);
                i += prefix_len + name_len;
                continue;
            }
        }
        let ch = rest.chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// 脱敏本地用户名路径与常见凭据形态，避免反馈日志泄露隐私。
/// 凭据部分与日志/诊断包共用 `diag::redact`，避免两处清单不一致漏检。
pub(crate) fn scrub_sensitive_text(input: &str) -> String {
    crate::diag::redact(&redact_user_paths(input))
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
    fn scrub_covers_path_and_credential_forms() {
        let secret = "SECRETVALUE123456";
        for raw in [
            r"err c:\users\bobsmith\AppData\Local".to_string(),
            r"err C:/Users/bobsmith/AppData".to_string(),
            r"err C:\Users\Bob Smith\AppData\Local".to_string(),
            r"err \\fileserver\Users\bobsmith\mods".to_string(),
            format!("api_key={secret}"),
            format!("Authorization: Basic {secret}"),
            format!("DeepL-Auth-Key {secret}:fx"),
        ] {
            let clean = scrub_sensitive_text(&raw);
            assert!(!clean.contains("bobsmith"), "raw={raw} clean={clean}");
            assert!(!clean.contains("Smith"), "raw={raw} clean={clean}");
            assert!(!clean.contains(secret), "raw={raw} clean={clean}");
        }
    }

    #[test]
    fn scrub_keeps_healthy_text() {
        let raw = r"mod at D:\SteamLibrary\steamapps\workshop\content\233860\123 failed, token expired";
        assert_eq!(scrub_sensitive_text(raw), raw);
    }

    #[test]
    fn receipt_id_validation() {
        assert!(is_valid_receipt_id("FB-MXRETBYZ-3FBF"));
        assert!(!is_valid_receipt_id(""));
        assert!(!is_valid_receipt_id("../etc/passwd"));
    }
}
