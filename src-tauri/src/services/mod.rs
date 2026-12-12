pub mod antigravity_db;
pub mod antigravity_scanner;
pub mod app_db;
pub mod ai_proxy_db;
pub mod cloud_pricing;
pub mod codex_sessions;
pub mod cursor_csv;
pub mod cursor_attribution;
pub mod cursor_hook_backup;
pub mod cursor_hook_merge;
pub mod cursor_local_hook;
pub mod cursor_sync;
pub mod daemon;
pub mod daemon_ipc;
pub mod dsh_db;
pub mod dsh_plugin_scanner;
pub mod dsh_scanner;
pub mod kimi_db;
pub mod kimi_scanner;
pub mod magpie_db;
pub mod magpie_scanner;
pub mod pi_db;
pub mod pi_scanner;
pub mod minimax_db;
pub mod minimax_scanner;
pub mod data_source;
pub mod dedup;
pub mod external_db;
pub mod grok_sessions;
pub mod headless;
#[cfg(target_os = "windows")]
pub mod http_server;
pub mod menubar;
#[cfg(target_os = "macos")]
pub mod menubar_macos;
pub mod multi_terminal;
pub mod opencode_db;
pub mod pipeline;
pub mod precompute;
pub mod pricing_engine;
pub mod model_resolver;
pub mod proma_db;
pub mod proma_dir;
pub mod proma_scanner;
pub mod session_title;
pub mod today_query;
pub mod zcode_db;
pub mod zcode_scanner;

/// 闈?Windows 骞冲彴鐨勭┖瀹炵幇
#[cfg(not(target_os = "windows"))]
pub mod http_server {
    use std::sync::atomic::{AtomicBool, AtomicU16};
    use std::sync::Arc;

    pub struct TrafficMonitorServerHandle {
        _shutdown: Arc<AtomicBool>,
        _port: AtomicU16,
        _running: AtomicBool,
    }

    impl TrafficMonitorServerHandle {
        pub fn new() -> Self {
            Self {
                _shutdown: Arc::new(AtomicBool::new(false)),
                _port: AtomicU16::new(0),
                _running: AtomicBool::new(false),
            }
        }

        pub fn start(&mut self, _shared: Arc<crate::SharedState>) -> Result<u16, String> {
            Err("TrafficMonitor 鎻掍欢浠呮敮鎸?Windows".to_string())
        }

        pub fn stop(&mut self) {}

        pub fn is_running(&self) -> bool { false }

        pub fn port(&self) -> u16 { 0 }
    }
}

pub mod background_collection;