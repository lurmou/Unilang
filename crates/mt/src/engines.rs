//! 传统机翻引擎：DeepL、微软、Google、腾讯、百度。
//!
//! 每个引擎的 `base_url` 可配置（测试时指向本地 mock 服务）。

use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::engine::{Batch, Engine, EngineError, EngineKind, classify};
use crate::mask::{MaskStyle, html_unescape};

fn client() -> reqwest::Client {
    static SHARED: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    SHARED
        .get_or_init(|| {
            reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(60))
                .user_agent(concat!("Unilang/", env!("CARGO_PKG_VERSION")))
                .build()
                .expect("HTTP 客户端构建失败")
        })
        .clone()
}

fn bad(msg: impl Into<String>) -> EngineError {
    EngineError::BadResponse(msg.into())
}

/// 引擎基地址规范化（与大模型侧 `normalize_base_url` 同口径）：去首尾空白与
/// 尾斜杠，否则拼路径时出现 `//v2/translate` 这类双斜杠（部分代理/网关
/// 不做路径归一会 404），指纹侧早已把尾斜杠视为同一端点，请求侧须一致。
/// 空字符串视为未填，回退官方默认端点，而不是拼出相对路径请求。
fn clean_base(base_url: Option<String>, default: &str) -> String {
    base_url
        .map(|u| u.trim().trim_end_matches('/').to_owned())
        .filter(|u| !u.is_empty())
        .unwrap_or_else(|| default.to_owned())
}

/// 翻译缓存指纹：自定义端点（代理/自建兼容服务）与官方端点译文来源不同，
/// 不得共用缓存，端点与地域须进指纹；官方默认端点保持旧指纹（地域不改变官方
/// 服务的译文），存量缓存不失效。id 与密钥不影响译文，不进指纹。
/// 尾斜杠与无尾斜杠是同一端点。
fn endpoint_fingerprint(kind: &str, base_url: &str, region: Option<&str>) -> String {
    let base = base_url.trim_end_matches('/');
    let official: &[&str] = match kind {
        "deepl" => &["https://api.deepl.com", "https://api-free.deepl.com"],
        "microsoft" => &["https://api.cognitive.microsofttranslator.com"],
        "google-v2" => &["https://translation.googleapis.com"],
        "tencent-tmt" => &["https://tmt.tencentcloudapi.com"],
        "baidu" => &["https://fanyi-api.baidu.com"],
        _ => &[],
    };
    if official.contains(&base) {
        kind.to_owned()
    } else {
        format!("{kind}\u{1f}{base}\u{1f}{}", region.unwrap_or(""))
    }
}

// ───────────────────────────── DeepL ─────────────────────────────

pub struct DeepL {
    pub id: String,
    pub key: String,
    pub base_url: String,
    http: reqwest::Client,
}

impl DeepL {
    /// 免费版密钥以 `:fx` 结尾，默认走 api-free 域名。
    pub fn new(id: &str, key: String, base_url: Option<String>) -> DeepL {
        let default = if key.ends_with(":fx") {
            "https://api-free.deepl.com"
        } else {
            "https://api.deepl.com"
        };
        let base = clean_base(base_url, default);
        DeepL {
            id: id.into(),
            key,
            base_url: base,
            http: client(),
        }
    }

    fn lang(tag: &str, target: bool) -> String {
        match tag {
            "zh-Hans" if target => "ZH-HANS".into(),
            "zh-Hant" if target => "ZH-HANT".into(),
            "zh-Hans" | "zh-Hant" => "ZH".into(),
            "en" if target => "EN-US".into(),
            // DeepL 目标语的葡萄牙语变体是 target-only 代码：pt-BR 必须原样保留，
            // 规范标签 pt 表示欧洲葡萄牙语（core::lang 把 pt-PT 归一为 pt），对应 PT-PT。
            // 两者都切成 PT 会落到「未指定变体」的兼容代码，译文变体不受控。
            "pt-BR" if target => "PT-BR".into(),
            "pt" if target => "PT-PT".into(),
            t => t.split('-').next().unwrap_or(t).to_ascii_uppercase(),
        }
    }
}

