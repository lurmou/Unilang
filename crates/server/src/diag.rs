//! 本地按天滚动日志与一键脱敏诊断包。
//!
//! 桌面端无终端窗口，运行时关键事件（启动/退出、后台任务失败、5xx 异常）会写入
//! `<data_dir>/logs/unilang-YYYY-MM-DD.log`，自动保留最近 7 天，并强制脱敏常见密钥格式。

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use unilang_store::Store;

static LOG_DIR: OnceLock<Mutex<Option<PathBuf>>> = OnceLock::new();

fn log_dir_slot() -> &'static Mutex<Option<PathBuf>> {
    LOG_DIR.get_or_init(|| Mutex::new(None))
}

/// 初始化滚动日志目录（服务端启动时调用一次，并清理超过 7 天的旧日志）。
pub fn init_logs(data_dir: &Path) {
    let dir = data_dir.join("logs");
    let _ = std::fs::create_dir_all(&dir);
    prune_old_logs(&dir, 7);
    if let Ok(mut g) = log_dir_slot().lock() {
        *g = Some(dir);
    }
}

fn word_end(s: &str) -> usize {
    s.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-'))
        .unwrap_or(s.len())
}

/// 凭据值（键值对形态）的结束位置：空白与常见分隔符之前。
fn value_end(s: &str) -> usize {
    s.find(|c: char| {
        c.is_whitespace() || matches!(c, ',' | ';' | '}' | ']' | ')' | '&' | '"' | '\'' | '{' | '[')
    })
    .unwrap_or(s.len())
}

/// 裸令牌（scheme 后、已知前缀后）的结束位置。
fn token_end(s: &str) -> usize {
    s.find(|c: char| {
        !(c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '~' | '+' | '/' | '=' | ':'))
    })
    .unwrap_or(s.len())
}

fn skip_spaces(s: &str) -> usize {
    s.find(|c: char| c != ' ' && c != '\t').unwrap_or(s.len())
}

fn is_sensitive_key(normalized: &str, in_query: bool) -> bool {
    matches!(
        normalized,
        "apikey"
            | "accesstoken"
            | "refreshtoken"
            | "authtoken"
            | "clientsecret"
            | "secretkey"
            | "secretid"
            | "secret"
            | "password"
            | "passwd"
            | "pwd"
            | "token"
            | "signature"
            | "credential"
            | "sessionid"
    ) || normalized.ends_with("apikey")
        || normalized.ends_with("secret")
        || normalized.ends_with("password")
        || normalized.ends_with("token")
        || (in_query && normalized == "key")
}

