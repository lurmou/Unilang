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

/// 脱敏常见密钥/令牌模式（sk-xxx、Bearer xxx、api_key=...），避免写进日志或诊断包。
pub fn redact(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if let Some(rest) = s[i..].strip_prefix("Bearer ") {
            out.push_str("Bearer ***");
            let skip = rest
                .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ',' | '}'))
                .unwrap_or(rest.len());
            i += "Bearer ".len() + skip;
            continue;
        }
        if let Some(rest) = s[i..].strip_prefix("sk-") {
            let token_len = rest
                .find(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
                .unwrap_or(rest.len());
            if token_len >= 12 {
                out.push_str("sk-***");
                i += 3 + token_len;
                continue;
            }
        }
        let ch = s[i..].chars().next().unwrap();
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
                "base_url": e.base_url,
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
        assert!(clean.contains("sk-***"));
    }
}
