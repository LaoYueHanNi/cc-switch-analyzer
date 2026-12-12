//! macOS 独立后台 Daemon 运行时（`--daemon` 启动模式）。
//!
//! 跳过 `tauri::Builder` 与 WKWebView，仅承载：
//! - 后台定时采集（`BackgroundCollector`）
//! - 原生 macOS 菜单栏（`NSApplication(Accessory)` + `menubar_macos` + `MenubarHandle`）
//! - 本地轻量 IPC 服务（`daemon_ipc`），接收 GUI 的配置重载、菜单栏开关、状态查询与退出指令
//!
//! 当 GUI 窗口关闭并退出进程后，仅本进程常驻后台（macOS 实测 Physical Footprint ~23 MB）。

#[cfg(target_os = "macos")]
mod imp {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, Mutex};

    use objc2::rc::Retained;
    use objc2::runtime::NSObject;
    use objc2::{define_class, msg_send, AnyThread, MainThreadMarker};
    use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};

    use crate::commands;
    use crate::services::app_db::AppDbService;
    use crate::services::background_collection::BackgroundCollector;
    use crate::services::daemon_ipc::{
        is_pid_alive, remove_meta_if_owned, terminate_pid, DaemonCommand, DaemonLock,
        DaemonResponse, IpcServerHandle, CURRENT_VERSION,
    };
    use crate::services::dedup::RequestCache;
    use crate::services::menubar::{dispatch_main, MenubarHandle};
    use crate::services::menubar_macos::{self, MenuCallbacks};
    use crate::services::pricing_engine::PricingEngine;
    use crate::{load_ccs_filter_session_apps, AppState, SharedState};

    define_class! {
        #[unsafe(super(NSObject))]
        struct DaemonAppDelegate;

        impl DaemonAppDelegate {
            /// 用户点击 Dock 图标时，LaunchServices 可能将 Reopen 事件路由到同 Bundle ID 的
            /// Daemon 进程；此处直接拉起/唤醒 GUI 窗口，确保点击 Dock 与点击菜单栏行为一致。
            #[unsafe(method(applicationShouldHandleReopen:hasVisibleWindows:))]
            fn should_handle_reopen(&self, _sender: &NSObject, _has_visible_windows: bool) -> bool {
                spawn_gui(&[]);
                true
            }
        }
    }

    fn spawn_gui(extra_args: &[&str]) {
        let Ok(exe) = std::env::current_exe() else {
            log::error!("[Daemon] 无法获取当前可执行文件路径");
            return;
        };
        let mut cmd = std::process::Command::new(&exe);
        cmd.args(extra_args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        if let Err(e) = cmd.spawn() {
            log::error!("[Daemon] 拉起 GUI 进程失败: {e}");
        }
    }

    fn reload_daemon_state(state: &AppState) -> Result<(), String> {
        {
            let app_db = state.app_db.lock().map_err(|e| e.to_string())?;
            let ccs_apps = load_ccs_filter_session_apps(&app_db);
            drop(app_db);
            *state
                .shared
                .ccs_filter_session_apps
                .write()
                .map_err(|e| e.to_string())? = ccs_apps;
        }
        {
            let mut initialized = state
                .sources_initialized
                .lock()
                .map_err(|e| e.to_string())?;
            *initialized = false;
        }
        commands::database::ensure_sources_initialized(state)?;
        log::info!("[Daemon] 已重载数据源与定价配置");
        Ok(())
    }

    fn read_menubar_enabled(state: &AppState) -> bool {
        state
            .app_db
            .lock()
            .ok()
            .and_then(|db| db.get_setting("menubar_display_enabled"))
            .as_deref()
            == Some("1")
    }

    fn set_menubar_enabled(
        state: &AppState,
        menubar: &Mutex<MenubarHandle>,
        enabled: bool,
    ) -> Result<bool, String> {
        {
            let app_db = state.app_db.lock().map_err(|e| e.to_string())?;
            app_db.set_setting("menubar_display_enabled", if enabled { "1" } else { "0" })?;
        }
        let mut h = menubar.lock().map_err(|e| e.to_string())?;
        if enabled {
            h.start(state.shared.clone())?;
        } else {
            h.stop();
        }
        let running = h.is_running();
        drop(h);
        dispatch_main(move || {
            menubar_macos::set_toggle_state(running);
        });
        Ok(running)
    }

    pub fn run() -> Result<(), String> {
        // 0. 第一时间设为 Accessory 策略并挂载 Dock Reopen 代理（必须在任何 DB/IO 之前），
        //    避免 Daemon 在启动初期被 macOS Dock 登记为前台 Regular 应用。
        let mtm = MainThreadMarker::new().ok_or_else(|| "Daemon 必须在主线程运行".to_string())?;
        let app = NSApplication::sharedApplication(mtm);
        app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        let delegate: Retained<DaemonAppDelegate> =
            unsafe { msg_send![DaemonAppDelegate::alloc(), init] };
        unsafe {
            let _: () = msg_send![&*app, setDelegate: &*delegate];
        }

        // 1. 单实例互斥锁：已有 Daemon 运行则静默退出
        let Some(_lock) = DaemonLock::try_acquire()? else {
            return Ok(());
        };

        // 2. 初始化应用库、定价与数据源
        let app_db = AppDbService::new()?;
        let pricing_engine = PricingEngine::new();
        let ccs_filter_session_apps = load_ccs_filter_session_apps(&app_db);
        let shared = Arc::new(SharedState::new(pricing_engine, ccs_filter_session_apps));
        let state = Arc::new(AppState {
            shared: shared.clone(),
            app_db: Mutex::new(app_db),
            collection_db: Mutex::new(AppDbService::new()?),
            db_latest_timestamp: Mutex::new(None),
            db_file_mtimes: Mutex::new(HashMap::new()),
            request_cache: Mutex::new(RequestCache::new(5000)),
            sources_initialized: Mutex::new(false),
            collection_gate: Mutex::new(None),
        });
        commands::database::ensure_sources_initialized(&state)?;

        // 3. 启动唯一后台采集线程
        let collector = Arc::new(BackgroundCollector::start_with_state(state.clone())?);
        let menubar = Arc::new(Mutex::new(MenubarHandle::new()));
        let gui_pid = Arc::new(AtomicU32::new(0));

        // 4. 启动本地 IPC 服务
        let ipc_state = state.clone();
        let ipc_menubar = menubar.clone();
        let ipc_gui_pid = gui_pid.clone();
        let ipc_collector = collector.clone();
        let (_ipc_server, _meta) = IpcServerHandle::start(move |cmd| match cmd {
            DaemonCommand::Ping => DaemonResponse::Pong {
                pid: std::process::id(),
                version: CURRENT_VERSION.to_string(),
            },
            DaemonCommand::GetStatus => {
                let running = ipc_menubar
                    .lock()
                    .map(|h| h.is_running())
                    .unwrap_or(false);
                let enabled = read_menubar_enabled(&ipc_state);
                let collection_errors = ipc_state
                    .shared
                    .collection_errors
                    .read()
                    .map(|e| e.clone())
                    .unwrap_or_default();
                DaemonResponse::Status {
                    menubar_running: running,
                    menubar_enabled: enabled,
                    collection_errors,
                }
            }
            DaemonCommand::SetMenubar { enabled } => {
                match set_menubar_enabled(&ipc_state, &ipc_menubar, enabled) {
                    Ok(running) => {
                        let collection_errors = ipc_state
                            .shared
                            .collection_errors
                            .read()
                            .map(|e| e.clone())
                            .unwrap_or_default();
                        DaemonResponse::Status {
                            menubar_running: running,
                            menubar_enabled: enabled,
                            collection_errors,
                        }
                    }
                    Err(message) => DaemonResponse::Error { message },
                }
            }
            DaemonCommand::ReloadConfig => match reload_daemon_state(&ipc_state) {
                Ok(()) => DaemonResponse::Ok,
                Err(message) => DaemonResponse::Error { message },
            },
            DaemonCommand::SetGuiAlive { alive, pid } => {
                if alive {
                    ipc_gui_pid.store(pid.unwrap_or(0), Ordering::SeqCst);
                } else {
                    ipc_gui_pid.store(0, Ordering::SeqCst);
                }
                let in_background = !alive;
                dispatch_main(move || {
                    menubar_macos::set_background_state(in_background);
                });
                DaemonResponse::Ok
            }
            DaemonCommand::Shutdown => {
                let c = ipc_collector.clone();
                let m = ipc_menubar.clone();
                std::thread::spawn(move || {
                    // 留 50ms 给 IPC 响应写回客户端
                    std::thread::sleep(std::time::Duration::from_millis(50));
                    c.stop();
                    if let Ok(mut h) = m.lock() {
                        h.stop();
                    }
                    remove_meta_if_owned(std::process::id());
                    std::process::exit(0);
                });
                DaemonResponse::Ok
            }
        })?;

        // 5. 初始化 macOS 原生菜单栏（NSApplication 与 Accessory 策略已在步骤 0 就位）
        let cb_state = state.clone();
        let cb_menubar = menubar.clone();
        let cb_bg_pid = gui_pid.clone();
        let cb_quit_pid = gui_pid.clone();
        let cb_quit_collector = collector.clone();
        let cb_quit_menubar = menubar.clone();

        let callbacks = MenuCallbacks {
            show_window: Box::new(|| {
                spawn_gui(&[]);
            }),
            toggle_enabled: Box::new(move || {
                let current = cb_menubar.lock().map(|h| h.is_running()).unwrap_or(false);
                match set_menubar_enabled(&cb_state, &cb_menubar, !current) {
                    Ok(running) => running,
                    Err(e) => {
                        log::error!("[Daemon] 切换菜单栏显示失败: {e}");
                        current
                    }
                }
            }),
            toggle_background: Box::new(move || {
                let pid = cb_bg_pid.load(Ordering::SeqCst);
                if pid > 0 && is_pid_alive(pid) {
                    // GUI 存活：通知现有 GUI 保存几何并退出，进入纯后台
                    spawn_gui(&["--enter-background"]);
                    true
                } else {
                    // 纯后台：拉起 GUI 返回界面
                    cb_bg_pid.store(0, Ordering::SeqCst);
                    spawn_gui(&[]);
                    false
                }
            }),
            check_update: Box::new(|| {
                spawn_gui(&["--check-update"]);
            }),
            quit: Box::new(move || {
                let pid = cb_quit_pid.load(Ordering::SeqCst);
                if pid > 0 && is_pid_alive(pid) {
                    terminate_pid(pid);
                }
                cb_quit_collector.stop();
                if let Ok(mut h) = cb_quit_menubar.lock() {
                    h.stop();
                }
                remove_meta_if_owned(std::process::id());
                std::process::exit(0);
            }),
        };

        menubar_macos::init(mtm, callbacks)?;

        // 恢复菜单栏显示开关
        let enabled = read_menubar_enabled(&state);
        if enabled {
            if let Ok(mut h) = menubar.lock() {
                if let Err(e) = h.start(state.shared.clone()) {
                    log::error!("[Daemon] 恢复菜单栏显示失败: {e}");
                }
            }
            menubar_macos::set_toggle_state(true);
        }
        // 初始启动时默认处于后台态，待 GUI 连接上报 SetGuiAlive(true) 后自动切换为「进入后台模式」
        menubar_macos::set_background_state(true);

        // 保持 delegate 在整个事件循环期间存活
        let _keep_delegate = delegate;
        app.run();
        Ok(())
    }
}

#[cfg(target_os = "macos")]
pub fn run() -> Result<(), String> {
    imp::run()
}

#[cfg(not(target_os = "macos"))]
pub fn run() -> Result<(), String> {
    Err("独立 --daemon 模式当前仅支持 macOS".to_string())
}
