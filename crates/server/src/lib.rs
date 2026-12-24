//! 后台服务 `unilang serve`（架构文档 §1、§11）：
//!
//! - 只监听 127.0.0.1；校验 Host 头（防 DNS 重绑定）；除健康检查外所有接口都要令牌。
//! - 令牌每次启动随机生成，写进数据目录的 `server.json` 给 CLI 等本机工具读；
//!   浏览器页面通过同源请求 `/api/session` 取得（跨站页面读不到响应）。
//! - 读接口用一个连接；耗时任务（导入、维护、机翻、个人汉化包）在单独的工作线程串行执行。
//! - 事件用 SSE 推送（`/api/events`）。
//! - 定时维护：按 `settings.toml` 的间隔排一个维护任务，可选同时更新个人汉化包。

mod api;
mod api_ai;
mod cloud_sync;
pub(crate) mod diag;
pub mod ecosystem;
mod feedback;
pub mod jobs;
mod ui;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;
use unilang_profiles::Registry;
use unilang_store::Store;

pub(crate) fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub const DEFAULT_PORT: u16 = 47821;

/// 译前 / 译后替换规则配置项（保存在 `settings.toml`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextRule {
    pub pattern: String,
    #[serde(default)]
    pub replace: String,
    #[serde(default)]
    pub regex: bool,
    #[serde(default = "yes")]
    pub enabled: bool,
}

/// `settings.toml`：后台服务的行为设置。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Settings {
    /// 定时维护间隔（分钟）；0 表示关闭。
    #[serde(default = "default_every")]
    pub maintain_every_min: u64,
    /// 维护时是否查询 Steam Web API。
    #[serde(default = "yes")]
    pub remote: bool,
    /// 每轮维护后自动更新个人汉化包的游戏（例如 `["barotrauma"]`）。游戏运行时会自动跳过。
    #[serde(default)]
    pub auto_play: Vec<String>,
    /// 个人模式里不汉化的 mod：游戏 id → mod 目录。
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub play_exclude: std::collections::BTreeMap<String, Vec<String>>,
    /// 自定义文本保护正则（禁翻标签/固定词，送翻前掩码、译后无损还原）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub protect_patterns: Vec<String>,
    /// 译前替换规则（送翻前作用于原文）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pre_replace: Vec<TextRule>,
    /// 译后替换规则（还原占位符后、写库前作用于译文）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub post_replace: Vec<TextRule>,
}

fn default_every() -> u64 {
    30
}
fn yes() -> bool {
    true
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            maintain_every_min: default_every(),
            remote: true,
            auto_play: Vec::new(),
            play_exclude: Default::default(),
            protect_patterns: Vec::new(),
            pre_replace: Vec::new(),
            post_replace: Vec::new(),
        }
    }
}

impl Settings {
    pub fn load(path: &std::path::Path) -> Result<Settings> {
        if !path.exists() {
            return Ok(Settings::default());
        }
        let text =
            std::fs::read_to_string(path).with_context(|| format!("读取 {}", path.display()))?;
        toml::from_str(&text).with_context(|| format!("{} 格式不对", path.display()))
    }

    pub fn save(&self, path: &std::path::Path) -> Result<()> {
        let text = format!(
            "# Unilang 后台服务设置（界面里修改也会写回这里）\n{}",
            toml::to_string(self).context("序列化设置")?
        );
        std::fs::write(path, text).with_context(|| format!("写入 {}", path.display()))
    }
}

#[derive(Debug, Clone)]
pub struct ServeConfig {
    /// 监听地址，默认 `127.0.0.1`（自部署填 `0.0.0.0` 或 `::`）。
    pub host: String,
    pub port: u16,
    pub db: PathBuf,
    pub engines: PathBuf,
    pub data_dir: PathBuf,
    /// 额外的游戏配置目录。
    pub profiles: Option<PathBuf>,
    /// 是否启动定时维护（测试里关掉）。
    pub scheduler: bool,
    /// 可选访问密码（设置后需登录获取 HttpOnly Cookie 才能访问 API）。
    pub password: Option<String>,
    /// 空闲自动退出分钟数（无活跃任务且连续 N 分钟无请求时优雅退出；None 表示常驻）。
    pub idle_exit_min: Option<u64>,
    /// 是否向 `%LOCALAPPDATA%\LurmouSuite\apps\unilang.json` 写入生态发现名片。
    /// 使用 `--data-dir` / `UNILANG_DATA_DIR` 做隔离测试时设为 `false`，避免污染真实用户环境。
    pub register_ecosystem: bool,
}

