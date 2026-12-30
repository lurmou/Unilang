//! 划词即译免费通道：Bing 网页版（国内直连）→ Google 免费接口（含单词词典多义项）→ MyMemory 公开接口，支持多源并行对比与内存缓存。

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use regex::Regex;
use serde::Serialize;
use serde_json::Value;

const UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

#[derive(Debug, Clone, Serialize)]
pub struct DictEntry {
    pub pos: String,
    pub meanings: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ProviderHit {
    pub provider: String,
    pub text: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct QuickResult {
    pub text: String,
    pub provider: String,
    pub cached: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub alts: Vec<ProviderHit>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dict: Vec<DictEntry>,
}

#[derive(Clone)]
struct BingAuth {
    host: String,
    ig: String,
    key: String,
    token: String,
    fetched_at: Instant,
}

struct CachedQuick {
    result: QuickResult,
    /// `None` 表示完整结果，可长期复用；降级结果带过期时刻，过期后重新请求，
    /// 避免某个免费源一次瞬时故障把单源/兜底结果永久钉在缓存里。
    expires_at: Option<Instant>,
}

type QuickCache = Mutex<HashMap<(String, String, String, String), CachedQuick>>;

/// 降级结果的缓存时长：够挡住短时间重复划词，又能在源恢复后很快重试。
const DEGRADED_CACHE_TTL: Duration = Duration::from_secs(60);

/// 判断一次结果是否降级，降级则返回其缓存时长，完整结果返回 `None`（长期缓存）。
/// - compare / auto 单词并行：两个源都命中才完整；只命中一个、或落到 MyMemory 兜底都是降级。
/// - auto 顺序回退：首选 Bing 命中完整；Google/MyMemory 兜底是降级。
/// - 用户显式指定单个源：结果即所求，完整。
fn degraded_ttl(requested: &str, result: &QuickResult) -> Option<Duration> {
    let degraded = match requested {
        "compare" => result.alts.len() < 2,
        "auto" if !result.alts.is_empty() => result.alts.len() < 2,
        "auto" => result.provider != "bing",
        _ => false,
    };
    degraded.then_some(DEGRADED_CACHE_TTL)
}

const QUICK_CACHE_MAX_ENTRIES: usize = 512;

fn evict_cache_overflow<K: Eq + std::hash::Hash + Clone>(
    cache: &mut HashMap<K, CachedQuick>,
    max_entries: usize,
    now: Instant,
) {
    if cache.len() < max_entries {
        return;
    }
    cache.retain(|_, v| cache_is_fresh(v.expires_at, now));
    if cache.len() < max_entries {
        return;
    }
    // Evict a quarter of the cache (preferring expiring degraded entries) instead of wiping all 512 entries.
    let drop_count = (max_entries / 4).max(1);
    let mut keys_to_drop: Vec<K> = cache
        .iter()
        .filter(|(_, v)| v.expires_at.is_some())
        .map(|(k, _)| k.clone())
        .take(drop_count)
        .collect();
    if keys_to_drop.len() < drop_count {
        let need = drop_count - keys_to_drop.len();
        keys_to_drop.extend(
            cache
                .iter()
                .filter(|(_, v)| v.expires_at.is_none())
                .map(|(k, _)| k.clone())
                .take(need),
        );
    }
    for k in keys_to_drop {
        cache.remove(&k);
    }
}

fn cache_is_fresh(expires_at: Option<Instant>, now: Instant) -> bool {
    expires_at.is_none_or(|e| now < e)
}

static CACHE: OnceLock<QuickCache> = OnceLock::new();
static BING_AUTH: OnceLock<Mutex<Option<BingAuth>>> = OnceLock::new();

fn http_client() -> Result<reqwest::Client, String> {
    static SHARED: OnceLock<reqwest::Client> = OnceLock::new();
    if let Some(c) = SHARED.get() {
        return Ok(c.clone());
    }
    let c = reqwest::Client::builder()
        .timeout(Duration::from_secs(6))
        .user_agent(UA)
        .build()
        .map_err(|e| format!("创建 HTTP 客户端失败：{e}"))?;
    Ok(SHARED.get_or_init(|| c).clone())
}

fn is_single_word(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 32
        && !s.contains(' ')
        && s.chars().all(|c| c.is_ascii_alphabetic() || c == '-')
}

fn parse_bing_auth(html: &str, host: &str) -> Option<BingAuth> {
    let re_ig = Regex::new(r#"IG:"([A-Za-z0-9]+)""#).ok()?;
    let ig = re_ig.captures(html)?.get(1)?.as_str().to_owned();
    let re_tok =
        Regex::new(r#"params_AbusePreventionHelper\s*=\s*\[(\d+)\s*,\s*"([^"]+)""#).ok()?;
    let caps = re_tok.captures(html)?;
    let key = caps.get(1)?.as_str().to_owned();
    let token = caps.get(2)?.as_str().to_owned();
    Some(BingAuth {
        host: host.to_owned(),
        ig,
        key,
        token,
        fetched_at: Instant::now(),
    })
}

async fn get_bing_auth(client: &reqwest::Client) -> Result<BingAuth, String> {
    let lock = BING_AUTH.get_or_init(|| Mutex::new(None));
    if let Some(a) = lock.lock().unwrap().as_ref()
        && a.fetched_at.elapsed() < Duration::from_secs(480)
    {
        return Ok(a.clone());
    }
    for host in ["cn.bing.com", "www.bing.com"] {
        let url = format!("https://{host}/translator");
        if let Ok(resp) = client.get(&url).send().await
            && resp.status().is_success()
            && let Ok(html) = resp.text().await
            && let Some(auth) = parse_bing_auth(&html, host)
        {
            *lock.lock().unwrap() = Some(auth.clone());
            return Ok(auth);
        }
    }
    Err("无法获取 Bing 翻译页令牌".into())
}

fn bing_lang(lang: &str) -> &str {
    match lang.trim().to_ascii_lowercase().as_str() {
        "" | "auto" => "auto-detect",
        "zh" | "zh-cn" | "zh-hans" => "zh-Hans",
        "zh-tw" | "zh-hant" => "zh-Hant",
        "en" | "en-us" | "en-gb" => "en",
        "ja" | "jp" => "ja",
        "ko" => "ko",
        "pt" | "pt-br" => "pt",
        "pt-pt" => "pt-PT",
        _ => lang,
    }
}

fn google_lang(lang: &str) -> &str {
    match lang.trim().to_ascii_lowercase().as_str() {
        "" | "auto" => "auto",
        "zh" | "zh-cn" | "zh-hans" => "zh-CN",
        "zh-tw" | "zh-hant" => "zh-TW",
        "en" | "en-us" | "en-gb" => "en",
        "ja" | "jp" => "ja",
        "ko" => "ko",
        _ => lang,
    }
}

async fn translate_bing(
    client: &reqwest::Client,
    text: &str,
    from: &str,
    to: &str,
) -> Result<String, String> {
    let auth = get_bing_auth(client).await?;
    let url = format!(
        "https://{}/ttranslatev3?isVertical=1&IG={}&IID=translator.5024.1",
        auth.host, auth.ig
    );
    let resp = client
        .post(&url)
        .header("Referer", format!("https://{}/translator", auth.host))
        .form(&[
            ("fromLang", bing_lang(from)),
            ("text", text),
            ("to", bing_lang(to)),
            ("token", auth.token.as_str()),
            ("key", auth.key.as_str()),
        ])
        .send()
        .await
        .map_err(|e| format!("Bing 请求失败：{e}"))?;
    if !resp.status().is_success() {
        if let Some(lock) = BING_AUTH.get() {
            *lock.lock().unwrap() = None;
        }
        return Err(format!("Bing 返回状态码 {}", resp.status().as_u16()));
    }
    let v: Value = resp
        .json()
        .await
        .map_err(|e| format!("Bing 响应解析失败：{e}"))?;
    let out = v[0]["translations"][0]["text"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    match out {
        Some(t) => Ok(t),
        None => {
            if let Some(lock) = BING_AUTH.get() {
                *lock.lock().unwrap() = None;
            }
            Err("Bing 未返回译文".into())
        }
    }
}

fn parse_google_gtx(v: &Value) -> Option<String> {
    let arr = v.get(0)?.as_array()?;
    let mut out = String::new();
    for seg in arr {
        if let Some(s) = seg.get(0).and_then(|x| x.as_str()) {
            out.push_str(s);
        }
    }
    let trimmed = out.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

fn parse_google_dict(v: &Value) -> Vec<DictEntry> {
    let Some(arr) = v.get(1).and_then(|x| x.as_array()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in arr.iter().take(4) {
        let pos = item
            .get(0)
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .trim()
            .to_owned();
        let meanings: Vec<String> = item
            .get(1)
            .and_then(|x| x.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .take(6)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        if !meanings.is_empty() {
            out.push(DictEntry { pos, meanings });
        }
    }
    out
}

async fn translate_google_rich(
    client: &reqwest::Client,
    text: &str,
    from: &str,
    to: &str,
) -> Result<(String, Vec<DictEntry>), String> {
    let resp = client
        .get("https://translate.googleapis.com/translate_a/single")
        .query(&[
            ("client", "gtx"),
            ("sl", google_lang(from)),
            ("tl", google_lang(to)),
            ("dt", "t"),
            ("dt", "bd"),
            ("q", text),
        ])
        .send()
        .await
        .map_err(|e| format!("Google 请求失败：{e}"))?;
    if !resp.status().is_success() {
        return Err(format!("Google 返回状态码 {}", resp.status().as_u16()));
    }
    let v: Value = resp
        .json()
        .await
        .map_err(|e| format!("Google 响应解析失败：{e}"))?;
    let main = parse_google_gtx(&v).ok_or_else(|| "Google 未返回译文".to_owned())?;
    let dict = parse_google_dict(&v);
    Ok((main, dict))
}

async fn translate_mymemory(
    client: &reqwest::Client,
    text: &str,
    from: &str,
    to: &str,
) -> Result<String, String> {
    let src = if from.trim().is_empty() || from.eq_ignore_ascii_case("auto") {
        "en"
    } else {
        google_lang(from)
    };
    let pair = format!("{src}|{}", google_lang(to));
    let resp = client
        .get("https://api.mymemory.translated.net/get")
        .query(&[("q", text), ("langpair", &pair)])
        .send()
        .await
        .map_err(|e| format!("MyMemory 请求失败：{e}"))?;
    if !resp.status().is_success() {
        return Err(format!("MyMemory 返回状态码 {}", resp.status().as_u16()));
    }
    let v: Value = resp
        .json()
        .await
        .map_err(|e| format!("MyMemory 响应解析失败：{e}"))?;
    parse_mymemory_response(&v)
}

/// 解析 MyMemory 响应。成功时 `responseStatus` 是数字 200，错误时
/// 却是字符串（如 `"403"`，HTTP 层仍是 200），只认数字会把真实
/// 状态吞成 0。译文是 HTML 转义过的（`S&#39;abonner`），须单遍
/// 反转义一层；配额警告也可能以译文形态返回，不能当译文展示。
fn parse_mymemory_response(v: &Value) -> Result<String, String> {
    let status = v["responseStatus"]
        .as_u64()
        .or_else(|| {
            v["responseStatus"]
                .as_str()
                .and_then(|s| s.trim().parse().ok())
        })
        .unwrap_or(0);
    if status != 200 {
        return Err(format!("MyMemory 返回状态 {status}"));
    }
    let raw = v["responseData"]["translatedText"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "MyMemory 未返回译文".to_owned())?;
    if raw.starts_with("MYMEMORY WARNING") {
        return Err("MyMemory 免费额度已用完".into());
    }
    let text = unilang_core::entities::html_unescape(raw);
    let text = text.trim();
    if text.is_empty() {
        return Err("MyMemory 未返回译文".into());
    }
    Ok(text.to_owned())
}

/// 免费划词翻译入口。
/// `provider` 支持 `"auto"`（Bing → Google → MyMemory）、`"compare"`（并行 Bing + Google 对比）、`"bing"`、`"google"`、`"mymemory"`。
pub async fn translate(
    text: &str,
    from: &str,
    to: &str,
    provider: &str,
) -> Result<QuickResult, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err("选中内容为空".into());
    }
    if trimmed.chars().count() > 500 {
        return Err("划词翻译单次最多支持 500 个字符".into());
    }
    let prov = match provider.trim().to_ascii_lowercase().as_str() {
        "compare" => "compare",
        "bing" => "bing",
        "google" => "google",
        "mymemory" => "mymemory",
        _ => "auto",
    };
    let to_norm = if to.trim().is_empty() {
        "zh-Hans"
    } else {
        to.trim()
    };
    let from_norm = if from.trim().is_empty() {
        "auto"
    } else {
        from.trim()
    };
    let cache_key = (
        prov.to_owned(),
        from_norm.to_owned(),
        to_norm.to_owned(),
        trimmed.to_owned(),
    );
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    {
        let mut guard = cache.lock().unwrap();
        if let Some(hit) = guard.get(&cache_key) {
            if cache_is_fresh(hit.expires_at, Instant::now()) {
                let mut result = hit.result.clone();
                result.cached = true;
                return Ok(result);
            }
            guard.remove(&cache_key);
        }
    }

    let client = http_client()?;
    let store_cache = |res: QuickResult| -> QuickResult {
        let expires_at = degraded_ttl(prov, &res).map(|ttl| Instant::now() + ttl);
        let mut guard = cache.lock().unwrap();
        let now = Instant::now();
        evict_cache_overflow(&mut guard, QUICK_CACHE_MAX_ENTRIES, now);
        guard.insert(
            cache_key.clone(),
            CachedQuick {
                result: res.clone(),
                expires_at,
            },
        );
        res
    };

    if prov == "compare" || (prov == "auto" && is_single_word(trimmed)) {
        let (bing_res, google_res) = tokio::join!(
            translate_bing(&client, trimmed, from_norm, to_norm),
            translate_google_rich(&client, trimmed, from_norm, to_norm)
        );
        let mut alts = Vec::new();
        let mut dict = Vec::new();
        if let Ok(t) = &bing_res {
            alts.push(ProviderHit {
                provider: "bing".into(),
                text: t.clone(),
            });
        }
        if let Ok((t, d)) = &google_res {
            dict = d.clone();
            alts.push(ProviderHit {
                provider: "google".into(),
                text: t.clone(),
            });
        }
        if let Some(first) = alts.first() {
            let res = QuickResult {
                text: first.text.clone(),
                provider: if alts.len() > 1 {
                    "compare".into()
                } else {
                    first.provider.clone()
                },
                cached: false,
                alts,
                dict,
            };
            return Ok(store_cache(res));
        }
        if let Ok(t) = translate_mymemory(&client, trimmed, from_norm, to_norm).await {
            return Ok(store_cache(QuickResult {
                text: t,
                provider: "mymemory".into(),
                cached: false,
                alts: Vec::new(),
                dict: Vec::new(),
            }));
        }
        let mut errs = Vec::new();
        if let Err(e) = bing_res {
            errs.push(e);
        }
        if let Err(e) = google_res {
            errs.push(e);
        }
        return Err(format!("免费翻译源均不可用：{}", errs.join("；")));
    }

    let order: &[&str] = match prov {
        "bing" => &["bing"],
        "google" => &["google"],
        "mymemory" => &["mymemory"],
        _ => &["bing", "google", "mymemory"],
    };
    let mut errs = Vec::new();
    for &p in order {
        match p {
            "bing" => match translate_bing(&client, trimmed, from_norm, to_norm).await {
                Ok(out) => {
                    return Ok(store_cache(QuickResult {
                        text: out,
                        provider: "bing".into(),
                        cached: false,
                        alts: Vec::new(),
                        dict: Vec::new(),
                    }));
                }
                Err(e) => errs.push(e),
            },
            "google" => match translate_google_rich(&client, trimmed, from_norm, to_norm).await {
                Ok((out, dict)) => {
                    return Ok(store_cache(QuickResult {
                        text: out,
                        provider: "google".into(),
                        cached: false,
                        alts: Vec::new(),
                        dict,
                    }));
                }
                Err(e) => errs.push(e),
            },
            "mymemory" => match translate_mymemory(&client, trimmed, from_norm, to_norm).await {
                Ok(out) => {
                    return Ok(store_cache(QuickResult {
                        text: out,
                        provider: "mymemory".into(),
                        cached: false,
                        alts: Vec::new(),
                        dict: Vec::new(),
                    }));
                }
                Err(e) => errs.push(e),
            },
            _ => {}
        }
    }
    Err(format!("免费翻译源均不可用：{}", errs.join("；")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_bing_html_tokens_and_google_gtx() {
        let html = r#"<script>var _G={IG:"ABCD1234EFGH"};var params_AbusePreventionHelper = [1733300000000,"tok_xyz-123",3600000];</script>"#;
        let auth = parse_bing_auth(html, "cn.bing.com").expect("应解析出 Bing 令牌");
        assert_eq!(auth.ig, "ABCD1234EFGH");
        assert_eq!(auth.key, "1733300000000");
        assert_eq!(auth.token, "tok_xyz-123");

        let g = json!([
            [["船体", "hull"]],
            [["名词", ["船体", "外壳", "壳体"]]],
            "en"
        ]);
        assert_eq!(parse_google_gtx(&g).as_deref(), Some("船体"));
        let d = parse_google_dict(&g);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].pos, "名词");
        assert_eq!(d[0].meanings, vec!["船体", "外壳", "壳体"]);
    }

    #[test]
    fn parses_mymemory_status_forms_and_unescapes_text() {
        // 健康形态：数字 200 + 普通译文原样保留。
        let ok = json!({"responseStatus": 200, "responseData": {"translatedText": "船体"}});
        assert_eq!(parse_mymemory_response(&ok).as_deref(), Ok("船体"));
        // 译文 HTML 转义只解一层：&#39;/&quot;/&amp; 还原，
        // &amp;#39; 是字面 &#39;，不能再解成撇号。
        let esc = json!({"responseStatus": 200, "responseData": {
            "translatedText": "S&#39;abonner &amp; &quot;go&quot; &amp;#39;"}});
        assert_eq!(
            parse_mymemory_response(&esc).as_deref(),
            Ok("S'abonner & \"go\" &#39;")
        );
        // 字符串状态：成功可接受，错误报真实状态而不是 0。
        let str_ok = json!({"responseStatus": "200", "responseData": {"translatedText": "bonjour"}});
        assert_eq!(parse_mymemory_response(&str_ok).as_deref(), Ok("bonjour"));
        let str_err = json!({"responseStatus": "403", "responseData": {
            "translatedText": "MYMEMORY WARNING: YOU USED ALL AVAILABLE FREE TRANSLATIONS FOR TODAY"}});
        assert_eq!(
            parse_mymemory_response(&str_err).unwrap_err(),
            "MyMemory 返回状态 403"
        );
        // 数字错误状态与缺失状态照常拒绝；200 下的配额警告不当译文。
        let num_err = json!({"responseStatus": 429, "responseData": {"translatedText": "x"}});
        assert_eq!(
            parse_mymemory_response(&num_err).unwrap_err(),
            "MyMemory 返回状态 429"
        );
        let missing = json!({"responseData": {"translatedText": "x"}});
        assert!(parse_mymemory_response(&missing).is_err());
        let warn = json!({"responseStatus": 200, "responseData": {
            "translatedText": "MYMEMORY WARNING: YOU USED ALL AVAILABLE FREE TRANSLATIONS FOR TODAY"}});
        assert!(parse_mymemory_response(&warn).is_err());
        // 空译文拒绝。
        let empty = json!({"responseStatus": 200, "responseData": {"translatedText": "  "}});
        assert!(parse_mymemory_response(&empty).is_err());
    }

    fn result(provider: &str, alts: &[&str]) -> QuickResult {
        QuickResult {
            text: "x".into(),
            provider: provider.into(),
            cached: false,
            alts: alts
                .iter()
                .map(|p| ProviderHit {
                    provider: (*p).into(),
                    text: "x".into(),
                })
                .collect(),
            dict: Vec::new(),
        }
    }

    #[test]
    fn degraded_results_get_short_ttl_full_results_do_not() {
        // compare / auto 单词并行：双源完整，单源与 MyMemory 兜底降级。
        assert_eq!(degraded_ttl("compare", &result("compare", &["bing", "google"])), None);
        assert_eq!(degraded_ttl("compare", &result("google", &["google"])), Some(DEGRADED_CACHE_TTL));
        assert_eq!(degraded_ttl("compare", &result("bing", &["bing"])), Some(DEGRADED_CACHE_TTL));
        assert_eq!(degraded_ttl("compare", &result("mymemory", &[])), Some(DEGRADED_CACHE_TTL));
        assert_eq!(degraded_ttl("auto", &result("compare", &["bing", "google"])), None);
        assert_eq!(degraded_ttl("auto", &result("google", &["google"])), Some(DEGRADED_CACHE_TTL));
        assert_eq!(degraded_ttl("auto", &result("mymemory", &[])), Some(DEGRADED_CACHE_TTL));
        // auto 顺序回退：首选 Bing 完整，兜底降级。
        assert_eq!(degraded_ttl("auto", &result("bing", &[])), None);
        assert_eq!(degraded_ttl("auto", &result("google", &[])), Some(DEGRADED_CACHE_TTL));
        // 显式指定单个源：健康路径原样长期缓存。
        for p in ["bing", "google", "mymemory"] {
            assert_eq!(degraded_ttl(p, &result(p, &[])), None);
        }
    }

    #[test]
    fn cache_freshness_respects_expiry() {
        let now = Instant::now();
        assert!(cache_is_fresh(None, now + Duration::from_secs(86_400)));
        assert!(cache_is_fresh(Some(now + DEGRADED_CACHE_TTL), now));
        assert!(!cache_is_fresh(Some(now), now));
        assert!(!cache_is_fresh(Some(now - Duration::from_secs(1)), now));
    }

    #[test]
    fn cache_overflow_evicts_subset_instead_of_wiping_all() {
        let now = Instant::now();
        let mut cache = HashMap::new();
        for i in 0..QUICK_CACHE_MAX_ENTRIES {
            let expires_at = if i < 10 {
                Some(now - Duration::from_secs(1))
            } else {
                None
            };
            cache.insert(
                i,
                CachedQuick {
                    result: result("bing", &[]),
                    expires_at,
                },
            );
        }
        evict_cache_overflow(&mut cache, QUICK_CACHE_MAX_ENTRIES, now);
        assert_eq!(cache.len(), QUICK_CACHE_MAX_ENTRIES - 10);
        for i in 0..10 {
            assert!(!cache.contains_key(&i));
        }

        // Fill back up with non-expiring entries and ensure partial eviction preserves majority.
        for i in QUICK_CACHE_MAX_ENTRIES..QUICK_CACHE_MAX_ENTRIES + 10 {
            cache.insert(
                i,
                CachedQuick {
                    result: result("bing", &[]),
                    expires_at: None,
                },
            );
        }
        evict_cache_overflow(&mut cache, QUICK_CACHE_MAX_ENTRIES, now);
        assert!(cache.len() > QUICK_CACHE_MAX_ENTRIES / 2);
        assert!(cache.len() < QUICK_CACHE_MAX_ENTRIES);
    }
}
