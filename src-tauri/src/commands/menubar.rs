use std::sync::Mutex;

use serde::Serialize;
use tauri::State;

use crate::services::menubar::MenubarHandle;

/// 菜单栏显示服务状态
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MenubarStatus {
    pub supported: bool,
    pub enabled: bool,
    pub running: bool,
}

/// 查询菜单栏显示状态
#[tauri::command(async)]
pub fn get_menubar_status(
    state: State<crate::AppState>,
    menubar: State<Mutex<MenubarHandle>>,
) -> MenubarStatus {
    #[cfg(target_os = "macos")]
    {
        let _ = &menubar;
        if let Ok(crate::services::daemon_ipc::DaemonResponse::Status {
            menubar_running,
            menubar_enabled,
            ..
        }) = crate::services::daemon_ipc::send_command(
            crate::services::daemon_ipc::DaemonCommand::GetStatus,
        ) {
            return MenubarStatus {
                supported: true,
                enabled: menubar_enabled,
                running: menubar_running,
            };
        }
        let app_db = state.app_db.lock().unwrap();
        let enabled = app_db.get_setting("menubar_display_enabled").as_deref() == Some("1");
        return MenubarStatus {
            supported: true,
            enabled,
            running: false,
        };
    }

    #[cfg(not(target_os = "macos"))]
    {
        let app_db = state.app_db.lock().unwrap();
        let enabled = app_db.get_setting("menubar_display_enabled").as_deref() == Some("1");
        drop(app_db);

        let handle = menubar.lock().unwrap();
        MenubarStatus {
            supported: false,
            enabled,
            running: handle.is_running(),
        }
    }
}

/// 启停菜单栏显示（仅 macOS）
#[tauri::command(async)]
pub fn toggle_menubar_display(
    enabled: bool,
    state: State<crate::AppState>,
    menubar: State<Mutex<MenubarHandle>>,
) -> Result<MenubarStatus, String> {
    if !cfg!(target_os = "macos") {
        return Err("菜单栏显示仅支持 macOS".to_string());
    }

    #[cfg(target_os = "macos")]
    {
        let _ = (&state, &menubar);
        // 确保 Daemon 运行，再由 Daemon 统一持久化并切换原生菜单栏状态
        crate::services::daemon_ipc::ensure_daemon_running()?;
        match crate::services::daemon_ipc::send_command(
            crate::services::daemon_ipc::DaemonCommand::SetMenubar { enabled },
        )? {
            crate::services::daemon_ipc::DaemonResponse::Status {
                menubar_running,
                menubar_enabled,
                ..
            } => Ok(MenubarStatus {
                supported: true,
                enabled: menubar_enabled,
                running: menubar_running,
            }),
            crate::services::daemon_ipc::DaemonResponse::Error { message } => Err(message),
            _ => Err("Daemon 返回了意外的响应类型".to_string()),
        }
    }

    #[cfg(not(target_os = "macos"))]
    {
        let _ = (&enabled, &state, &menubar);
        Err("菜单栏显示仅支持 macOS".to_string())
    }
}
