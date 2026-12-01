//! Steam Web API：`ISteamRemoteStorage/GetPublishedFileDetails`（免 key，L1 信号）。

use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Details {
    pub id: u64,
    /// `false` 表示条目不存在、已删除或不公开。
    pub found: bool,
    pub title: Option<String>,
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

fn num<T: std::str::FromStr>(v: &Value) -> Option<T> {
    match v {
        Value::Number(n) => n.to_string().parse().ok(),
        Value::String(s) => s.parse().ok(),
        _ => None,
    }
}

/// 批量查询条目详情，每次请求最多 100 个。
pub async fn published_file_details(base: &str, ids: &[u64]) -> Result<Vec<Details>, ApiError> {
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(30))
        .build()
        .map_err(|e| ApiError::Network(e.to_string()))?;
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