#[async_trait(?Send)]
impl Engine for DeepL {
    fn id(&self) -> &str {
        &self.id
    }
    fn kind(&self) -> EngineKind {
        EngineKind::Mt
    }
    fn mask_style(&self) -> MaskStyle {
        MaskStyle::XmlTag
    }
    fn fingerprint(&self) -> String {
        endpoint_fingerprint("deepl", &self.base_url, None)
    }
    async fn translate(&self, b: &Batch) -> Result<Vec<String>, EngineError> {
        let body = json!({
            "text": b.texts,
            "source_lang": Self::lang(&b.source_lang, false),
            "target_lang": Self::lang(&b.target_lang, true),
            "tag_handling": "xml",
            "tag_handling_version": "v2",
        });
        let resp = self
            .http
            .post(format!("{}/v2/translate", self.base_url))
            .header("Authorization", format!("DeepL-Auth-Key {}", self.key))
            .json(&body)
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(classify(resp, &[456]).await);
        }
        let v: Value = resp.json().await?;
        v["translations"]
            .as_array()
            .ok_or_else(|| bad("缺少 translations"))?
            .iter()
            .map(|t| {
                t["text"]
                    .as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| bad("缺少 text"))
            })
            .collect()
    }
}

// ───────────────────────────── 微软 ─────────────────────────────

pub struct Microsoft {
    pub id: String,
    pub key: String,
    pub region: Option<String>,
    pub base_url: String,
    http: reqwest::Client,
}

impl Microsoft {
    pub fn new(
        id: &str,
        key: String,
        region: Option<String>,
        base_url: Option<String>,
    ) -> Microsoft {
        Microsoft {
            id: id.into(),
            key,
            region,
            base_url: clean_base(
                base_url,
                "https://api.cognitive.microsofttranslator.com",
            ),
            http: client(),
        }
    }
}

#[async_trait(?Send)]
impl Engine for Microsoft {
    fn id(&self) -> &str {
        &self.id
    }
    fn kind(&self) -> EngineKind {
        EngineKind::Mt
    }
    fn mask_style(&self) -> MaskStyle {
        MaskStyle::XmlTag
    }
    fn fingerprint(&self) -> String {
        endpoint_fingerprint("microsoft", &self.base_url, self.region.as_deref())
    }
    fn max_batch(&self) -> usize {
        100
    }
    async fn translate(&self, b: &Batch) -> Result<Vec<String>, EngineError> {
        let body: Vec<Value> = b.texts.iter().map(|t| json!({ "Text": t })).collect();
        let mut req = self
            .http
            .post(format!("{}/translate", self.base_url))
            .query(&[
                ("api-version", "3.0"),
                ("from", &b.source_lang),
                ("to", &b.target_lang),
                ("textType", "html"),
            ])
            .header("Ocp-Apim-Subscription-Key", &self.key)
            .json(&body);
        if let Some(r) = &self.region {
            req = req.header("Ocp-Apim-Subscription-Region", r);
        }
        let resp = req.send().await?;
        if !resp.status().is_success() {
            // 微软的免费层额度用完返回 403（错误码 403001），与鉴权失败同码：看正文区分。
            let status = resp.status().as_u16();
            let e = classify(resp, &[]).await;
            if let EngineError::Auth(body) = &e
                && status == 403
                && (body.contains("403001") || body.to_lowercase().contains("quota"))
            {
                return Err(EngineError::Quota(body.clone()));
            }
            return Err(e);
        }
        let v: Value = resp.json().await?;
        v.as_array()
            .ok_or_else(|| bad("返回不是数组"))?
            .iter()
            .map(|item| {
                item["translations"][0]["text"]
                    .as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| bad("缺少 translations[0].text"))
            })
            .collect()
    }
}

// ───────────────────────────── Google ─────────────────────────────

pub struct Google {
    pub id: String,
    pub key: String,
    pub base_url: String,
    http: reqwest::Client,
}

impl Google {
    pub fn new(id: &str, key: String, base_url: Option<String>) -> Google {
        Google {
            id: id.into(),
            key,
            base_url: clean_base(base_url, "https://translation.googleapis.com"),
            http: client(),
        }
    }

    fn lang(tag: &str) -> &str {
        match tag {
            "zh-Hans" => "zh-CN",
            "zh-Hant" => "zh-TW",
            t => t,
        }
    }
}

