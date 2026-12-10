//! Steam Web API：`ISteamRemoteStorage/GetPublishedFileDetails`（免 key，L1 信号）。

use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Details {
    pub id: u64,
    /// `false` 表示条目不存在、已删除或不公开。
    pub found: bool,
    pub title: Option<String>,
    pub description: Option<String>,
    pub time_updated: Option<i64>,
    pub app_id: Option<u32>,
    pub file_size: Option<u64>,
}

#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    #[error("网络错误：{0}")]
    Network(String),
    #[error("Steam 返回 HTTP {0}")]
    Status(u16),
    #[error("返回内容无法解析：{0}")]
    Bad(String),
}

pub const DEFAULT_BASE: &str = "https://api.steampowered.com";
pub const DEFAULT_STORE_BASE: &str = "https://store.steampowered.com";

/// 清理 Steam 商店简介里的简单 HTML 标签与常见实体并压缩空白。
fn strip_html(raw: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(raw.len().min(max_chars * 4));
    let mut in_tag = false;
    for ch in raw.chars() {
        match ch {
            '<' => in_tag = true,
            '>' if in_tag => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    let cleaned = out
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let mut clipped: String = cleaned.chars().take(max_chars).collect();
    if cleaned.chars().count() > max_chars {
        clipped.push('…');
    }
    clipped
}

/// 从 Steam 商店公开接口拉取游戏官方名称与简短介绍（免 key，优先简体中文，缺省回退英文）。
pub async fn store_app_brief(store_base: &str, appid: u32) -> Result<String, ApiError> {
    let client = shared_client();
    for lang in ["schinese", "english"] {
        let url = format!(
            "{}/api/appdetails?appids={appid}&l={lang}",
            store_base.trim_end_matches('/')
        );
        let resp = client
            .get(&url)
            .send()
            .await
            .map_err(|e| ApiError::Network(e.to_string()))?;
        if !resp.status().is_success() {
            return Err(ApiError::Status(resp.status().as_u16()));
        }
        let v: Value = resp
            .json()
            .await
            .map_err(|e| ApiError::Bad(e.to_string()))?;
        let entry = &v[appid.to_string()];
        if entry["success"].as_bool() != Some(true) {
            continue;
        }
        let data = &entry["data"];
        let name = data["name"].as_str().unwrap_or("").trim();
        let short = data["short_description"]
            .as_str()
            .map(|s| strip_html(s, 360))
            .unwrap_or_default();
        if !short.is_empty() {
            return Ok(if name.is_empty() {
                short
            } else {
                format!("{name}：{short}")
            });
        }
    }
    Err(ApiError::Bad(format!(
        "Steam 商店未找到 appid={appid} 的官方简介"
    )))
}

fn num<T: std::str::FromStr>(v: &Value) -> Option<T> {
    match v {
        Value::Number(n) => n.to_string().parse().ok(),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

/// 清理 Steam 工坊简介中的 BBCode 标签（`[h1]`、`[b]`、`[url=...]` 等）并压缩空白，截断到指定字数。
pub fn strip_bbcode(raw: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(raw.len().min(max_chars * 4));
    let mut in_tag = false;
    for ch in raw.chars() {
        match ch {
            '[' => in_tag = true,
            ']' if in_tag => {
                in_tag = false;
                out.push(' ');
            }
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    let cleaned = out
        .replace("\r\n", "\n")
        .lines()
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join("\n");
    let mut clipped: String = cleaned.chars().take(max_chars).collect();
    if cleaned.chars().count() > max_chars {
        clipped.push('…');
    }
    clipped
}

fn shared_client() -> reqwest::Client {
    static SHARED: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    SHARED
        .get_or_init(|| {
            reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(30))
                .build()
                .expect("Steam HTTP 客户端构建失败")
        })
        .clone()
}

/// 批量查询条目详情，每次请求最多 100 个。
pub async fn published_file_details(base: &str, ids: &[u64]) -> Result<Vec<Details>, ApiError> {
    let client = shared_client();
    let mut out = Vec::with_capacity(ids.len());
    for chunk in ids.chunks(100) {
        let mut form: Vec<(String, String)> = vec![("itemcount".into(), chunk.len().to_string())];
        for (i, id) in chunk.iter().enumerate() {
            form.push((format!("publishedfileids[{i}]"), id.to_string()));
        }
        let resp = client
            .post(format!(
                "{}/ISteamRemoteStorage/GetPublishedFileDetails/v1/",
                base.trim_end_matches('/')
            ))
            .form(&form)
            .send()
            .await
            .map_err(|e| ApiError::Network(e.to_string()))?;
        if !resp.status().is_success() {
            return Err(ApiError::Status(resp.status().as_u16()));
        }
        let v: Value = resp
            .json()
            .await
            .map_err(|e| ApiError::Bad(e.to_string()))?;
        let list = v["response"]["publishedfiledetails"]
            .as_array()
            .ok_or_else(|| ApiError::Bad("缺少 response.publishedfiledetails".into()))?;
        for d in list {
            let id = num(&d["publishedfileid"])
                .ok_or_else(|| ApiError::Bad("缺少 publishedfileid".into()))?;
            out.push(Details {
                id,
                found: num::<i64>(&d["result"]) == Some(1),
                title: d["title"].as_str().map(str::to_owned),
                description: d["description"].as_str().map(str::to_owned),
                time_updated: num(&d["time_updated"]),
                app_id: num(&d["consumer_app_id"]),
                file_size: num(&d["file_size"]),
            });
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{body_string_contains, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[tokio::test]
    async fn parses_found_and_missing() {
        let s = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/ISteamRemoteStorage/GetPublishedFileDetails/v1/"))
            .and(body_string_contains("itemcount=2"))
            .and(body_string_contains("publishedfileids%5B1%5D=2"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "response": {"result": 1, "resultcount": 2, "publishedfiledetails": [
                    {"publishedfileid": "1", "result": 1, "title": "Mod A", "time_updated": 1783211824,
                     "consumer_app_id": 602960, "file_size": "123"},
                    {"publishedfileid": "2", "result": 9}
                ]}
            })))
            .mount(&s)
            .await;
        let d = published_file_details(&s.uri(), &[1, 2]).await.unwrap();
        assert_eq!(d[0].title.as_deref(), Some("Mod A"));
        assert_eq!(
            (d[0].time_updated, d[0].app_id, d[0].file_size),
            (Some(1783211824), Some(602960), Some(123))
        );
        assert!(d[0].found && !d[1].found);
    }
}
