mod commands;
mod models;
mod services;
mod utils;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::collections::HashMap;
use services::app_db::AppDbService;
use services::data_source::SourceEntry;
use services::dedup::RequestCache;
use services::pricing_engine::PricingEngine;
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder};
use tauri::{Emitter, Manager, RunEvent, WindowEvent};

/// 触发更新检查：窗口不在（后台模式）时置待处理标志，等窗口唤起后由前端
/// `consume_pending_update` 拉取——`emit` 在 webview 缺席时无人接收。
fn request_check_update(app: &tauri::AppHandle) {
    use services::headless;
    if headless::is_headless_mode() {
        headless::set_pending_update();
        log::info!("[Headless] 后台模式，更新检查已排队，窗口唤起时补发");
    } else {
        let _ = app.emit("check-update", ());
    }
}

/// 菜单栏/托盘里的「后台模式」：**立即**切换（进入则销毁窗口 / 退出则重建），
/// 返回切换后是否处于后台模式（仅 Linux 单进程托盘使用；macOS / Windows 由独立 Daemon 接管）。
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
fn toggle_background_mode(app: &tauri::AppHandle) -> bool {
    if app.try_state::<services::headless::HeadlessState>().is_none() {
        log::error!("后台模式状态未注册，无法切换");
        return false;
    }
    match services::headless::toggle_headless(app) {
        Ok(now_in_background) => now_in_background,
        Err(e) => {
            log::error!("[Headless] 切换后台模式失败: {e}");
            services::headless::is_headless_mode()
        }
    }
}

/// 进程退出标志：区分「Cmd+Q 彻底退出（连同 Daemon）」与「关窗进入后台模式（保留 Daemon）」
pub struct ExitFlags {
    pub should_exit: AtomicBool,
    pub keep_daemon: AtomicBool,
}

impl Default for ExitFlags {
    fn default() -> Self {
        Self {
            should_exit: AtomicBool::new(false),
            keep_daemon: AtomicBool::new(false),
        }
    }
}

/// 独立后台守护进程入口（由 `main.rs` 识别 `--daemon` 参数后直接进入，跳过 Tauri / WebView）
pub fn run_daemon() -> Result<(), String> {
    services::daemon::run()
}

// 跨线程共享的状态（Tauri 命令 + HTTP 服务共用）
pub struct SharedState {
    pub data_sources: RwLock<Vec<SourceEntry>>,
    pub collection_errors: RwLock<Vec<String>>,
    pub pricing_engine: RwLock<PricingEngine>,
    /// CCS 会话日志同步过滤配置，供前台查询与后台常驻查询共用。
    pub ccs_filter_session_apps: RwLock<Option<Vec<String>>>,
}

impl SharedState {
    pub fn new(
        pricing_engine: PricingEngine,
        ccs_filter_session_apps: Option<Vec<String>>,
    ) -> Self {
        Self {
            data_sources: RwLock::new(Vec::new()),
            collection_errors: RwLock::new(Vec::new()),
            pricing_engine: RwLock::new(pricing_engine),
            ccs_filter_session_apps: RwLock::new(ccs_filter_session_apps),
        }
    }
}

/// 从应用设置读取 CCS 会话日志过滤配置。
///
/// None 表示不启用过滤；空列表也按 None 处理，保持前台查询口径。
pub(crate) fn load_ccs_filter_session_apps(
    app_db: &AppDbService,
) -> Option<Vec<String>> {
    if app_db.get_setting("ccs_filter_session_enabled").as_deref() != Some("1") {
        return None;
    }
    app_db
        .get_setting("ccs_filter_session_apps")
        .and_then(|v| serde_json::from_str::<Vec<String>>(&v).ok())
        .filter(|apps| !apps.is_empty())
}

// 全局应用状态
pub struct AppState {
    shared: Arc<SharedState>,
    app_db: Mutex<AppDbService>,
    collection_db: Mutex<AppDbService>,
    db_latest_timestamp: Mutex<Option<i64>>,
    db_file_mtimes: Mutex<HashMap<String, std::time::SystemTime>>,
    request_cache: Mutex<RequestCache>,
    sources_initialized: Mutex<bool>,
    collection_gate: Mutex<Option<std::time::Instant>>,
}

impl AppState {
    pub(crate) fn shared_arc(&self) -> Arc<SharedState> {
        self.shared.clone()
    }
}