#[async_trait(?Send)]
impl Engine for Google {
    fn id(&self) -> &str {
        &self.id
    }
    fn kind(&self) -> EngineKind {
        EngineKind::Mt
    }
    fn mask_style(&self) -> MaskStyle {
        MaskStyle::XmlTag
    }
    fn fingerprint(&self) -> String {
        endpoint_fingerprint("google-v2", &self.base_url, None)
    }
    fn max_batch(&self) -> usize {
        100
    }
    async fn translate(&self, b: &Batch) -> Result<Vec<String>, EngineError> {
        let body = json!({
            "q": b.texts,
            "source": Self::lang(&b.source_lang),
            "target": Self::lang(&b.target_lang),
            "format": "html",
        });
        let resp = self
            .http
            .post(format!("{}/language/translate/v2", self.base_url))
            .query(&[("key", &self.key)])
            .json(&body)
            .send()
            .await?;
        if !resp.status().is_success() {
            let e = classify(resp, &[]).await;
            let body = body_of(&e);
            if ["dailyLimitExceeded", "quotaExceeded", "Limit Exceeded"]
                .iter()
                .any(|k| body.contains(k))
            {
                return Err(EngineError::Quota(body));
            }
            return Err(e);
        }
        let v: Value = resp.json().await?;
        v["data"]["translations"]
            .as_array()
            .ok_or_else(|| bad("缺少 data.translations"))?
            .iter()
            .map(|t| {
                // HTML 模式下 Google 会把文本里的引号等转成实体；遮罩还原时统一反转义。
                t["translatedText"]
                    .as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| bad("缺少 translatedText"))
            })
            .collect()
    }
}

fn body_of(e: &EngineError) -> String {
    match e {
        EngineError::Auth(b) | EngineError::Quota(b) => b.clone(),
        EngineError::Server { body, .. } | EngineError::Client { body, .. } => body.clone(),
        _ => String::new(),
    }
}

// ───────────────────────────── 腾讯 ─────────────────────────────

pub struct Tencent {
    pub id: String,
    pub secret_id: String,
    pub secret_key: String,
    pub region: String,
    pub base_url: String,
    host: String,
    http: reqwest::Client,
}

type HmacSha256 = Hmac<Sha256>;

fn hmac(key: &[u8], msg: &str) -> Vec<u8> {
    let mut m = HmacSha256::new_from_slice(key).expect("HMAC 接受任意长度密钥");
    m.update(msg.as_bytes());
    m.finalize().into_bytes().to_vec()
}

fn sha256_hex(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))
}

/// 当前 UTC 月份 `YYYY-MM`，配额账本按它分月。
pub fn utc_month_now() -> String {
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    utc_date(ts)[..7].to_owned()
}