/// 写在数据目录里、给本机其他工具发现服务用。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerInfo {
    pub port: u16,
    pub token: String,
    pub pid: u32,
    pub started_at: i64,
}

pub fn info_path(data_dir: &std::path::Path) -> PathBuf {
    data_dir.join("server.json")
}

pub(crate) struct AppState {
    /// 写连接（单写者串行，配合 SQLite WAL 与只读连接池并发）。
    pub db: Mutex<Store>,
    /// WAL 只读连接池：前台翻页、单条详情、反查、告警统计走只读池，不被批量写入阻塞。
    pub read_pool: Vec<Mutex<Store>>,
    pub read_rr: AtomicUsize,
    pub reg: Arc<Registry>,
    pub runner: jobs::Runner,
    pub token: String,
    pub port: u16,
    /// 非本机监听或设置了访问密码时为 true（允许反向代理/域名访问，启用服务端 UI 适配）。
    pub server_mode: bool,
    pub password: Option<String>,
    /// 服务端会话表（按设备独立签发、支持单端退出与全端吊销，持久化到 sessions.json）。
    pub sessions: Mutex<SessionStore>,
    /// 按客户端 IP 计数的登录失败时间戳（防爆破限流）。
    pub login_fails: Mutex<std::collections::HashMap<String, Vec<i64>>>,
    pub settings_path: PathBuf,
    pub settings: Mutex<Settings>,
    pub engines_path: PathBuf,
    pub data_dir: PathBuf,
    /// 慢的只读操作（打包预览要读很多游戏文件）用单独的连接，不占住主连接。
    pub db_path: PathBuf,
    /// 最近一次「试一句」失败的原因（引擎 id → 错误），列表里显示用；只在内存里。
    pub engine_tests: Mutex<std::collections::HashMap<String, serde_json::Value>>,
    /// 生态契约（`mod.translate.v1`）异步任务表。
    pub eco_jobs: ecosystem::EcoJobs,
    /// 最近一次收到请求的时间戳（Unix 秒），供 `--idle-exit-min` 判断空闲。
    pub last_activity: AtomicI64,
}

pub(crate) fn random_token() -> Result<String> {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("生成令牌失败：{e}"))?;
    Ok(hex::encode(b))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct SessionEntry {
    pub id: String,
    pub created_at: i64,
    pub expires_at: i64,
    #[serde(default)]
    pub ua: String,
}

pub(crate) struct SessionStore {
    path: Option<PathBuf>,
    entries: Vec<SessionEntry>,
}

impl SessionStore {
    pub(crate) fn load(data_dir: &std::path::Path, persist: bool) -> Self {
        let path = persist.then(|| data_dir.join("sessions.json"));
        let mut entries: Vec<SessionEntry> = path
            .as_ref()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        let t = now();
        entries.retain(|e| e.expires_at > t);
        Self { path, entries }
    }

    fn flush(&self) {
        if let Some(p) = &self.path
            && let Ok(json) = serde_json::to_string_pretty(&self.entries)
        {
            let _ = std::fs::write(p, json);
        }
    }

    pub(crate) fn create(&mut self, ua: String) -> Result<String> {
        let t = now();
        self.entries.retain(|e| e.expires_at > t);
        let id = random_token()?;
        self.entries.push(SessionEntry {
            id: id.clone(),
            created_at: t,
            expires_at: t + 30 * 24 * 3600,
            ua: ua.chars().take(120).collect(),
        });
        if self.entries.len() > 64 {
            let drain = self.entries.len() - 64;
            self.entries.drain(0..drain);
        }
        self.flush();
        Ok(id)
    }

    pub(crate) fn is_valid(&self, id: &str) -> bool {
        let t = now();
        self.entries.iter().any(|e| {
            e.expires_at > t
                && e.id.len() == id.len()
                && e.id
                    .bytes()
                    .zip(id.bytes())
                    .fold(0u8, |acc, (x, y)| acc | (x ^ y))
                    == 0
        })
    }

