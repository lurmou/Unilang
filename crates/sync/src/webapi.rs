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
    // 单遍解码（与机翻侧共用 core 实现）：&amp;lt; 只解成字面 &lt;，
    // 顺序 replace 链会双重解码；数字实体（&#39;）与 &apos; 一并覆盖。
    let decoded = unilang_core::entities::html_unescape(&out);
    let cleaned = decoded.split_whitespace().collect::<Vec<_>>().join(" ");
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

/// Steam 实际支持的 BBCode 标签名（小写）。不在表内的 `[...]` 是简介正文
/// （如 `[WIP]`、`[E]` 按键提示、`[1]` 编号），必须原样保留，不能当标签吃掉。
const BBCODE_TAGS: &[&str] = &[
    "h1", "h2", "h3", "b", "i", "u", "strike", "spoiler", "noparse", "url", "img", "list",
    "olist", "quote", "code", "table", "tr", "th", "td", "previewyoutube", "previewimg",
    "screenshot", "pullquote", "hr",
];

/// 内容是媒体地址/编号而非正文的标签：连内容一起丢弃，否则横幅 URL 会
/// 占掉简介的字数预算。找不到闭合标签时只丢标签本身，不吞后文。
const BBCODE_MEDIA_TAGS: &[&str] = &["img", "previewyoutube", "previewimg", "screenshot"];

/// 解析 `[...]` 内部：返回 (是否闭合标签, 小写标签名)；不是已知标签返回 None。
fn bbcode_tag(inner: &str) -> Option<(bool, String)> {
    if inner == "*" {
        return Some((false, "*".into()));
    }
    let (closing, rest) = match inner.strip_prefix('/') {
        Some(r) => (true, r),
        None => (false, inner),
    };
    let name_end = rest
        .find(|c: char| !c.is_ascii_alphanumeric())
        .unwrap_or(rest.len());
    let (name, param) = rest.split_at(name_end);
    if name.is_empty() || !(param.is_empty() || param.starts_with('=')) {
        return None;
    }
    let name = name.to_ascii_lowercase();
    BBCODE_TAGS.contains(&name.as_str()).then_some((closing, name))
}

/// 清理 Steam 工坊简介中的 BBCode 标签（`[h1]`、`[b]`、`[url=...]` 等）并压缩空白，截断到指定字数。
/// 只剥已知标签；未知括号与未闭合的 `[` 按正文字面保留，`[noparse]` 内容原样保留。
pub fn strip_bbcode(raw: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(raw.len().min(max_chars * 4));
    let lower = raw.to_ascii_lowercase();
    let mut rest = raw;
    let mut rest_lower = lower.as_str();
    while let Some(open) = rest.find('[') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let Some(close) = after.find(']') else {
            // 未闭合的 `[` 是正文，连同后文原样保留。
            out.push_str(&rest[open..]);
            rest = "";
            break;
        };
        let Some((closing, name)) = bbcode_tag(&after[..close]) else {
            out.push('[');
            rest = after;
            rest_lower = &rest_lower[open + 1..];
            continue;
        };
        let tail = &after[close + 1..];
        let tail_lower = &rest_lower[open + 1 + close + 1..];
        out.push(' ');
        if !closing && name == "noparse" {
            // noparse 内容在 Steam 上字面显示，不再剥里面的标签。
            match tail_lower.find("[/noparse]") {
                Some(end) => {
                    out.push_str(&tail[..end]);
                    out.push(' ');
                    rest = &tail[end + "[/noparse]".len()..];
                    rest_lower = &tail_lower[end + "[/noparse]".len()..];
                }
                None => {
                    out.push_str(tail);
                    rest = "";
                }
            }
        } else if !closing && BBCODE_MEDIA_TAGS.contains(&name.as_str()) {
            let close_tag = format!("[/{name}]");
            match tail_lower.find(&close_tag) {
                Some(end) => {
                    rest = &tail[end + close_tag.len()..];
                    rest_lower = &tail_lower[end + close_tag.len()..];
                }
                None => {
                    rest = tail;
                    rest_lower = tail_lower;
                }
            }
        } else {
            rest = tail;
            rest_lower = tail_lower;
        }
    }
    out.push_str(rest);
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


    #[test]
    fn strip_html_decodes_entities_once() {
        // 健康形态：标签剥掉、常见实体解码、空白压缩。
        assert_eq!(
            strip_html("<p>Tom &amp; Jerry</p> &quot;hi&quot;", 400),
            "Tom & Jerry \"hi\""
        );
        assert_eq!(strip_html("Use &lt;b&gt; tag", 400), "Use <b> tag");
        // 双重转义只解一层：作者字面写下的 &lt; 不能变成 <。
        assert_eq!(
            strip_html("Write &amp;lt;b&amp;gt; literally", 400),
            "Write &lt;b&gt; literally"
        );
        assert_eq!(
            strip_html("Say &amp;quot;hi&amp;quot;", 400),
            "Say &quot;hi&quot;"
        );
        assert_eq!(strip_html("a&amp;nbsp;b", 400), "a&nbsp;b");
        // 数字实体与 &apos; 同样解码；未知实体与裸 & 原样保留。
        assert_eq!(
            strip_html("It&#39;s &apos;fine&apos; &#x27;ok&#x27;", 400),
            "It's 'fine' 'ok'"
        );
        assert_eq!(strip_html("R&D &foo; co", 400), "R&D &foo; co");
    }

    #[test]
    fn strip_bbcode_keeps_literal_brackets() {
        // 字面括号不是标签：状态标记、按键提示、编号、数组下标都保留。
        assert_eq!(
            strip_bbcode("[h1]Features[/h1] Adds [guns] and [armor]", 400),
            "Features Adds [guns] and [armor]"
        );
        assert_eq!(
            strip_bbcode("[WIP] New mod, see [1], press [E], a[0]", 400),
            "[WIP] New mod, see [1], press [E], a[0]"
        );
        // 未闭合的 `[` 不吞后文；未知带参括号同样保留。
        assert_eq!(
            strip_bbcode("Unclosed [b bold and [note=x] after", 400),
            "Unclosed [b bold and [note=x] after"
        );
        // 健康形态：已知标签（含大写、带参、列表项）照常剥掉，正文保留。
        assert_eq!(
            strip_bbcode("[B]Bold[/B] [url=https://x]link[/url] [*] item", 400),
            "Bold link item"
        );
        assert_eq!(
            strip_bbcode("[quote=Author]quoted[/quote] [spoiler]s[/spoiler]", 400),
            "quoted s"
        );
        // noparse 内容字面保留；媒体标签连 URL 一起丢，不占字数。
        assert_eq!(
            strip_bbcode("[noparse][b]literal[/b][/noparse] end", 400),
            "[b]literal[/b] end"
        );
        assert_eq!(
            strip_bbcode("[img]https://x/banner.png[/img]Real text", 400),
            "Real text"
        );
        assert_eq!(
            strip_bbcode("[previewyoutube=abc;left][/previewyoutube]Text", 400),
            "Text"
        );
        // 媒体标签未闭合时只丢标签，不吞后文。
        assert_eq!(strip_bbcode("[img]orphan text", 400), "orphan text");
        // 无括号的普通简介原样保留（空白压缩除外）。
        assert_eq!(strip_bbcode("Plain  description", 400), "Plain description");
    }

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