/// 脱敏用户目录名：按宿主路径语义匹配，不枚举字面形态。
///
/// Windows 路径大小写不敏感、两种分隔符等价，盘符任意，用户名可含空格
/// （取到下一个分隔符为止）；UNC `\\server\Users\<name>` 同理。POSIX
/// 路径大小写敏感，只认 `/home/` 与 `/Users/` 的确切形态，避免误伤
/// URL 里的 `/users/` 段。
pub(crate) fn redact_user_paths(input: &str) -> String {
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
        // 盘符相对路径：C:Users\<name>（无分隔符，相对该盘当前目录）。
        let drive_relative_users = bytes.len() - i >= 8
            && bytes[i].is_ascii_alphabetic()
            && bytes[i + 1] == b':'
            && rest
                .get(2..7)
                .is_some_and(|u| u.eq_ignore_ascii_case("users"))
            && matches!(bytes[i + 7], b'\\' | b'/');
        // 根相对路径：\Users\<name>（相对当前盘根目录）。
        let root_relative_users = bytes.len() - i >= 7
            && bytes[i] == b'\\'
            && rest
                .get(1..6)
                .is_some_and(|u| u.eq_ignore_ascii_case("users"))
            && matches!(bytes[i + 6], b'\\' | b'/');
        let (prefix_len, marker) = if drive_users {
            (9, "%USER%")
        } else if drive_relative_users {
            (8, "%USER%")
        } else if root_relative_users {
            (7, "%USER%")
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

/// 脱敏用户目录名与常见密钥/令牌模式，避免写进日志、诊断包或反馈。
/// 用户目录部分见 `redact_user_paths`；反馈、日志、诊断包共用本函数，口径一致。
///
/// 按凭据的表示形态枚举，而不是只认某一种写法：`Authorization`/`Cookie`
/// 整值（scheme 名大小写不敏感，RFC 9110 §11.1）、裸 scheme（Bearer/Basic/
/// DeepL-Auth-Key 等）、敏感键名键值对（`api_key=`、`"secret_key": "..."`、
/// 查询参数 `?key=`、TC3 的 `Signature=`）、已知令牌前缀（`sk-`、`AIza`、
/// GitHub token）与 URL userinfo 密码（RFC 9110 §4.2.4 已弃用该形态，
/// 但用户仍可能把带密码的 base_url 写进配置）。只提及这些词的健康文本
/// （如 `token expired`、`key count=3`）不改动。
pub fn redact(s: &str) -> String {
    redact_credentials(&redact_user_paths(s))
}

fn redact_credentials(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < s.len() {
        let rest = &s[i..];
        // URL userinfo：scheme://user:password@host，只脱密码段。
        if let Some(authority) = rest.strip_prefix("://") {
            let auth_end = authority
                .find(|c: char| c.is_whitespace() || matches!(c, '/' | '?' | '#' | '"' | '\'' | ')'))
                .unwrap_or(authority.len());
            let authority = &authority[..auth_end];
            if let Some(at) = authority.rfind('@')
                && let Some(colon) = authority[..at].find(':')
                && colon + 1 < at
            {
                out.push_str("://");
                out.push_str(&authority[..=colon]);
                out.push_str("***@");
                i += 3 + at + 1;
                continue;
            }
            out.push_str("://");
            i += 3;
            continue;
        }
        let at_boundary = i == 0
            || !(bytes[i - 1].is_ascii_alphanumeric() || matches!(bytes[i - 1], b'_' | b'-'));
        if at_boundary && rest.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_') {
            let wlen = word_end(rest);
            let word = &rest[..wlen];
            let lower = word.to_ascii_lowercase();
            let after_word = &rest[wlen..];

            // 整值头：Authorization / Proxy-Authorization / Cookie / Set-Cookie。
            // 保留 scheme 名便于诊断，其余整行（或引号内整值）脱敏，
            // 覆盖 Basic、Digest 参数、TC3 Credential/Signature 等形态。
            if matches!(
                lower.as_str(),
                "authorization" | "proxy-authorization" | "cookie" | "set-cookie"
            ) {
                // 键的表示形态不止 `Name: value`：日志/诊断里还会出现
                // 键值对形（`cookie=session=...`、`authorization=Basic ...`）
                // 与 JSON 形（`"cookie": "session=..."`，键带引号）。
                // 只认冒号时这几类整值原样进日志；敏感键表里又没有
                // cookie/authorization，兜不住。分隔符认 `:` 与 `=`，
                // 键后可带一个闭合引号；值仍整段脱敏（cookie 值含
                // `;` 分隔的后续对、authorization 含 scheme 后凭据，
                // 按单值截断都会漏后半段）。
                let mut j = wlen;
                if rest[j..].starts_with(['"', '\'']) {
                    j += 1;
                }
                j += skip_spaces(&rest[j..]);
                if rest[j..].starts_with([':', '=']) {
                    let vstart = j + 1 + skip_spaces(&rest[j + 1..]);
                    let value = &rest[vstart..];
                    if let Some(quote) = value.chars().next().filter(|c| matches!(c, '"' | '\''))
                    {
                        out.push_str(&rest[..=vstart]);
                        out.push_str("***");
                        let close = value[1..].find(quote).map(|p| p + 1).unwrap_or(value.len());
                        i += vstart + close;
                    } else {
                        out.push_str(&rest[..vstart]);
                        let scheme_len = word_end(value);
                        let scheme = &value[..scheme_len];
                        if lower.ends_with("authorization")
                            && !scheme.is_empty()
                            && scheme.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                            && value[scheme_len..].starts_with([' ', '\t'])
                        {
                            out.push_str(scheme);
                            out.push_str(" ***");
                        } else {
                            out.push_str("***");
                        }
                        let line_end = value
                            .find(['\n', '}'])
                            .unwrap_or(value.len());
                        i += vstart + line_end;
                    }
                    continue;
                }
            }

            // 裸 scheme：Bearer/Basic/Digest/DeepL-Auth-Key 等 + 令牌。
            if matches!(
                lower.as_str(),
                "bearer" | "basic" | "digest" | "negotiate" | "deepl-auth-key"
            ) && after_word.starts_with([' ', '\t'])
            {
                let vstart = wlen + skip_spaces(after_word);
                let tend = token_end(&rest[vstart..]);
                if tend > 0 {
                    out.push_str(word);
                    out.push_str(" ***");
                    i += vstart + tend;
                    continue;
                }
            }

            // 已知令牌前缀（裸出现时）。
            let prefix_hit = [
                ("sk-", 12, "sk-***"),
                ("AIza", 16, "[REDACTED_TOKEN]"),
                ("github_pat_", 16, "[REDACTED_TOKEN]"),
                ("ghp_", 16, "[REDACTED_TOKEN]"),
                ("gho_", 16, "[REDACTED_TOKEN]"),
            ]
            .into_iter()
            .find(|(prefix, min_tail, _)| {
                rest.starts_with(prefix) && token_end(&rest[prefix.len()..]) >= *min_tail
            });
            if let Some((prefix, _, marker)) = prefix_hit {
                out.push_str(marker);
                i += prefix.len() + token_end(&rest[prefix.len()..]);
                continue;
            }

            // 敏感键名键值对：api_key=、"secret_key": "..."、x-api-key:、?key= 等。
            let normalized: String = lower.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
            let in_query = i > 0 && matches!(bytes[i - 1], b'?' | b'&');
            if is_sensitive_key(&normalized, in_query) {
                let mut j = wlen;
                if rest[j..].starts_with(['"', '\'']) {
                    j += 1;
                }
                j += skip_spaces(&rest[j..]);
                if rest[j..].starts_with(['=', ':']) {
                    j += 1;
                    j += skip_spaces(&rest[j..]);
                    let quote = rest[j..]
                        .chars()
                        .next()
                        .filter(|c| matches!(c, '"' | '\''));
                    let vstart = j + usize::from(quote.is_some());
                    let vend = match quote {
                        Some(q) => rest[vstart..]
                            .find(q)
                            .map(|p| vstart + p)
                            .unwrap_or(rest.len()),
                        None => vstart + value_end(&rest[vstart..]),
                    };
                    let value = &rest[vstart..vend];
                    if !value.is_empty() && value != "***" && !value.starts_with("[REDACTED") {
                        out.push_str(&rest[..vstart]);
                        out.push_str("***");
                        i += vend;
                        continue;
                    }
                }
            }
        }
        let ch = rest.chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// 将 Unix 秒时间戳转为 `(YYYY-MM-DD, HH:MM:SS)`（UTC，零外部依赖）。
fn utc_date_time(secs: u64) -> (String, String) {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hh = rem / 3600;
    let mm = (rem % 3600) / 60;
    let ss = rem % 60;
    // Howard Hinnant civil_from_days 算法
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    (
        format!("{y:04}-{m:02}-{d:02}"),
        format!("{hh:02}:{mm:02}:{ss:02}"),
    )
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn write_log(level: &str, msg: &str) {
    let dir = match log_dir_slot().lock() {
        Ok(g) => g.clone(),
        Err(_) => None,
    };
    let Some(dir) = dir else {
        return;
    };
    let (date, time) = utc_date_time(now_secs());
    let path = dir.join(format!("unilang-{date}.log"));
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let clean = redact(msg).replace('\n', " \\n ");
        let _ = writeln!(f, "[{date}T{time}Z] [{level}] {clean}");
    }
}

pub fn log_info(msg: &str) {
    write_log("INFO", msg);
}

pub fn log_warn(msg: &str) {
    write_log("WARN", msg);
}

pub fn log_error(msg: &str) {
    write_log("ERROR", msg);
}

fn prune_old_logs(dir: &Path, keep_days: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("unilang-") && n.ends_with(".log"))
        })
        .collect();
    files.sort();
    if files.len() > keep_days {
        for old in &files[..files.len() - keep_days] {
            let _ = std::fs::remove_file(old);
        }
    }
}