    pub(crate) fn revoke(&mut self, id: &str) {
        let before = self.entries.len();
        self.entries.retain(|e| e.id != id);
        if self.entries.len() != before {
            self.flush();
        }
    }

    pub(crate) fn revoke_all(&mut self) -> usize {
        let n = self.entries.len();
        self.entries.clear();
        self.flush();
        n
    }
}

/// 回环判定按解析后的 IP，不按字符串枚举：127.0.0.0/8 全段与 ::1 的
/// 展开写法都是回环，字符串白名单会把 127.0.0.2 误判成对外监听，
/// 从而关掉 Host 校验（DNS 重绑定防线）。IPv4-mapped 形态
/// （::ffff:127.0.0.1）实际绑定的也是 IPv4 回环，一并认。
pub(crate) fn is_loopback_ip(ip: std::net::IpAddr) -> bool {
    ip.is_loopback()
        || matches!(ip, std::net::IpAddr::V6(v6) if v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback()))
}

async fn shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}

/// 已有服务在运行就返回它的信息。
pub fn running_instance(data_dir: &std::path::Path) -> Option<ServerInfo> {
    let text = std::fs::read_to_string(info_path(data_dir)).ok()?;
    let info: ServerInfo = serde_json::from_str(&text).ok()?;
    let addr = SocketAddr::from(([127, 0, 0, 1], info.port));
    std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(300)).ok()?;
    Some(info)
}

