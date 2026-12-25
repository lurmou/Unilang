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
    /// 服务端错误：可重试。`retry_after` 是响应带的 `Retry-After` 头
    /// （RFC 9110 §10.2.3 明确 503 可带，表示服务预计不可用的时长），
    /// 没有该头或无法解析时为 `None`。
    #[error("服务端错误 {status}：{body}")]
    Server {
        status: u16,
        body: String,
        retry_after: Option<Duration>,
    },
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

/// 一次可重试失败后等多久。`Retry-After` 是服务端给的等待下限
/// （RFC 9110 §10.2.3：ought to wait at least as long），不是确切时刻：
/// 429 沿用既有口径直接按指示等（钳 30 秒上限）；5xx 的指示与自有
/// 退避取较大者，指示为零或小于退避时不缩短退避。无指示时用退避。
fn retry_wait(e: &EngineError, delay: Duration) -> Duration {
    match e {
        EngineError::RateLimited {
            retry_after: Some(d),
        } => (*d).min(Duration::from_secs(30)),
        EngineError::Server {
            retry_after: Some(d),
            ..
        } => delay.max((*d).min(Duration::from_secs(30))),
        _ => delay,
    }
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
                let wait = retry_wait(&e, delay);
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

/// 解析 `Retry-After` 头（RFC 9110 §10.2.3）：`delay-seconds` 或 HTTP-date。
///
/// HTTP-date 有三种形态，接收方必须全部接受（§5.6.7）：IMF-fixdate
/// （`Wed, 21 Oct 2015 07:28:00 GMT`）、已过时的 RFC 850
/// （`Wednesday, 21-Oct-15 07:28:00 GMT`，两位数年份按 50 年滑动窗口展开）
/// 与 asctime（`Wed Oct 21 07:28:00 2015`）。日期形态换算成距 `now_unix`
/// 的等待时长，已过去的日期为零；无法解析的值返回 `None`，调用方回退
/// 到自己的退避策略。只认秒数会把日期形态的限流指示整段丢掉，按
/// 800ms 起步的退避去撞一个明确要求等到某时刻的服务端。
pub(crate) fn parse_retry_after(value: &str, now_unix: i64) -> Option<Duration> {
    let v = value.trim();
    let digits = v.strip_prefix('+').unwrap_or(v);
    if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
        return digits.parse::<u64>().ok().map(Duration::from_secs);
    }
    let at = parse_http_date(v, now_unix)?;
    Some(Duration::from_secs(at.saturating_sub(now_unix).max(0) as u64))
}

fn month_number(name: &str) -> Option<i64> {
    Some(match name {
        "Jan" => 1,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return None,
    })
}

/// 固定宽度的十进制字段：位数不对或含非数字即不是该形态。
fn fixed_digits(s: &str, width: usize) -> Option<i64> {
    if s.len() == width && s.bytes().all(|b| b.is_ascii_digit()) {
        s.parse().ok()
    } else {
        None
    }
}

fn parse_time_of_day(s: &str) -> Option<i64> {
    let mut parts = s.split(':');
    let h = fixed_digits(parts.next()?, 2)?;
    let m = fixed_digits(parts.next()?, 2)?;
    // 秒允许 60（闰秒），换算时自然进位到下一分钟。
    let sec = fixed_digits(parts.next()?, 2)?;
    if parts.next().is_some() || h > 23 || m > 59 || sec > 60 {
        return None;
    }
    Some(h * 3600 + m * 60 + sec)
}

/// (year, month, day) → 距 Unix 纪元的天数（Howard Hinnant 的 days_from_civil）。
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = if m > 2 { m - 3 } else { m + 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_year(unix: i64) -> i64 {
    // engines::utc_date 同款 civil_from_days，只取年份。
    let z = unix.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    if m <= 2 { y + 1 } else { y }
}

fn http_date_epoch(year: i64, month: i64, day: i64, secs_of_day: i64) -> Option<i64> {
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let days_in_month = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return None,
    };
    if day < 1 || day > days_in_month {
        return None;
    }
    Some(days_from_civil(year, month, day) * 86_400 + secs_of_day)
}

/// HTTP-date 三种形态 → Unix 秒。星期名只校验是合法名字，不与日期核对
/// （接收方本就以年月日为准）；IMF/RFC 850 形态要求 `GMT` 字面量。
fn parse_http_date(v: &str, now_unix: i64) -> Option<i64> {
    const WEEKDAY_ABBR: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    const WEEKDAY_FULL: [&str; 7] = [
        "Monday",
        "Tuesday",
        "Wednesday",
        "Thursday",
        "Friday",
        "Saturday",
        "Sunday",
    ];
    let t: Vec<&str> = v.split_whitespace().collect();
    match t.len() {
        // IMF-fixdate: Wed, 21 Oct 2015 07:28:00 GMT
        6 if t[5] == "GMT" => {
            let weekday = t[0].strip_suffix(',')?;
            if !WEEKDAY_ABBR.contains(&weekday) {
                return None;
            }
            http_date_epoch(
                fixed_digits(t[3], 4)?,
                month_number(t[2])?,
                fixed_digits(t[1], 2)?,
                parse_time_of_day(t[4])?,
            )
        }
        // RFC 850: Wednesday, 21-Oct-15 07:28:00 GMT
        4 if t[3] == "GMT" => {
            let weekday = t[0].strip_suffix(',')?;
            if !WEEKDAY_FULL.contains(&weekday) {
                return None;
            }
            let mut date = t[1].split('-');
            let day = fixed_digits(date.next()?, 2)?;
            let month = month_number(date.next()?)?;
            let yy = fixed_digits(date.next()?, 2)?;
            if date.next().is_some() {
                return None;
            }
            // §5.6.7：两位数年份展开后若落在 50 年之后，按上一个同尾数年份读。
            let now_year = civil_year(now_unix);
            let mut year = now_year / 100 * 100 + yy;
            if year - now_year > 50 {
                year -= 100;
            }
            http_date_epoch(year, month, day, parse_time_of_day(t[2])?)
        }
        // asctime: Wed Oct 21 07:28:00 2015（日可为一位、空格补齐）
        5 => {
            if !WEEKDAY_ABBR.contains(&t[0]) {
                return None;
            }
            let day = if t[2].len() == 1 {
                fixed_digits(t[2], 1)?
            } else {
                fixed_digits(t[2], 2)?
            };
            http_date_epoch(
                fixed_digits(t[4], 4)?,
                month_number(t[1])?,
                day,
                parse_time_of_day(t[3])?,
            )
        }
        _ => None,
    }
}

