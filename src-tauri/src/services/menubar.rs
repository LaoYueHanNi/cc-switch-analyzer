//! macOS 菜单栏常驻显示：在托盘图标旁展示今日 Token 总量与费用。
//!
//! 渲染由 `menubar_macos`（原生 NSStatusItem，两行 9pt 小字）承担；
//! 本模块负责查询调度：后台线程每 5s 调共享查询管道，把结果
//! dispatch 到主线程更新。查询复用 `today_query`，持有独立的
//! `TodaySourceCache`，与 HTTP 服务 / 前端查询互不干扰。

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crate::services::today_query::{query_today_data, TodaySourceCache, TodayTimezone};
use crate::SharedState;

/// 菜单栏刷新间隔（秒）。查询复用独立只读连接，SQL 源限定当日范围。
const MENUBAR_REFRESH_SECS: u64 = 5;

/// 菜单栏显示服务的管理句柄（零 Tauri 依赖，可同时用于 Daemon 与 GUI）
pub struct MenubarHandle {
    shutdown: Option<Arc<AtomicBool>>,
    running: bool,
    generation: Arc<AtomicU64>,
    /// 长驻独立数据源缓存：跨启停复用，避免每次刷新重建 DataSource
    source_cache: Arc<Mutex<TodaySourceCache>>,
}

impl MenubarHandle {
    pub fn new() -> Self {
        Self {
            shutdown: None,
            running: false,
            generation: Arc::new(AtomicU64::new(0)),
            source_cache: Arc::new(Mutex::new(TodaySourceCache::default())),
        }
    }

    /// 启动菜单栏轮询线程（幂等：已在运行则直接返回）
    pub fn start(&mut self, shared: Arc<SharedState>) -> Result<(), String> {
        if self.running {
            return Ok(());
        }

        let shutdown = Arc::new(AtomicBool::new(false));
        let thread_shutdown = shutdown.clone();
        let thread_source_cache = self.source_cache.clone();
        let generation = self.generation.clone();
        let expected = generation.fetch_add(1, Ordering::SeqCst) + 1;

        std::thread::Builder::new()
            .name("menubar-refresh".into())
            .spawn(move || {
                run_loop(shared, thread_shutdown, thread_source_cache, generation, expected);
            })
            .map_err(|e| format!("启动菜单栏刷新线程失败: {}", e))?;

        self.shutdown = Some(shutdown);
        self.running = true;
        log::info!("[Menubar] 菜单栏显示已启动");
        Ok(())
    }

    /// 停止轮询并清空菜单栏文字（图标与菜单保留）
    pub fn stop(&mut self) {
        if !self.running {
            return;
        }
        if let Some(shutdown) = &self.shutdown {
            shutdown.store(true, Ordering::SeqCst);
        }
        let expected = self.generation.fetch_add(1, Ordering::SeqCst) + 1;
        apply_title(String::new(), String::new(), self.generation.clone(), expected, None);
        self.running = false;
        log::info!("[Menubar] 菜单栏显示已停止");
    }

    pub fn is_running(&self) -> bool {
        self.running
    }
}

fn run_loop(
    shared: Arc<SharedState>,
    shutdown: Arc<AtomicBool>,
    source_cache: Arc<Mutex<TodaySourceCache>>,
    generation: Arc<AtomicU64>,
    expected: u64,
) {
    loop {
        if shutdown.load(Ordering::Relaxed) {
            break;
        }

        // 查询失败 / 无数据源时显示占位符 "—"，保留图标存在感
        let (tokens, cost) = match query_today_data(&shared, TodayTimezone::Local, &source_cache) {
            Ok(data) => (
                format!("{}{}", format_tokens_compact(data.total_tokens), if data.stale { "*" } else { "" }),
                format_cost(data.total_cost_value),
            ),
            Err(_) => ("—".to_string(), String::new()),
        };
        if shutdown.load(Ordering::SeqCst) { return; }
        apply_title(tokens, cost, generation.clone(), expected, Some(shutdown.clone()));

        // 分段睡眠以便及时响应停止请求
        for _ in 0..(MENUBAR_REFRESH_SECS * 2) {
            if shutdown.load(Ordering::Relaxed) {
                return;
            }
            std::thread::sleep(Duration::from_millis(500));
        }
    }
    log::info!("[Menubar] 刷新线程已退出");
}