// 通过 Deref，Tauri 命令中 state.data_sources 仍然直接可用
impl std::ops::Deref for AppState {
    type Target = SharedState;
    fn deref(&self) -> &Self::Target {
        &self.shared
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let app_db = AppDbService::new().expect("初始化应用数据库失败");
    let pricing_engine = PricingEngine::new();
    let ccs_filter_session_apps = load_ccs_filter_session_apps(&app_db);

    let shared = Arc::new(SharedState::new(pricing_engine, ccs_filter_session_apps));

    let state = AppState {
        shared: shared.clone(),
        app_db: Mutex::new(app_db),
        collection_db: Mutex::new(AppDbService::new().expect("初始化本地采集连接失败")),
        db_latest_timestamp: Mutex::new(None),
        db_file_mtimes: Mutex::new(HashMap::new()),
        request_cache: Mutex::new(RequestCache::new(5000)),
        sources_initialized: Mutex::new(false),
        collection_gate: Mutex::new(None),
    };

    let app = tauri::Builder::default()
        .manage(ExitFlags::default())
        .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
            if args.iter().any(|a| a == "--enter-background") {
                let _ = services::headless::enter_headless_mode(app);
                return;
            }
            // 第二个实例启动时，激活已有窗口（后台模式下窗口已销毁 → 重建）
            services::headless::show_or_rebuild_window(app);
            if args.iter().any(|a| a == "--check-update") {
                request_check_update(app);
            }
        }))
        // 窗口关闭拦截挂在 Builder 上而非具体窗口实例上：后台模式会销毁
        // 窗口，绑定实例的拦截器在重建后的新窗口上会失效
        .on_window_event(move |window, event| {
            if window.label() == "main" && matches!(event, WindowEvent::Moved(_) | WindowEvent::Resized(_)) {
                services::headless::track_normal_geometry(window.app_handle());
            }
            if let WindowEvent::CloseRequested { api, .. } = event {
                let app = window.app_handle();
                let exiting = app
                    .try_state::<ExitFlags>()
                    .map(|f| f.should_exit.load(Ordering::SeqCst))
                    .unwrap_or(false);
                if exiting {
                    // Cmd+Q / 系统关机 / 主动退出进入后台，允许关闭
                    return;
                }
                api.prevent_close();
                let destroy = app
                    .try_state::<services::headless::HeadlessState>()
                    .map(|h| h.destroy_on_close())
                    .unwrap_or(false);
                if destroy {
                    if let Err(e) = services::headless::enter_headless_mode(app) {
                        log::error!("进入后台模式失败: {}", e);
                        let _ = window.hide();
                    }
                } else {
                    let _ = window.hide();
                }
            }
        })
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .setup(move |app| {
            app.handle().plugin(
                tauri_plugin_log::Builder::default()
                    .level(log::LevelFilter::Info)
                    .build(),
            )?;

            // Restore cached prices and read-only sources before any WebView IPC or status service.
            commands::database::ensure_sources_initialized(&app.state::<AppState>())?;

            // 仅 Linux 由当前进程运行后台采集；macOS / Windows 由独立 --daemon 进程独占采集与系统托盘/菜单栏
            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            app.manage(services::background_collection::BackgroundCollector::start(app.handle().clone())?);

            // 后台模式状态：先于任何回调注册（菜单回调会读它）
            app.manage(services::headless::HeadlessState::load(app.handle()));
            services::headless::restore_geometry(app.handle());
            services::headless::track_normal_geometry(app.handle());

            if std::env::args().any(|a| a == "--check-update") {
                services::headless::set_pending_update();
            }

            // 极少数竞态下 GUI 已退出后 Daemon 透传了 --enter-background：直接保持 Daemon 退出即可
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            if std::env::args().any(|a| a == "--enter-background") {
                if let Some(flags) = app.try_state::<ExitFlags>() {
                    flags.should_exit.store(true, Ordering::SeqCst);
                    flags.keep_daemon.store(true, Ordering::SeqCst);
                }
                app.handle().exit(0);
                return Ok(());
            }

            // 系统托盘（仅 Linux；macOS 使用 --daemon 原生 NSStatusItem，Windows 使用 --daemon tray-icon）
            #[cfg(not(any(target_os = "macos", target_os = "windows")))]
            {
                let background_item =
                    tauri::menu::MenuItem::with_id(app, "background-mode", "进入后台模式", true, None::<&str>)?;
                let background_item_menu = background_item.clone();
                app.manage(services::headless::BackgroundMenuItem(background_item.clone()));
                let menu = tauri::menu::MenuBuilder::new(app)
                    .item(&tauri::menu::MenuItem::with_id(app, "show", "显示窗口", true, None::<&str>)?)
                    .separator()
                    .item(&background_item_menu)
                    .separator()
                    .item(&tauri::menu::MenuItem::with_id(app, "check-update", "检查更新", true, None::<&str>)?)
                    .item(&tauri::menu::MenuItem::with_id(app, "quit", "退出", true, None::<&str>)?)
                    .build()?;
                let tray_builder = if let Some(icon) = app.default_window_icon() {
                    TrayIconBuilder::new().icon(icon.clone())
                } else {
                    TrayIconBuilder::new()
                };
                let _tray = tray_builder
                    .icon_as_template(true)
                    .tooltip("CC-Switch Analyzer")
                    .menu(&menu)
                    .on_tray_icon_event(|tray, event| {
                        if let tauri::tray::TrayIconEvent::Click {
                            button: MouseButton::Left,
                            button_state: MouseButtonState::Up,
                            ..
                        } = event
                        {
                            services::headless::show_or_rebuild_window(tray.app_handle());
                        }
                    })
                    .on_menu_event(move |app_handle, event| {
                        if event.id() == "quit" {
                            app_handle.exit(0);
                        } else if event.id() == "show" {
                            services::headless::show_or_rebuild_window(app_handle);
                        } else if event.id() == "background-mode" {
                            toggle_background_mode(app_handle);
                        } else if event.id() == "check-update" {
                            request_check_update(app_handle);
                        }
                    })
                    .build(app)?;
            }

            // 菜单栏状态句柄占位（macOS 由独立 Daemon 接管，GUI 侧不启动轮询）
            app.manage(Mutex::new(services::menubar::MenubarHandle::new()));

            // macOS / Windows：后台异步拉起/校验独立 Daemon 进程并上报 GUI 存活态（不阻塞首屏渲染）
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            {
                let gui_pid = std::process::id();
                std::thread::Builder::new()
                    .name("daemon-bootstrap".into())
                    .spawn(move || {
                        if let Err(e) = services::daemon_ipc::ensure_daemon_running() {
                            log::error!("[Daemon] 启动或连接后台守护进程失败: {e}");
                        } else {
                            services::daemon_ipc::notify_gui_alive(true, Some(gui_pid));
                        }
                    })
                    .ok();
            }

            Ok(())
        })
        .manage(state)
        .manage(Mutex::new(services::http_server::TrafficMonitorServerHandle::new()))
        .invoke_handler(tauri::generate_handler![
            // 数据库操作
            commands::database::auto_load_database,
            commands::database::load_database,
            commands::database::add_database,
            commands::database::remove_database,
            commands::database::toggle_database,
            commands::database::list_databases,
            commands::database::refresh_database,
            commands::database::get_filter_options,
            commands::database::get_default_paths,
            commands::database::get_ccs_auto_discover,
            commands::database::set_ccs_auto_discover,
            commands::database::get_ccs_session_filter,
            commands::database::set_ccs_session_filter,
            commands::database::scan_dsh_now,
            commands::database::scan_minimax_now,
            commands::database::scan_kimi_now,
            commands::database::scan_pi_now,
            commands::database::scan_magpie_now,
            commands::database::scan_antigravity_now,
            commands::database::scan_proma_now,
            commands::database::dsh_settings,
            commands::database::set_dsh_plugin_mode,
            commands::database::set_dsh_plugin_data_dir,
            commands::database::magpie_settings,
            commands::database::set_magpie_data_dir,
            commands::database::open_plugin_repo,
            // Cursor 数据源
            commands::cursor::cursor_login,
            commands::cursor::cursor_sync,
            commands::cursor::cursor_status,
            commands::cursor::cursor_preview_csv,
            commands::cursor::cursor_set_attribution_override,
            commands::cursor::cursor_clear_attribution_override,
            commands::cursor::cursor_toggle_attribution,
            commands::cursor::cursor_set_hook_writing,
            commands::cursor::cursor_set_attribution_filter_start,
            commands::cursor::cursor_set_sync_lookback,
            commands::cursor::cursor_set_hook_backup_period,
            commands::cursor::cursor_backup_hooks_now,
            commands::cursor::cursor_merge_hooks_now,
            commands::cursor::cursor_logout,
            // 数据查询
            commands::query::query_summary,
            commands::query::query_by_model,
            commands::query::query_by_provider,
            commands::query::query_provider_model_tokens,
            commands::query::query_daily_trend,
            commands::query::query_hourly_trend,
            commands::query::query_sessions,
            commands::query::query_session_model_tokens,
            commands::query::query_session_request_tokens,
            commands::query::query_session_timestamps,
            commands::query::query_realtime,
            commands::query::query_realtime_logs,
            commands::query::query_precompute,
            commands::query::query_sessions_with_cost,
            commands::query::query_session_project_groups,
            commands::query::query_project_session_details,
            // 会话标题
            commands::session_title::get_session_titles,
            // 会话管理
            commands::session_manager::open_claude_terminal,
            commands::session_manager::open_opencode_terminal,
            commands::session_manager::resume_claude_session,
            commands::session_manager::delete_claude_session,
            commands::session_manager::resume_opencode_session,
            commands::session_manager::get_ccswitch_providers,
            commands::session_manager::open_claude_terminal_with_provider,
            commands::session_manager::resume_claude_session_with_provider,
            commands::session_manager::open_codex_terminal,
            commands::session_manager::resume_codex_session,
            commands::session_manager::open_grok_terminal,
            commands::session_manager::resume_grok_session,
            // 定价操作
            commands::pricing::get_all_pricing,
            commands::pricing::get_pricing_families,
            commands::pricing::get_pricing_overrides,
            commands::pricing::set_pricing_override,
            commands::pricing::remove_pricing_override,
            commands::pricing::get_time_pricing_rules,
            commands::pricing::add_time_pricing_rule,
            commands::pricing::update_time_pricing_rule,
            commands::pricing::delete_time_pricing_rule,
            commands::pricing::refresh_pricing,
            commands::pricing::fetch_cloud_pricing,
            // 上下文定价档位
            commands::pricing::save_override_context_tier,
            commands::pricing::delete_override_context_tier,
            commands::pricing::save_time_rule_context_tier,
            commands::pricing::update_time_rule_context_tier,
            commands::pricing::delete_time_rule_context_tier,
            // 用户别名
            commands::pricing::add_user_alias,
            commands::pricing::remove_user_alias,
            // 任务管理
            commands::task::list_tasks,
            commands::task::get_task_detail,
            commands::task::create_task,
            commands::task::update_task,
            commands::task::delete_task,
            commands::task::add_sessions_to_task,
            commands::task::get_task_session_detail,
            commands::task::open_task_agent,
            commands::task::open_task_sessions,
            // TrafficMonitor 插件服务
            commands::traffic_monitor::get_http_service_status,
            commands::traffic_monitor::toggle_http_service,
            commands::traffic_monitor::download_traffic_monitor_plugin,
            // 菜单栏显示（macOS）
            commands::menubar::get_menubar_status,
            commands::menubar::toggle_menubar_display,
            // 后台常驻模式
            commands::headless::get_background_mode,
            commands::headless::set_background_mode,
            commands::headless::toggle_headless_mode,
            commands::headless::consume_pending_update,
            commands::headless::shutdown_daemon,
            commands::headless::restart_after_update,
        ])
        .build(tauri::generate_context!())
        .expect("error while building tauri application");

    // 监听系统级退出请求（macOS Cmd+Q 等）
    // ExitRequested 在 CloseRequested 之前触发，设置标记让窗口允许关闭
    // Reopen: 点击 Dock 图标时重新显示窗口
    app.run(move |app_handle, event| {
        match event {
            RunEvent::WindowEvent { label, event: WindowEvent::Destroyed, .. } if label == "main" => {
                services::headless::window_destroyed(app_handle);
            }
            RunEvent::Exit => {
                #[cfg(not(any(target_os = "macos", target_os = "windows")))]
                if let Some(h) = app_handle.try_state::<services::background_collection::BackgroundCollector>() {
                    h.stop();
                }
                #[cfg(any(target_os = "macos", target_os = "windows"))]
                {
                    let keep_daemon = app_handle
                        .try_state::<ExitFlags>()
                        .map(|f| f.keep_daemon.load(Ordering::SeqCst))
                        .unwrap_or(false);
                    if !keep_daemon {
                        // Cmd+Q / 系统级彻底退出：连同后台 Daemon 一并关闭
                        services::daemon_ipc::request_shutdown();
                    }
                }
            }
            RunEvent::ExitRequested { api, code, .. } => {
                // Tauri v2 在「所有窗口被销毁」时会自动退出进程（官方 issue
                // #13511 至今 open）。Linux 单进程后台模式下窗口是被我们主动销毁的，
                // 此时必须阻止退出；macOS / Windows 双进程模式下后台由独立 Daemon 承担，
                // GUI 退出即释放全部内存。
                #[cfg(not(any(target_os = "macos", target_os = "windows")))]
                if code.is_none() && services::headless::is_headless_mode() {
                    log::info!("[Headless] 无存活窗口的退出请求，阻止退出并保持后台常驻");
                    api.prevent_exit();
                    return;
                }
                #[cfg(any(target_os = "macos", target_os = "windows"))]
                let _ = (&api, &code);
                if let Some(flags) = app_handle.try_state::<ExitFlags>() {
                    flags.should_exit.store(true, Ordering::SeqCst);
                }
            }
            #[cfg(target_os = "macos")]
            RunEvent::Reopen { .. } => {
                services::headless::show_or_rebuild_window(app_handle);
            }
            _ => {}
        }
        // 非 macOS 时 app_handle 未被使用，抑制 unused 变量警告
        #[cfg(not(target_os = "macos"))]
        let _ = &app_handle;
    });
}