/// 启动服务并一直运行到 Ctrl+C。`ready` 收到实际监听地址（端口 0 时由系统分配）。
pub async fn serve(
    cfg: ServeConfig,
    ready: Option<tokio::sync::oneshot::Sender<(SocketAddr, String)>>,
) -> Result<()> {
    if cfg.port != 0
        && let Some(i) = running_instance(&cfg.data_dir)
    {
        anyhow::bail!(
            "后台服务已在运行：http://127.0.0.1:{}/（进程 {}）",
            i.port,
            i.pid
        );
    }
    if cfg.port != 0 {
        diag::init_logs(&cfg.data_dir);
    }
    let mut reg = Registry::builtin()?;
    if let Some(p) = &cfg.profiles {
        reg.load_dir(p)?;
    }
    let reg = Arc::new(reg);
    let store = Store::open(&cfg.db).with_context(|| format!("打开数据库 {}", cfg.db.display()))?;
    let mut read_pool = Vec::with_capacity(4);
    for _ in 0..4 {
        read_pool
            .push(Mutex::new(Store::open_readonly(&cfg.db).with_context(
                || format!("打开只读数据库 {}", cfg.db.display()),
            )?));
    }
    let settings_path = cfg.data_dir.join("settings.toml");
    let settings = Settings::load(&settings_path)?;

    let bind_host = if cfg.host.trim().is_empty() {
        "127.0.0.1"
    } else {
        cfg.host.trim()
    };
    let ip: std::net::IpAddr = bind_host
        .parse()
        .with_context(|| format!("无效的监听地址：{bind_host}"))?;
    let password = cfg
        .password
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let server_mode = !is_loopback_ip(ip) || password.is_some();

    let listener = tokio::net::TcpListener::bind(SocketAddr::from((ip, cfg.port)))
        .await
        .with_context(|| format!("监听 {bind_host}:{} 失败（端口可能被占用）", cfg.port))?;
    let addr = listener.local_addr()?;
    let token = random_token()?;
    let sessions = SessionStore::load(&cfg.data_dir, cfg.port != 0);

    let (events, _) = broadcast::channel(256);
    let runner = jobs::Runner::start(
        jobs::Paths {
            db: cfg.db.clone(),
            engines: cfg.engines.clone(),
            backups: cfg.data_dir.join("backups"),
            settings: settings_path.clone(),
        },
        reg.clone(),
        events,
    );
    let state = Arc::new(AppState {
        db: Mutex::new(store),
        read_pool,
        read_rr: AtomicUsize::new(0),
        reg,
        runner,
        token: token.clone(),
        port: addr.port(),
        server_mode,
        password: password.clone(),
        sessions: Mutex::new(sessions),
        login_fails: Mutex::new(std::collections::HashMap::new()),
        settings_path,
        settings: Mutex::new(settings),
        engines_path: cfg.engines.clone(),
        data_dir: cfg.data_dir.clone(),
        db_path: cfg.db.clone(),
        engine_tests: Default::default(),
        eco_jobs: ecosystem::EcoJobs::new(),
        last_activity: AtomicI64::new(now()),
    });

    let info = ServerInfo {
        port: addr.port(),
        token: token.clone(),
        pid: std::process::id(),
        started_at: now(),
    };
    let info_file = info_path(&cfg.data_dir);
    if cfg.port != 0 {
        let info_tmp = cfg.data_dir.join("server.json.tmp");
        std::fs::write(&info_tmp, serde_json::to_string_pretty(&info)?)
            .with_context(|| format!("写入 {}", info_tmp.display()))?;
        std::fs::rename(&info_tmp, &info_file)
            .with_context(|| format!("更新 {}", info_file.display()))?;
        if cfg.register_ecosystem {
            ecosystem::register_app_card(&cfg.data_dir);
        }
    }
    if cfg.scheduler {
        tokio::spawn(scheduler(state.clone()));
    }
    if let Some(tx) = ready {
        let _ = tx.send((addr, token));
    }

    if cfg.port != 0 {
        diag::log_info(&format!(
            "Unilang 服务已启动：http://{addr}/ (v{}, mode={}, auth={})",
            env!("CARGO_PKG_VERSION"),
            if server_mode { "server" } else { "local" },
            if password.is_some() {
                "password"
            } else {
                "none"
            },
        ));
    }
    let idle_notify = Arc::new(tokio::sync::Notify::new());
    if let Some(mins) = cfg.idle_exit_min.filter(|&m| m > 0) {
        let st_idle = state.clone();
        let notify = idle_notify.clone();
        tokio::spawn(async move {
            let limit_secs = (mins * 60) as i64;
            loop {
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
                let idle_secs = now() - st_idle.last_activity.load(Ordering::Relaxed);
                if idle_secs < limit_secs {
                    continue;
                }
                let has_main_job = st_idle
                    .runner
                    .jobs
                    .lock()
                    .map(|j| j.has_active())
                    .unwrap_or(false);
                if !has_main_job && !st_idle.eco_jobs.has_active() {
                    diag::log_info(&format!("Unilang 无头服务连续 {mins} 分钟空闲，优雅退出"));
                    notify.notify_one();
                    break;
                }
            }
        });
    }
    let app = api::router(state.clone())
        .merge(ui::router())
        .with_state(state.clone());
    let res = axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            tokio::select! {
                _ = shutdown_signal() => {},
                _ = idle_notify.notified() => {},
            }
        })
        .await;
    if let Ok(store) = state.db.lock() {
        store.optimize_and_checkpoint();
    }
    if cfg.port != 0 {
        diag::log_info("Unilang 服务已优雅退出");
        let _ = std::fs::remove_file(&info_file);
    }
    res.context("服务异常退出")
}

/// 定时维护：每隔设定的分钟数排一次维护；同类任务未完成时不重复排。
async fn scheduler(state: Arc<AppState>) {
    // 启动后先等一分钟，避免和界面首次加载抢数据库。
    tokio::time::sleep(std::time::Duration::from_secs(60)).await;
    loop {
        let s = state.settings.lock().expect("设置锁").clone();
        if s.maintain_every_min > 0 {
            let kind = jobs::JobKind::Sync {
                mod_id: None,
                offline: !s.remote,
            };
            if !state
                .runner
                .jobs
                .lock()
                .expect("任务表锁")
                .pending_same(&kind)
            {
                state.runner.submit(kind, true);
                for g in &s.auto_play {
                    state.runner.submit(
                        jobs::JobKind::PlaySync {
                            game: g.clone(),
                            game_dir: None,
                            no_engines: false,
                            limit: None,
                        },
                        true,
                    );
                }
            }
        }
        let wait = s.maintain_every_min.clamp(1, 24 * 60);
        tokio::time::sleep(std::time::Duration::from_secs(wait * 60)).await;
    }
}

#[cfg(test)]
mod tests;