/// 读取最近 N 行脱敏日志（按文件时间倒序取最新日志文件）。
pub fn recent_log_lines(data_dir: &Path, max_lines: usize) -> Vec<String> {
    let dir = data_dir.join("logs");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut files: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("unilang-") && n.ends_with(".log"))
        })
        .collect();
    files.sort();
    let mut lines = Vec::new();
    for path in files.into_iter().rev().take(2) {
        if let Ok(text) = std::fs::read_to_string(&path) {
            let mut file_lines: Vec<String> = text.lines().map(redact).collect();
            file_lines.reverse();
            for l in file_lines {
                lines.push(l);
                if lines.len() >= max_lines {
                    break;
                }
            }
        }
        if lines.len() >= max_lines {
            break;
        }
    }
    lines.reverse();
    lines
}

/// 列出 `<data_dir>/backups` 下的最近数据库快照。
pub fn list_backups(data_dir: &Path) -> Vec<Value> {
    let dir = data_dir.join("backups");
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return Vec::new();
    };
    let mut rows: Vec<(u64, String, u64)> = entries
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            if !name.ends_with(".db") {
                return None;
            }
            let meta = e.metadata().ok()?;
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs())
                .unwrap_or(0);
            Some((mtime, name, meta.len()))
        })
        .collect();
    rows.sort_by_key(|a| std::cmp::Reverse(a.0));
    rows.into_iter()
        .take(15)
        .map(|(mtime, name, size_bytes)| {
            json!({
                "name": name,
                "size_bytes": size_bytes,
                "modified_at": mtime,
            })
        })
        .collect()
}