/// Unix 时间戳 → UTC 日期 `YYYY-MM-DD`（Howard Hinnant 的 civil_from_days）。
pub fn utc_date(ts: i64) -> String {
    let z = ts.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

/// 腾讯云 API 3.0 的 TC3-HMAC-SHA256 签名，返回 Authorization 头。
pub fn tc3_authorization(
    secret_id: &str,
    secret_key: &str,
    host: &str,
    action: &str,
    payload: &str,
    ts: i64,
) -> String {
    let service = "tmt";
    let canonical_headers = format!(
        "content-type:application/json; charset=utf-8\nhost:{host}\nx-tc-action:{}\n",
        action.to_ascii_lowercase()
    );
    let signed_headers = "content-type;host;x-tc-action";
    let canonical_request = format!(
        "POST\n/\n\n{canonical_headers}\n{signed_headers}\n{}",
        sha256_hex(payload)
    );
    let date = utc_date(ts);
    let scope = format!("{date}/{service}/tc3_request");
    let to_sign = format!(
        "TC3-HMAC-SHA256\n{ts}\n{scope}\n{}",
        sha256_hex(&canonical_request)
    );
    let k_date = hmac(format!("TC3{secret_key}").as_bytes(), &date);
    let k_service = hmac(&k_date, service);
    let k_signing = hmac(&k_service, "tc3_request");
    let signature = hex::encode(hmac(&k_signing, &to_sign));
    format!(
        "TC3-HMAC-SHA256 Credential={secret_id}/{scope}, SignedHeaders={signed_headers}, Signature={signature}"
    )
}

impl Tencent {
    pub fn new(
        id: &str,
        secret_id: String,
        secret_key: String,
        region: Option<String>,
        base_url: Option<String>,
    ) -> Tencent {
        let base = clean_base(base_url, "https://tmt.tencentcloudapi.com");
        // Host 头与 TC3 签名里的 host 必须是 authority 本身：scheme 大小写
        // 不敏感，路径/查询/userinfo 都不属于 host。旧写法只剥小写 scheme，
        // `HTTPS://…` 或带路径前缀的代理地址会把整段塞进 Host 头，签名必错。
        let authority = base
            .split_once("://")
            .map_or(base.as_str(), |(_, rest)| rest)
            .split(['/', '?', '#'])
            .next()
            .unwrap_or("");
        let host = authority
            .rsplit('@')
            .next()
            .unwrap_or(authority)
            .to_owned();
        Tencent {
            id: id.into(),
            secret_id,
            secret_key,
            region: region.unwrap_or_else(|| "ap-guangzhou".into()),
            base_url: base,
            host,
            http: client(),
        }
    }

    fn lang(tag: &str) -> &str {
        match tag {
            "zh-Hans" => "zh",
            "zh-Hant" => "zh-TW",
            // 腾讯云机器翻译只有 pt，没有 pt-BR 变体代码。
            "pt-BR" => "pt",
            t => t,
        }
    }
}

#[async_trait(?Send)]
impl Engine for Tencent {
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
        endpoint_fingerprint("tencent-tmt", &self.base_url, Some(&self.region))
    }
    fn max_batch(&self) -> usize {
        30
    }
    async fn translate(&self, b: &Batch) -> Result<Vec<String>, EngineError> {
        let action = "TextTranslateBatch";
        let payload = json!({
            "Source": Self::lang(&b.source_lang),
            "Target": Self::lang(&b.target_lang),
            "ProjectId": 0,
            "SourceTextList": b.texts,
        })
        .to_string();
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let auth = tc3_authorization(
            &self.secret_id,
            &self.secret_key,
            &self.host,
            action,
            &payload,
            ts,
        );
        let resp = self
            .http
            .post(&self.base_url)
            .header("Authorization", auth)
            .header("Content-Type", "application/json; charset=utf-8")
            .header("Host", &self.host)
            .header("X-TC-Action", action)
            .header("X-TC-Version", "2018-03-21")
            .header("X-TC-Timestamp", ts.to_string())
            .header("X-TC-Region", &self.region)
            .body(payload)
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(classify(resp, &[]).await);
        }
        let v: Value = resp.json().await?;
        let r = &v["Response"];
        if let Some(err) = r.get("Error") {
            let code = err["Code"].as_str().unwrap_or("");
            let msg = format!("{code}: {}", err["Message"].as_str().unwrap_or(""));
            return Err(match code {
                c if c.contains("NoFreeAmount")
                    || c.contains("ServiceIsolate")
                    || c.contains("NoBalance") =>
                {
                    EngineError::Quota(msg)
                }
                c if c.starts_with("RequestLimitExceeded") || c.starts_with("LimitExceeded") => {
                    EngineError::RateLimited { retry_after: None }
                }
                c if c.starts_with("AuthFailure") || c.contains("UnauthorizedOperation") => {
                    EngineError::Auth(msg)
                }
                c if c.starts_with("InternalError") => EngineError::Server {
                    status: 500,
                    body: msg,
                    retry_after: None,
                },
                _ => EngineError::Client {
                    status: 400,
                    body: msg,
                },
            });
        }
        r["TargetTextList"]
            .as_array()
            .ok_or_else(|| bad("缺少 Response.TargetTextList"))?
            .iter()
            .map(|t| {
                t.as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| bad("TargetTextList 含非字符串"))
            })
            .collect()
    }
}

// ───────────────────────────── 百度 ─────────────────────────────

pub struct Baidu {
    pub id: String,
    pub appid: String,
    pub key: String,
    pub base_url: String,
    http: reqwest::Client,
}

impl Baidu {
    pub fn new(id: &str, appid: String, key: String, base_url: Option<String>) -> Baidu {
        Baidu {
            id: id.into(),
            appid,
            key,
            base_url: clean_base(base_url, "https://fanyi-api.baidu.com"),
            http: client(),
        }
    }