/// 将闭包投递到 macOS 主线程队列（libSystem GCD，零额外依赖）
#[cfg(target_os = "macos")]
pub(crate) fn dispatch_main(f: impl FnOnce() + Send + 'static) {
    use std::ffi::c_void;

    #[repr(C)]
    struct DispatchQueue {
        _private: [u8; 0],
    }
    extern "C" {
        static _dispatch_main_q: DispatchQueue;
        fn dispatch_async_f(
            queue: *const DispatchQueue,
            context: *mut c_void,
            work: extern "C" fn(*mut c_void),
        );
    }
    extern "C" fn run_boxed_closure(ctx: *mut c_void) {
        let f: Box<Box<dyn FnOnce() + Send>> = unsafe { Box::from_raw(ctx.cast()) };
        f();
    }

    let boxed: Box<Box<dyn FnOnce() + Send>> = Box::new(Box::new(f));
    unsafe {
        dispatch_async_f(
            &_dispatch_main_q as *const DispatchQueue,
            Box::into_raw(boxed).cast(),
            run_boxed_closure,
        );
    }
}

/// 主线程更新菜单栏文字（AppKit 要求；空 token 表示清空）
#[cfg(target_os = "macos")]
fn apply_title(tokens: String, cost: String, generation: Arc<AtomicU64>, expected: u64, shutdown: Option<Arc<AtomicBool>>) {
    dispatch_main(move || {
        if generation.load(Ordering::SeqCst) != expected || shutdown.is_some_and(|s| s.load(Ordering::SeqCst)) { return; }
        if let Some(mtm) = objc2::MainThreadMarker::new() {
            crate::services::menubar_macos::set_text(mtm, tokens, cost);
        }
    });
}

#[cfg(not(target_os = "macos"))]
fn apply_title(_tokens: String, _cost: String, _generation: Arc<AtomicU64>, _expected: u64, _shutdown: Option<Arc<AtomicBool>>) {}

/// Token 数量缩写：<1k 原样；>=1k 用 k；>=1M 用 M。
/// 固定两位小数，使上下两行的数字位数稳定、可右对齐（见 `menubar_macos`）
fn format_tokens_compact(n: i64) -> String {
    let f = n as f64;
    if n >= 1_000_000 {
        format!("{:.2}M", f / 1e6)
    } else if n >= 1_000 {
        format!("{:.2}k", f / 1e3)
    } else {
        // 整数格式化会忽略精度（`{0:.2}` 仍是 "0"），需先转 f64
        format!("{:.2}", n as f64)
    }
}

/// 费用格式：符号后置（`12.34¥`），与 Token 的「数值 + 单位」排版一致
fn format_cost(v: f64) -> String {
    format!("{v:.2}¥")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_format_tokens_compact() {
        assert_eq!(format_tokens_compact(0), "0.00");
        assert_eq!(format_tokens_compact(999), "999.00");
        assert_eq!(format_tokens_compact(1_500), "1.50k");
        // 四舍五入进位：9.999k -> 10.00k
        assert_eq!(format_tokens_compact(9_999), "10.00k");
        assert_eq!(format_tokens_compact(12_345), "12.35k");
        assert_eq!(format_tokens_compact(345_600), "345.60k");
        assert_eq!(format_tokens_compact(1_234_567), "1.23M");
    }

    #[test]
    fn test_format_cost() {
        assert_eq!(format_cost(0.0), "0.00¥");
        assert_eq!(format_cost(12.3), "12.30¥");
        assert_eq!(format_cost(33.986), "33.99¥");
        assert_eq!(format_cost(1725.5), "1725.50¥");
    }
}