/// 手动触发一次紧致快照备份，保留最近 10 份手动备份。
pub fn create_manual_backup(
    store: &Store,
    data_dir: &Path,
) -> Result<Value, unilang_store::StoreError> {
    let dir = data_dir.join("backups");
    let ts = now_secs();
    let name = format!("unilang-manual-{ts}.db");
    let dest = dir.join(&name);
    store.backup_to(&dest)?;
    let size_bytes = std::fs::metadata(&dest).map(|m| m.len()).unwrap_or(0);
    // 清理超出 10 份的旧手动备份。
    if let Ok(entries) = std::fs::read_dir(&dir) {
        let mut snaps: Vec<(SystemTime, PathBuf)> = entries
            .flatten()
            .filter_map(|e| {
                let n = e.file_name().to_string_lossy().into_owned();
                if n.starts_with("unilang-manual-") && n.ends_with(".db") {
                    let mt = e
                        .metadata()
                        .ok()
                        .and_then(|m| m.modified().ok())
                        .unwrap_or(UNIX_EPOCH);
                    Some((mt, e.path()))
                } else {
                    None
                }
            })
            .collect();
        snaps.sort_by_key(|a| std::cmp::Reverse(a.0));
        for (_, old) in snaps.into_iter().skip(10) {
            let _ = std::fs::remove_file(old);
        }
    }
    log_info(&format!("手动数据库备份完成：{name} ({size_bytes} bytes)"));
    Ok(json!({
        "name": name,
        "path": dest.to_string_lossy(),
        "size_bytes": size_bytes,
        "created_at": ts,
    }))
}