    fn lang(tag: &str) -> &str {
        match tag {
            "zh-Hans" => "zh",
            "zh-Hant" => "cht",
            "ja" => "jp",
            "ko" => "kor",
            // 百度不用 ISO 代码的还有法语/西班牙语；葡萄牙语只有 pt，没有 pt-BR。
            "fr" => "fra",
            "es" => "spa",
            "pt-BR" => "pt",
            t => t,
        }
    }

    /// 百度按换行切分多段；文本自带换行时会错位，所以这种文本单独请求。
    async fn call(&self, q: &str, b: &Batch) -> Result<Vec<String>, EngineError> {
        let salt = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0)
            .to_string();
        let sign = hex::encode(md5::Md5::digest(
            format!("{}{q}{salt}{}", self.appid, self.key).as_bytes(),
        ));
        let resp = self
            .http
            .post(format!("{}/api/trans/vip/translate", self.base_url))
            .form(&[
                ("q", q),
                ("from", Self::lang(&b.source_lang)),
                ("to", Self::lang(&b.target_lang)),
                ("appid", &self.appid),
                ("salt", &salt),
                ("sign", &sign),
            ])
            .send()
            .await?;
        if !resp.status().is_success() {
            return Err(classify(resp, &[]).await);
        }
        let v: Value = resp.json().await?;
        if let Some(code) = v.get("error_code").and_then(|c| {
            c.as_str()
                .map(str::to_owned)
                .or(c.as_i64().map(|n| n.to_string()))
        }) {
            let msg = format!("{code}: {}", v["error_msg"].as_str().unwrap_or(""));
            return Err(match code.as_str() {
                "52000" => return Ok(Vec::new()),
                "54004" | "58002" => EngineError::Quota(msg),
                "54003" => EngineError::RateLimited {
                    retry_after: Some(std::time::Duration::from_secs(1)),
                },
                "52003" | "54001" | "58000" | "90107" => EngineError::Auth(msg),
                "52001" | "52002" => EngineError::Server {
                    status: 500,
                    body: msg,
                    retry_after: None,
                },
                _ => EngineError::Client {
                    status: 400,
                    body: msg,
                },
            });
        }
        v["trans_result"]
            .as_array()
            .ok_or_else(|| bad("缺少 trans_result"))?
            .iter()
            .map(|t| {
                t["dst"]
                    .as_str()
                    .map(str::to_owned)
                    .ok_or_else(|| bad("缺少 dst"))
            })
            .collect()
    }
}

#[async_trait(?Send)]
impl Engine for Baidu {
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
        endpoint_fingerprint("baidu", &self.base_url, None)
    }
    fn max_batch(&self) -> usize {
        20
    }
    async fn translate(&self, b: &Batch) -> Result<Vec<String>, EngineError> {
        let mut out = vec![String::new(); b.texts.len()];
        let simple: Vec<usize> = (0..b.texts.len())
            .filter(|&i| !b.texts[i].contains('\n'))
            .collect();
        if !simple.is_empty() {
            let q = simple
                .iter()
                .map(|&i| b.texts[i].as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let got = self.call(&q, b).await?;
            if got.len() != simple.len() {
                return Err(bad(format!(
                    "百度返回 {} 段，期望 {}",
                    got.len(),
                    simple.len()
                )));
            }
            for (i, t) in simple.into_iter().zip(got) {
                out[i] = t;
            }
        }
        for (slot, text) in out.iter_mut().zip(&b.texts) {
            if text.contains('\n') {
                *slot = self.call(text, b).await?.join("\n");
            }
        }
        Ok(out)
    }
}

