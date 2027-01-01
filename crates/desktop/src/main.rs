//! Unilang 桌面外壳（架构文档 M4）：窗口 + 托盘 + 开机自启。
//!
//! 外壳本身不含业务：它在进程内启动后台服务（`unilang_server::serve`），
//! 窗口打开 `http://127.0.0.1:<端口>/`。如果已经有一个服务在跑（比如命令行 `unilang serve`），
//! 就直接连它，不再启动第二个。
//!
//! 窗口加载的是本机网页，不授予任何 Tauri IPC 权限；界面只通过 HTTP 接口工作。

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use std::io::Write;
use std::path::Path;
use std::time::Duration;

use tauri::menu::{CheckMenuItem, Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, WebviewUrl, WebviewWindowBuilder, WindowEvent};
use tauri_plugin_autostart::{MacosLauncher, ManagerExt};

const HIDDEN_ARG: &str = "--hidden";

fn log(data_dir: &Path, msg: &str) {
    let path = data_dir.join("desktop.log");
    // 超过 2 MB 时自动轮转一次，避免日志长期无限膨胀。
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > 2 * 1024 * 1024) {
        let _ = std::fs::rename(&path, data_dir.join("desktop.log.1"));
    }
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let ts = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let _ = writeln!(f, "[{ts}] {msg}");
    }
}

/// 启动（或连接已有的）后台服务，返回界面地址。
fn ensure_server(data_dir: &Path) -> anyhow::Result<(String, bool)> {
    if let Some(i) = unilang_server::running_instance(data_dir) {
        return Ok((format!("http://127.0.0.1:{}/", i.port), false));
    }
    let cfg = unilang_server::ServeConfig {
        host: "127.0.0.1".into(),
        port: unilang_server::DEFAULT_PORT,
        db: unilang_ops::env::default_db()?,
        engines: unilang_ops::env::default_engines()?,
        data_dir: data_dir.to_path_buf(),
        profiles: None,
        scheduler: true,
        password: None,
        idle_exit_min: None,
        register_ecosystem: true,
    };
    let (tx, rx) = std::sync::mpsc::channel::<anyhow::Result<u16>>();
    let dir = data_dir.to_path_buf();
    std::thread::Builder::new()
        .name("unilang-server".into())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    let _ = tx.send(Err(e.into()));
                    return;
                }
            };
            rt.block_on(async move {
                let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
                let server = tokio::spawn(unilang_server::serve(cfg, Some(ready_tx)));
                match ready_rx.await {
                    Ok((addr, _)) => {
                        let _ = tx.send(Ok(addr.port()));
                    }
                    Err(_) => {
                        // serve 在就绪前就返回了：把它的错误传回去。
                        let err = match server.await {
                            Ok(Err(e)) => e,
                            Ok(Ok(())) => anyhow::anyhow!("服务意外退出"),
                            Err(e) => anyhow::anyhow!("服务线程异常：{e}"),
                        };
                        let _ = tx.send(Err(err));
                        return;
                    }
                }
                if let Ok(Err(e)) = server.await {
                    log(&dir, &format!("后台服务退出：{e:#}"));
                }
            });
        })?;
    let port = rx
        .recv_timeout(Duration::from_secs(20))
        .map_err(|_| anyhow::anyhow!("后台服务 20 秒内没有启动"))??;
    Ok((format!("http://127.0.0.1:{port}/"), true))
}

fn show(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

fn main() {
    let data_dir = match unilang_ops::env::data_dir() {
        Ok(d) => d,
        Err(e) => {
            eprintln!("{e:#}");
            std::process::exit(2);
        }
    };
    let hidden = std::env::args().any(|a| a == HIDDEN_ARG);
    let (url, owns_server) = match ensure_server(&data_dir) {
        Ok(v) => v,
        Err(e) => {
            log(&data_dir, &format!("启动失败：{e:#}"));
            eprintln!("启动失败：{e:#}");
            std::process::exit(2);
        }
    };
    let quit_dir = data_dir.clone();

    let result = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show(app)
        }))
        .plugin(tauri_plugin_autostart::init(
            MacosLauncher::LaunchAgent,
            Some(vec![HIDDEN_ARG]),
        ))
        .setup(move |app| {
            let parsed: tauri::Url = url.parse()?;
            let win = WebviewWindowBuilder::new(app, "main", WebviewUrl::External(parsed))
                .title("Unilang")
                .inner_size(1440.0, 900.0)
                .min_inner_size(960.0, 600.0)
                .visible(!hidden)
                .build()?;
            let drop_win = win.clone();
            win.on_window_event(move |ev| {
                if let tauri::WindowEvent::DragDrop(tauri::DragDropEvent::Drop { paths, .. }) = ev {
                    let dirs: Vec<String> = paths
                        .iter()
                        .filter(|p| p.is_dir())
                        .map(|p| p.to_string_lossy().into_owned())
                        .collect();
                    if !dirs.is_empty()
                        && let Ok(payload) = serde_json::to_string(&dirs)
                    {
                        let js = format!(
                            "window.dispatchEvent(new CustomEvent('unilang:drop-folders',{{detail:{{paths:{payload}}}}}));"
                        );
                        let _ = drop_win.eval(&js);
                    }
                }
            });

            let open = MenuItem::with_id(app, "open", "打开 Unilang", true, None::<&str>)?;
            let auto_on = app.autolaunch().is_enabled().unwrap_or(false);
            let auto = CheckMenuItem::with_id(
                app,
                "autostart",
                "开机时启动（后台）",
                true,
                auto_on,
                None::<&str>,
            )?;
            let quit = MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?;
            let sep = PredefinedMenuItem::separator(app)?;
            let menu = Menu::with_items(app, &[&open, &auto, &sep, &quit])?;
            let auto_item = auto.clone();
            let mut tray = TrayIconBuilder::with_id("main")
                .tooltip(if owns_server {
                    "Unilang（后台服务运行中）"
                } else {
                    "Unilang（连接已有服务）"
                })
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(move |app, ev| match ev.id().as_ref() {
                    "open" => show(app),
                    "autostart" => {
                        let al = app.autolaunch();
                        let want = !al.is_enabled().unwrap_or(false);
                        let r = if want { al.enable() } else { al.disable() };
                        let now = al.is_enabled().unwrap_or(false);
                        let _ = auto_item.set_checked(now);
                        if let Err(e) = r {
                            log(&quit_dir, &format!("开机自启设置失败：{e}"));
                        }
                    }
                    "quit" => {
                        // 只有自己启动的服务才清理它的发现文件。
                        if owns_server {
                            let _ = std::fs::remove_file(unilang_server::info_path(&quit_dir));
                        }
                        app.exit(0);
                    }
                    _ => {}
                })
                .on_tray_icon_event(|tray, ev| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = ev
                    {
                        show(tray.app_handle());
                    }
                });
            if let Some(icon) = app.default_window_icon() {
                tray = tray.icon(icon.clone());
            }
            tray.build(app)?;
            Ok(())
        })
        // 关窗口只是隐藏到托盘；后台服务和定时维护继续运行。
        .on_window_event(|w, ev| {
            if let WindowEvent::CloseRequested { api, .. } = ev {
                api.prevent_close();
                let _ = w.hide();
            }
        })
        .run(tauri::generate_context!());
    if let Err(e) = result {
        log(&data_dir, &format!("窗口启动失败：{e}"));
        std::process::exit(2);
    }
}