/// 把 HTTP 状态码分类为引擎错误。`quota_statuses` 是该服务表示「额度用完」的状态码。
pub(crate) async fn classify(resp: reqwest::Response, quota_statuses: &[u16]) -> EngineError {
    let status = resp.status().as_u16();
    let now_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let retry_after = resp
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| parse_retry_after(v, now_unix));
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
        500..=599 => EngineError::Server {
            status,
            body,
            retry_after,
        },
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

    #[test]
    fn retry_after_parses_seconds_and_all_http_date_forms() {
        // 2015-10-21 07:27:00 UTC；目标时刻 07:28:00 即 60 秒后。
        let now = 1_445_412_420;
        // 健康形态：秒数原样保留（含既有实现接受的 `+` 前缀）。
        assert_eq!(parse_retry_after("120", now), Some(Duration::from_secs(120)));
        assert_eq!(parse_retry_after("0", now), Some(Duration::ZERO));
        assert_eq!(parse_retry_after("+30", now), Some(Duration::from_secs(30)));
        // 首尾空白不是字段值的一部分。
        assert_eq!(
            parse_retry_after(" 120 ", now),
            Some(Duration::from_secs(120))
        );
        // 三种 HTTP-date 形态指向同一时刻。
        for v in [
            "Wed, 21 Oct 2015 07:28:00 GMT",
            "Wednesday, 21-Oct-15 07:28:00 GMT",
            "Wed Oct 21 07:28:00 2015",
        ] {
            assert_eq!(
                parse_retry_after(v, now),
                Some(Duration::from_secs(60)),
                "{v}"
            );
        }
        // asctime 的一位日（空格补齐，split 后是一位数字）。
        assert_eq!(
            parse_retry_after("Sun Nov  6 08:49:37 1994", 784_111_717),
            Some(Duration::from_secs(60))
        );
        // 已过去的日期：立即重试，而不是回退退避。
        assert_eq!(
            parse_retry_after("Wed, 21 Oct 2015 07:26:00 GMT", now),
            Some(Duration::ZERO)
        );
        // RFC 850 两位数年份的 50 年窗口：94 在 2015 年读作 1994 而非 2094。
        assert_eq!(
            parse_retry_after("Sunday, 06-Nov-94 08:49:37 GMT", now),
            Some(Duration::ZERO)
        );
        // 坏形态一律 None，调用方回退自己的退避（与旧行为一致）。
        for v in [
            "",
            "-5",
            "1.5",
            "60s",
            "Wed, 32 Oct 2015 07:28:00 GMT",
            "Wed, 21 Foo 2015 07:28:00 GMT",
            "Wed, 21 Oct 2015 25:28:00 GMT",
            "Wed, 21 Oct 2015 07:28:00 PST",
            "Xyz, 21 Oct 2015 07:28:00 GMT",
            "2026-10-21T07:28:00Z",
        ] {
            assert_eq!(parse_retry_after(v, now), None, "{v}");
        }
    }

    #[test]
    fn server_retry_after_is_a_floor_not_dropped() {
        let delay = Duration::from_millis(800);
        let server = |retry_after| EngineError::Server {
            status: 503,
            body: String::new(),
            retry_after,
        };
        // 503 带指示：按指示等，不再 800ms 就撞回去。
        assert_eq!(
            retry_wait(&server(Some(Duration::from_secs(5))), delay),
            Duration::from_secs(5)
        );
        // 指示是下限：为零或小于自有退避时不缩短退避。
        assert_eq!(retry_wait(&server(Some(Duration::ZERO)), delay), delay);
        assert_eq!(
            retry_wait(&server(Some(Duration::from_millis(100))), delay),
            delay
        );
        // 超大指示钳到与 429 相同的 30 秒上限。
        assert_eq!(
            retry_wait(&server(Some(Duration::from_secs(3600))), delay),
            Duration::from_secs(30)
        );
        // 健康形态不变：无指示的 5xx 与网络错误用自有退避，
        // 429 仍直接按指示等（含零）。
        assert_eq!(retry_wait(&server(None), delay), delay);
        assert_eq!(
            retry_wait(&EngineError::Network("x".into()), delay),
            delay
        );
        assert_eq!(
            retry_wait(
                &EngineError::RateLimited {
                    retry_after: Some(Duration::ZERO)
                },
                delay
            ),
            Duration::ZERO
        );
        assert_eq!(
            retry_wait(
                &EngineError::RateLimited {
                    retry_after: Some(Duration::from_secs(3600))
                },
                delay
            ),
            Duration::from_secs(30)
        );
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
                    retry_after: None,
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