/// HTML 模式引擎的输出在还原遮罩时统一反转义；这里导出给调用方单独用。
pub fn unescape_html(s: &str) -> String {
    html_unescape(s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use wiremock::matchers::{body_json, header, method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn batch(texts: &[&str]) -> Batch {
        Batch {
            texts: texts.iter().map(|s| s.to_string()).collect(),
            source_lang: "en".into(),
            target_lang: "zh-Hans".into(),
        }
    }


    #[test]
    fn fingerprint_covers_endpoint_and_region_not_id_or_key() {
        // 自定义端点与官方端点不得共用翻译缓存。
        assert_ne!(
            DeepL::new("a", "k".into(), None).fingerprint(),
            DeepL::new("a", "k".into(), Some("https://proxy.example".into())).fingerprint()
        );
        // 两个自定义端点之间也不得共用缓存。
        assert_ne!(
            DeepL::new("a", "k".into(), Some("https://proxy-a.example".into())).fingerprint(),
            DeepL::new("a", "k".into(), Some("https://proxy-b.example".into())).fingerprint()
        );
        assert_ne!(
            Google::new("a", "k".into(), None).fingerprint(),
            Google::new("a", "k".into(), Some("https://proxy.example".into())).fingerprint()
        );
        assert_ne!(
            Baidu::new("a", "app".into(), "k".into(), None).fingerprint(),
            Baidu::new("a", "app".into(), "k".into(), Some("https://proxy.example".into()))
                .fingerprint()
        );
        // 自定义端点下地域改变请求落点，须区分；无地域与有地域也须区分。
        let custom = || Some("https://proxy.example".to_owned());
        assert_ne!(
            Microsoft::new("a", "k".into(), Some("eastasia".into()), custom()).fingerprint(),
            Microsoft::new("a", "k".into(), Some("westeurope".into()), custom()).fingerprint()
        );
        assert_ne!(
            Microsoft::new("a", "k".into(), None, custom()).fingerprint(),
            Microsoft::new("a", "k".into(), Some("eastasia".into()), custom()).fingerprint()
        );
        assert_ne!(
            Tencent::new("a", "id".into(), "k".into(), Some("ap-guangzhou".into()), custom())
                .fingerprint(),
            Tencent::new("a", "id".into(), "k".into(), Some("ap-shanghai".into()), custom())
                .fingerprint()
        );
        // 健康形态：官方端点保持旧指纹（存量缓存不失效）——免费/付费域名、
        // 官方端点下换地域、显式写默认端点（含尾斜杠）、换 id/密钥都不变。
        assert_eq!(
            DeepL::new("a", "k1".into(), None).fingerprint(),
            DeepL::new("b", "k2".into(), Some("https://api.deepl.com/".into())).fingerprint()
        );
        assert_eq!(
            DeepL::new("a", "k:fx".into(), None).fingerprint(),
            DeepL::new("a", "k".into(), None).fingerprint()
        );
        assert_eq!(
            Microsoft::new("a", "k".into(), Some("eastasia".into()), None).fingerprint(),
            Microsoft::new("a", "k".into(), None, None).fingerprint()
        );
        assert_eq!(
            Tencent::new("a", "id1".into(), "k1".into(), None, None).fingerprint(),
            Tencent::new(
                "b",
                "id2".into(),
                "k2".into(),
                Some("ap-guangzhou".into()),
                Some("https://tmt.tencentcloudapi.com/".into())
            )
            .fingerprint()
        );
    }

    #[test]
    fn base_url_spelling_variants_normalize() {
        // 尾斜杠/首尾空白：拼路径不得出现双斜杠（修复前
        // `https://api.deepl.com//v2/translate`），指纹与默认端点一致。
        let d = DeepL::new("a", "k".into(), Some(" https://api.deepl.com// ".into()));
        assert_eq!(d.base_url, "https://api.deepl.com");
        assert_eq!(
            d.fingerprint(),
            DeepL::new("a", "k".into(), None).fingerprint()
        );
        // 自定义端点的路径前缀保留，只去尾斜杠。
        assert_eq!(
            DeepL::new("a", "k".into(), Some("https://proxy.example/deepl/".into())).base_url,
            "https://proxy.example/deepl"
        );
        assert_eq!(
            Microsoft::new("a", "k".into(), None, Some("https://proxy.example/".into()))
                .base_url,
            "https://proxy.example"
        );
        assert_eq!(
            Google::new("a", "k".into(), Some("https://proxy.example//".into())).base_url,
            "https://proxy.example"
        );
        assert_eq!(
            Baidu::new("a", "app".into(), "k".into(), Some(" https://proxy.example/ ".into()))
                .base_url,
            "https://proxy.example"
        );
        // 空字符串视为未填，回退官方默认（修复前拼出相对路径请求）。
        assert_eq!(
            DeepL::new("a", "k:fx".into(), Some("".into())).base_url,
            "https://api-free.deepl.com"
        );
        assert_eq!(
            Google::new("a", "k".into(), Some("  ".into())).base_url,
            "https://translation.googleapis.com"
        );
        // 腾讯 host 只取 authority：scheme 大写、路径前缀、端口、userinfo。
        for (base, host) in [
            ("https://tmt.tencentcloudapi.com", "tmt.tencentcloudapi.com"),
            ("HTTPS://tmt.tencentcloudapi.com/", "tmt.tencentcloudapi.com"),
            ("https://proxy.example/tmt", "proxy.example"),
            ("https://proxy.example:8443/tmt/", "proxy.example:8443"),
            ("http://127.0.0.1:8080", "127.0.0.1:8080"),
            ("https://user@proxy.example/tmt", "proxy.example"),
        ] {
            let e = Tencent::new("a", "id".into(), "k".into(), None, Some(base.into()));
            assert_eq!(e.host, host, "{base}");
        }
        // 健康形态不变：无尾斜杠的官方/自定义端点原样保留。
        assert_eq!(
            DeepL::new("a", "k".into(), None).base_url,
            "https://api.deepl.com"
        );
        assert_eq!(
            Tencent::new("a", "id".into(), "k".into(), None, None).host,
            "tmt.tencentcloudapi.com"
        );
    }

    #[test]
    fn utc_date_known_values() {
        assert_eq!(utc_date(0), "1970-01-01");
        assert_eq!(utc_date(1_551_113_065), "2019-02-25");
        assert_eq!(utc_date(1_796_126_017), "2026-12-01");
    }

    #[test]
    fn engine_lang_codes_map_variants_and_non_iso_codes() {
        // DeepL：目标语变体保留，源语切回基础代码。
        assert_eq!(DeepL::lang("pt-BR", true), "PT-BR");
        assert_eq!(DeepL::lang("pt", true), "PT-PT");
        assert_eq!(DeepL::lang("pt-BR", false), "PT");
        assert_eq!(DeepL::lang("pt", false), "PT");
        // 健康形态不变。
        assert_eq!(DeepL::lang("en", true), "EN-US");
        assert_eq!(DeepL::lang("zh-Hans", true), "ZH-HANS");
        assert_eq!(DeepL::lang("zh-Hant", false), "ZH");
        assert_eq!(DeepL::lang("de", true), "DE");
        // 腾讯/百度没有 pt-BR 代码；百度法语/西班牙语不用 ISO 代码。
        assert_eq!(Tencent::lang("pt-BR"), "pt");
        assert_eq!(Tencent::lang("pt"), "pt");
        assert_eq!(Tencent::lang("fr"), "fr");
        assert_eq!(Baidu::lang("fr"), "fra");
        assert_eq!(Baidu::lang("es"), "spa");
        assert_eq!(Baidu::lang("pt-BR"), "pt");
        assert_eq!(Baidu::lang("de"), "de");
        assert_eq!(Baidu::lang("ja"), "jp");
    }

    #[test]
    fn tc3_signature_matches_reference() {
        // 期望值由独立的 Python hmac/hashlib 实现按腾讯云文档的步骤算出。
        let auth = tc3_authorization(
            "unilang-test-secret-id",
            "unilang-test-secret-key",
            "tmt.tencentcloudapi.com",
            "TextTranslateBatch",
            r#"{"Source":"en","Target":"zh","ProjectId":0,"SourceTextList":["Hello"]}"#,
            1_551_113_065,
        );
        assert_eq!(auth, include_str!("../tests/tc3_expected.txt").trim());
    }

    #[tokio::test]
    async fn deepl_wire_format_and_quota() {
        let s = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v2/translate"))
            .and(header("Authorization", "DeepL-Auth-Key k:fx"))
            .and(body_json(json!({
                "text": ["Hi <x id=\"0\"/>"],
                "source_lang": "EN",
                "target_lang": "ZH-HANS",
                "tag_handling": "xml",
                "tag_handling_version": "v2",
            })))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"translations": [{"text": "你好 <x id=\"0\"/>"}]})),
            )
            .up_to_n_times(1)
            .mount(&s)
            .await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(456).set_body_string("Quota exceeded"))
            .mount(&s)
            .await;
        let e = DeepL::new("deepl", "k:fx".into(), Some(s.uri()));
        assert_eq!(
            e.translate(&batch(&["Hi <x id=\"0\"/>"])).await.unwrap(),
            vec!["你好 <x id=\"0\"/>"]
        );
        assert!(matches!(
            e.translate(&batch(&["x"])).await,
            Err(EngineError::Quota(_))
        ));
    }

    #[tokio::test]
    async fn microsoft_wire_format_and_quota_403() {
        let s = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/translate"))
            .and(query_param("to", "zh-Hans"))
            .and(query_param("textType", "html"))
            .and(header("Ocp-Apim-Subscription-Region", "eastasia"))
            .and(body_json(json!([{"Text": "a"}, {"Text": "b"}])))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!([
                {"translations": [{"text": "甲", "to": "zh-Hans"}]},
                {"translations": [{"text": "乙", "to": "zh-Hans"}]}
            ])))
            .up_to_n_times(1)
            .mount(&s)
            .await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(403).set_body_string(
                r#"{"error":{"code":403001,"message":"Out of call volume quota"}}"#,
            ))
            .mount(&s)
            .await;
        let e = Microsoft::new("ms", "k".into(), Some("eastasia".into()), Some(s.uri()));
        assert_eq!(
            e.translate(&batch(&["a", "b"])).await.unwrap(),
            vec!["甲", "乙"]
        );
        assert!(matches!(
            e.translate(&batch(&["a"])).await,
            Err(EngineError::Quota(_))
        ));
    }

    #[tokio::test]
    async fn google_wire_format() {
        let s = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/language/translate/v2"))
            .and(query_param("key", "gk"))
            .and(body_json(
                json!({"q": ["a"], "source": "en", "target": "zh-CN", "format": "html"}),
            ))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(
                    json!({"data": {"translations": [{"translatedText": "甲&#39;"}]}}),
                ),
            )
            .mount(&s)
            .await;
        let e = Google::new("g", "gk".into(), Some(s.uri()));
        assert_eq!(e.translate(&batch(&["a"])).await.unwrap(), vec!["甲&#39;"]);
    }

    #[tokio::test]
    async fn tencent_wire_format_and_errors() {
        let s = MockServer::start().await;
        Mock::given(method("POST"))
            .and(header("X-TC-Action", "TextTranslateBatch"))
            .and(header("X-TC-Version", "2018-03-21"))
            .and(body_json(json!({"Source": "en", "Target": "zh", "ProjectId": 0, "SourceTextList": ["a", "b"]})))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"Response": {"TargetTextList": ["甲", "乙"], "RequestId": "r"}})))
            .up_to_n_times(1)
            .mount(&s)
            .await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"Response": {"Error": {"Code": "FailedOperation.NoFreeAmount", "Message": "free amount used up"}}})))
            .mount(&s)
            .await;
        let e = Tencent::new("tx", "id".into(), "key".into(), None, Some(s.uri()));
        assert_eq!(
            e.translate(&batch(&["a", "b"])).await.unwrap(),
            vec!["甲", "乙"]
        );
        assert!(matches!(
            e.translate(&batch(&["a"])).await,
            Err(EngineError::Quota(_))
        ));
    }

    #[tokio::test]
    async fn baidu_splits_multiline_and_maps_errors() {
        let s = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/api/trans/vip/translate"))
            .and(wiremock::matchers::body_string_contains("q=a%0Ab"))
            .respond_with(ResponseTemplate::new(200).set_body_json(
                json!({"trans_result": [{"src": "a", "dst": "甲"}, {"src": "b", "dst": "乙"}]}),
            ))
            .mount(&s)
            .await;
        Mock::given(method("POST"))
            .and(wiremock::matchers::body_string_contains("q=line1%0Aline2"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"trans_result": [{"dst": "行1"}, {"dst": "行2"}]})),
            )
            .mount(&s)
            .await;
        let e = Baidu::new("bd", "app".into(), "k".into(), Some(s.uri()));
        assert_eq!(
            e.translate(&batch(&["a", "line1\nline2", "b"]))
                .await
                .unwrap(),
            vec!["甲", "行1\n行2", "乙"]
        );

        let s2 = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"error_code": "54004", "error_msg": "Please recharge"})),
            )
            .mount(&s2)
            .await;
        let e2 = Baidu::new("bd", "app".into(), "k".into(), Some(s2.uri()));
        assert!(matches!(
            e2.translate(&batch(&["a"])).await,
            Err(EngineError::Quota(_))
        ));
    }
}