/// 组装完整脱敏诊断包 JSON（不含任何 API Key 或令牌）。
pub fn build_diagnostics(
    store: &Store,
    db_path: &Path,
    engines_path: &Path,
    data_dir: &Path,
) -> Value {
    let db_size = std::fs::metadata(db_path).map(|m| m.len()).unwrap_or(0);
    let schema_version = store.schema_version().unwrap_or(0);
    let (mods, units, translations) = store.db_stats().unwrap_or((0, 0, 0));
    let engines: Vec<Value> = unilang_ops::env::load_engines_or_empty(engines_path)
        .unwrap_or_default()
        .engines
        .into_iter()
        .map(|e| {
            json!({
                "id": e.id,
                "kind": e.kind,
                "enabled": e.enabled,
                "model": e.model,
                "base_url": e.base_url.as_deref().map(redact),
                "has_key": e.key.as_ref().is_some_and(|k| k.is_set()),
            })
        })
        .collect();
    let (date, time) = utc_date_time(now_secs());
    json!({
        "generated_at": format!("{date}T{time}Z"),
        "version": env!("CARGO_PKG_VERSION"),
        "os": std::env::consts::OS,
        "arch": std::env::consts::ARCH,
        "database": {
            "schema_version": schema_version,
            "size_bytes": db_size,
            "mods": mods,
            "units": units,
            "translations": translations,
        },
        "engines": engines,
        "backups": list_backups(data_dir),
        "recent_logs": recent_log_lines(data_dir, 150),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_masks_api_keys_and_bearer_tokens() {
        let raw = "Authorization: Bearer abcdef123456, key=sk-proj-1234567890abcdef";
        let clean = redact(raw);
        assert!(!clean.contains("abcdef123456"));
        assert!(!clean.contains("1234567890abcdef"));
        assert!(clean.contains("Bearer ***"));
        // Authorization 整值脱敏会吃掉同行后续内容；sk- 前缀单独验证。
        assert!(redact(&["key=sk-", "proj-", "1234567890abcdef"].concat()).contains("sk-***"));
    }

    #[test]
    fn redact_covers_credential_forms() {
        // 本应用实际出现的凭据形态：自定义 api-key 头、DeepL、腾讯 TC3、
        // Google 查询参数与 AIza、JSON secret、Cookie、小写 scheme。
        let secret = "SECRETVALUE123456";
        for raw in [
            format!("api_key={secret}"),
            format!("api-key: {secret}"),
            format!("x-api-key: {secret}"),
            format!("Authorization: Basic {secret}"),
            format!("authorization: bearer {secret}"),
            format!("Authorization: DeepL-Auth-Key {secret}:fx"),
            format!("DeepL-Auth-Key {secret}:fx"),
            format!(
                "Authorization: TC3-HMAC-SHA256 Credential=AKIDEXAMPLE/20261219, Signature={secret}"
            ),
            format!("Signature={secret}"),
            format!("{{\"secret_key\": \"{secret}\"}}"),
            format!("access_token={secret}"),
            format!("clientSecret: {secret}"),
            format!("https://example.com/v2?key={secret}&q=hi"),
            format!("key AIza{secret}"),
            format!("token ghp_{secret}"),
            format!("Cookie: session={secret}"),
            format!("cookie=unilang_session={secret}; theme=dark"),
            format!("set-cookie=unilang_session={secret}; Path=/; HttpOnly"),
            format!("authorization=Basic {secret}"),
            format!("proxy-authorization=Basic {secret}"),
            format!("{{\"cookie\": \"unilang_session={secret}\"}}"),
            format!("{{'cookie': 'unilang_session={secret}'}}"),
            format!("{{\"set-cookie\": \"unilang_session={secret}; Path=/\"}}"),
            format!("{{\"authorization\": \"Basic {secret}\"}}"),
            format!("{{\"proxy-authorization\": \"Basic {secret}\"}}"),
            format!("https://user:{secret}@example.com/v1"),
        ] {
            let clean = redact(&raw);
            assert!(!clean.contains(secret));
            assert!(!clean.contains("AKIDEXAMPLE"));
        }
        // 健康参数保留：查询串里非敏感参数不被吃掉。
        let clean = redact(&format!("https://example.com/v2?key={secret}&q=hi"));
        assert!(clean.contains("&q=hi"), "clean={clean}");
        let clean = redact(&format!("https://user:{secret}@example.com/v1"));
        assert!(clean.contains("https://user:***@example.com/v1"), "clean={clean}");
    }

    #[test]
    fn redact_covers_user_path_forms() {
        // 诊断包/日志与反馈同口径：各种 Windows 路径形态与 POSIX 形态
        // 的用户名都不得出现在导出文本里。
        for raw in [
            r"err C:\Users\alice\AppData\Local",
            r"err c:/users/alice/AppData",
            r"err C:Users\alice\AppData",
            r"err \Users\alice\AppData\Local",
            r"err \\fileserver\Users\alice\mods",
            "err /home/alice/mods",
            "err /Users/alice/mods",
        ] {
            let clean = redact(raw);
            assert!(!clean.contains("alice"), "raw={raw} clean={clean}");
        }
        // 健康文本保留：非用户目录路径与小写 URL 段不误伤。
        for raw in [
            r"mod at D:\SteamLibrary\steamapps\workshop\123 failed",
            "see https://example.com/users/alice/profile",
        ] {
            assert_eq!(redact(raw), raw);
        }
    }

    #[test]
    fn redact_keeps_healthy_text() {
        for raw in [
            "token expired, author: bob, key count=3",
            "Authorization header missing",
            "cookie count=3",
            "cookies=chocolate",
            "{\"cookie_count\": 3}",
            "monkey=banana",
            "secret = { env = \"UNILANG_DEEPL_KEY\" }",
            "https://api.deepseek.com/v1",
            "mod count=42, signature check passed",
        ] {
            assert_eq!(redact(raw), raw);
        }
    }
}
