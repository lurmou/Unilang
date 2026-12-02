//! 后台服务 `unilang serve`（架构文档 §1、§11）：
//!
//! - 只监听 127.0.0.1；校验 Host 头（防 DNS 重绑定）；除健康检查外所有接口都要令牌。
//! - 令牌每次启动随机生成，写进数据目录的 `server.json` 给 CLI 等本机工具读；
//!   浏览器页面通过同源请求 `/api/session` 取得（跨站页面读不到响应）。
//! - 读接口用一个连接；耗时任务（导入、维护、机翻、个人汉化包）在单独的工作线程串行执行。
//! - 事件用 SSE 推送（`/api/events`）。
//! - 定时维护：按 `settings.toml` 的间隔排一个维护任务，可选同时更新个人汉化包。

mod api;
pub mod jobs;
mod ui;

use std::net::SocketAddr;
use std::path::PathBuf;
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
    pub port: u16,
    pub db: PathBuf,
    pub engines: PathBuf,
    pub data_dir: PathBuf,
    /// 额外的游戏配置目录。
    pub profiles: Option<PathBuf>,
    /// 是否启动定时维护（测试里关掉）。
    pub scheduler: bool,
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
    pub db: Mutex<Store>,
    pub reg: Arc<Registry>,
    pub runner: jobs::Runner,
    pub token: String,
    pub port: u16,
    pub settings_path: PathBuf,
    pub settings: Mutex<Settings>,
    pub engines_path: PathBuf,
    /// 慢的只读操作（打包预览要读很多游戏文件）用单独的连接，不占住主连接。
    pub db_path: PathBuf,
    /// 最近一次「试一句」失败的原因（引擎 id → 错误），列表里显示用；只在内存里。
    pub engine_tests: Mutex<std::collections::HashMap<String, serde_json::Value>>,
}

fn random_token() -> Result<String> {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("生成令牌失败：{e}"))?;
    Ok(hex::encode(b))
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
    let mut reg = Registry::builtin()?;
    if let Some(p) = &cfg.profiles {
        reg.load_dir(p)?;
    }
    let reg = Arc::new(reg);
    let store = Store::open(&cfg.db).with_context(|| format!("打开数据库 {}", cfg.db.display()))?;
    let settings_path = cfg.data_dir.join("settings.toml");
    let settings = Settings::load(&settings_path)?;

    let listener = tokio::net::TcpListener::bind(SocketAddr::from(([127, 0, 0, 1], cfg.port)))
        .await
        .with_context(|| format!("端口 {} 被占用", cfg.port))?;
    let addr = listener.local_addr()?;
    let token = random_token()?;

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
        reg,
        runner,
        token: token.clone(),
        port: addr.port(),
        settings_path,
        settings: Mutex::new(settings),
        engines_path: cfg.engines.clone(),
        db_path: cfg.db.clone(),
        engine_tests: Default::default(),
    });

    let info = ServerInfo {
        port: addr.port(),
        token: token.clone(),
        pid: std::process::id(),
        started_at: now(),
    };
    let info_file = info_path(&cfg.data_dir);
    if cfg.port != 0 {
        std::fs::write(&info_file, serde_json::to_string_pretty(&info)?)
            .with_context(|| format!("写入 {}", info_file.display()))?;
    }
    if cfg.scheduler {
        tokio::spawn(scheduler(state.clone()));
    }
    if let Some(tx) = ready {
        let _ = tx.send((addr, token));
    }

    let app = api::router(state.clone())
        .merge(ui::router())
        .with_state(state);
    let res = axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await;
    if cfg.port != 0 {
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
