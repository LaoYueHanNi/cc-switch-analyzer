//! 轻量跨进程通信（Daemon ↔ GUI）与单实例锁。
//!
//! 协议：本机 `127.0.0.1:0` 随机空闲端口 + NDJSON（一行请求、一行响应）+ 32 字节随机 token。
//! 元数据原子写入 `~/.cc-switch-analyzer/daemon.json`（Unix 权限 0600）。
//! 零重型额外依赖，仅使用 `std::net` + `serde_json` 与平台原生互斥/进程 API。

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DaemonCommand {
    Ping,
    GetStatus,
    SetMenubar { enabled: bool },
    SetHttpService { enabled: bool },
    ReloadConfig,
    SetGuiAlive { alive: bool, pid: Option<u32> },
    Shutdown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonRequest {
    pub token: String,
    pub cmd: DaemonCommand,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DaemonResponse {
    Ok,
    Pong {
        pid: u32,
        version: String,
    },
    Status {
        #[serde(default)]
        menubar_running: bool,
        #[serde(default)]
        menubar_enabled: bool,
        #[serde(default)]
        http_running: bool,
        #[serde(default)]
        http_enabled: bool,
        #[serde(default)]
        http_port: u16,
        #[serde(default)]
        collection_errors: Vec<String>,
    },
    Error {
        message: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonMeta {
    pub pid: u32,
    pub port: u16,
    pub token: String,
    pub version: String,
}

/// 进程版本号（用于检测旧版 Daemon 残留并自动重启）
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

#[cfg(any(target_os = "macos", target_os = "windows"))]
mod imp {
    use super::*;
    use std::fs::{self, OpenOptions};
    use std::io::{BufRead, BufReader, Write};
    use std::net::{TcpListener, TcpStream};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    fn app_dir() -> Result<PathBuf, String> {
        let home = dirs::home_dir().ok_or_else(|| "无法获取 HOME 目录".to_string())?;
        let dir = home.join(".cc-switch-analyzer");
        fs::create_dir_all(&dir).map_err(|e| format!("创建应用目录失败: {e}"))?;
        Ok(dir)
    }

    pub fn meta_file_path() -> Result<PathBuf, String> {
        Ok(app_dir()?.join("daemon.json"))
    }

    // ==================== 平台单实例锁与进程控制 ====================

    #[cfg(target_os = "macos")]
    mod platform {
        use super::app_dir;
        use std::fs::{File, OpenOptions};
        use std::io::Read;
        use std::os::unix::fs::OpenOptionsExt;
        use std::os::unix::io::AsRawFd;
        use std::path::PathBuf;

        const LOCK_EX: i32 = 2;
        const LOCK_NB: i32 = 4;

        extern "C" {
            fn flock(fd: i32, operation: i32) -> i32;
            fn kill(pid: i32, sig: i32) -> i32;
        }

        pub fn lock_file_path() -> Result<PathBuf, String> {
            Ok(app_dir()?.join("daemon.lock"))
        }

        /// Daemon 单实例文件锁：持有 File 期间保持独占锁，进程退出/崩溃时 OS 自动释放。
        pub struct DaemonLock {
            _file: File,
        }

        impl DaemonLock {
            /// 尝试非阻塞获取单实例锁。返回 `Ok(None)` 表示已有 Daemon 正在运行。
            pub fn try_acquire() -> Result<Option<Self>, String> {
                let path = lock_file_path()?;
                let file = OpenOptions::new()
                    .create(true)
                    .read(true)
                    .write(true)
                    .mode(0o600)
                    .open(&path)
                    .map_err(|e| format!("打开 daemon 锁文件失败: {e}"))?;
                let rc = unsafe { flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) };
                if rc != 0 {
                    return Ok(None);
                }
                Ok(Some(Self { _file: file }))
            }
        }

        pub fn fill_random_bytes(buf: &mut [u8]) -> bool {
            if let Ok(mut f) = File::open("/dev/urandom") {
                return f.read_exact(buf).is_ok();
            }
            false
        }

        pub fn is_pid_alive(pid: u32) -> bool {
            if pid == 0 {
                return false;
            }
            // kill(pid, 0) 返回 0 表示进程存在且有信号权限
            unsafe { kill(pid as i32, 0) == 0 }
        }

        pub fn terminate_pid(pid: u32) {
            if pid > 0 {
                // SIGTERM = 15
                unsafe {
                    kill(pid as i32, 15);
                }
            }
        }

        pub fn configure_hidden_command(_cmd: &mut std::process::Command) {}
    }

    #[cfg(target_os = "windows")]
    mod platform {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::Foundation::{
            CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, STILL_ACTIVE,
        };
        use windows_sys::Win32::Security::Cryptography::{
            BCryptGenRandom, BCRYPT_USE_SYSTEM_PREFERRED_RNG,
        };
        use windows_sys::Win32::System::Threading::{
            CreateMutexW, GetExitCodeProcess, OpenProcess, TerminateProcess,
            PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
        };

        /// Windows 子进程不创建控制台窗口，避免闪烁黑框
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;

        /// Daemon 单实例命名内核互斥体：持有 HANDLE 期间独占，进程退出/崩溃时内核自动释放。
        pub struct DaemonLock {
            handle: HANDLE,
        }

        impl DaemonLock {
            /// 尝试获取命名互斥体。返回 `Ok(None)` 表示已有 Daemon 正在运行。
            pub fn try_acquire() -> Result<Option<Self>, String> {
                let name: Vec<u16> = "Local\\CCSwitchAnalyzerDaemon\0".encode_utf16().collect();
                let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
                if handle.is_null() {
                    let err = unsafe { GetLastError() };
                    return Err(format!("创建 daemon 互斥体失败 (win32 error={err})"));
                }
                let last_err = unsafe { GetLastError() };
                if last_err == ERROR_ALREADY_EXISTS {
                    unsafe {
                        CloseHandle(handle);
                    }
                    return Ok(None);
                }
                Ok(Some(Self { handle }))
            }
        }

        impl Drop for DaemonLock {
            fn drop(&mut self) {
                if !self.handle.is_null() {
                    unsafe {
                        CloseHandle(self.handle);
                    }
                    self.handle = std::ptr::null_mut();
                }
            }
        }

        pub fn fill_random_bytes(buf: &mut [u8]) -> bool {
            let status = unsafe {
                BCryptGenRandom(
                    std::ptr::null_mut(),
                    buf.as_mut_ptr(),
                    buf.len() as u32,
                    BCRYPT_USE_SYSTEM_PREFERRED_RNG,
                )
            };
            status == 0
        }

        pub fn is_pid_alive(pid: u32) -> bool {
            if pid == 0 {
                return false;
            }
            let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
            if handle.is_null() {
                return false;
            }
            let mut exit_code: u32 = 0;
            let ok = unsafe { GetExitCodeProcess(handle, &mut exit_code) };
            unsafe {
                CloseHandle(handle);
            }
            ok != 0 && exit_code == STILL_ACTIVE as u32
        }

        pub fn terminate_pid(pid: u32) {
            if pid == 0 {
                return;
            }
            let handle = unsafe { OpenProcess(PROCESS_TERMINATE, 0, pid) };
            if !handle.is_null() {
                unsafe {
                    TerminateProcess(handle, 0);
                    CloseHandle(handle);
                }
            }
        }

        pub fn configure_hidden_command(cmd: &mut std::process::Command) {
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
    }

    pub use platform::{configure_hidden_command, is_pid_alive, terminate_pid, DaemonLock};

    /// 生成 32 字节随机 hex token（macOS 用 `/dev/urandom`，Windows 用 `BCryptGenRandom`）
    pub fn generate_token() -> String {
        let mut buf = [0u8; 32];
        if !platform::fill_random_bytes(&mut buf) {
            // 极端兜底：时间戳 + PID
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let pid = std::process::id() as u128;
            let bytes = (nanos ^ (pid << 64)).to_le_bytes();
            buf[..16].copy_from_slice(&bytes);
            buf[16..].copy_from_slice(&bytes);
        }
        buf.iter().map(|b| format!("{b:02x}")).collect()
    }

    pub fn write_meta(meta: &DaemonMeta) -> Result<(), String> {
        let path = meta_file_path()?;
        let tmp = path.with_extension("json.tmp");
        let payload =
            serde_json::to_string(meta).map_err(|e| format!("序列化 daemon.json 失败: {e}"))?;

        let mut opts = OpenOptions::new();
        opts.create(true).truncate(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }

        let mut f = opts
            .open(&tmp)
            .map_err(|e| format!("写入临时 daemon.json 失败: {e}"))?;
        f.write_all(payload.as_bytes())
            .map_err(|e| format!("写入 daemon.json 失败: {e}"))?;
        drop(f);

        // Windows 下极偶尔会与并发读取冲突，重试两次后兜底覆盖
        let mut last_err = None;
        for _ in 0..3 {
            match fs::rename(&tmp, &path) {
                Ok(()) => return Ok(()),
                Err(e) => {
                    last_err = Some(e);
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        }
        Err(format!(
            "替换 daemon.json 失败: {}",
            last_err.map(|e| e.to_string()).unwrap_or_default()
        ))
    }

    pub fn remove_meta_if_owned(my_pid: u32) {
        if let Ok(meta) = read_meta() {
            if meta.pid == my_pid {
                if let Ok(path) = meta_file_path() {
                    let _ = fs::remove_file(path);
                }
            }
        }
    }

    pub fn read_meta() -> Result<DaemonMeta, String> {
        let path = meta_file_path()?;
        let content =
            fs::read_to_string(&path).map_err(|e| format!("读取 daemon.json 失败: {e}"))?;
        serde_json::from_str(&content).map_err(|e| format!("解析 daemon.json 失败: {e}"))
    }

    pub struct IpcServerHandle {
        shutdown: Arc<AtomicBool>,
        port: u16,
    }

    impl IpcServerHandle {
        pub fn start<F>(handler: F) -> Result<(Self, DaemonMeta), String>
        where
            F: Fn(DaemonCommand) -> DaemonResponse + Send + Sync + 'static,
        {
            let listener = TcpListener::bind("127.0.0.1:0")
                .map_err(|e| format!("绑定 Daemon IPC 端口失败: {e}"))?;
            let port = listener
                .local_addr()
                .map_err(|e| format!("获取 IPC 端口失败: {e}"))?
                .port();
            let token = generate_token();
            let meta = DaemonMeta {
                pid: std::process::id(),
                port,
                token: token.clone(),
                version: CURRENT_VERSION.to_string(),
            };
            write_meta(&meta)?;

            let shutdown = Arc::new(AtomicBool::new(false));
            let thread_shutdown = shutdown.clone();
            let handler = Arc::new(handler);

            std::thread::Builder::new()
                .name("daemon-ipc-server".into())
                .spawn(move || {
                    run_ipc_loop(listener, token, thread_shutdown, handler);
                })
                .map_err(|e| format!("启动 IPC 服务线程失败: {e}"))?;

            Ok((Self { shutdown, port }, meta))
        }

        pub fn stop(&self) {
            self.shutdown.store(true, Ordering::SeqCst);
            let _ = TcpStream::connect(("127.0.0.1", self.port));
            remove_meta_if_owned(std::process::id());
        }
    }

    impl Drop for IpcServerHandle {
        fn drop(&mut self) {
            self.stop();
        }
    }

    pub(super) fn run_ipc_loop<F>(
        listener: TcpListener,
        expected_token: String,
        shutdown: Arc<AtomicBool>,
        handler: Arc<F>,
    ) where
        F: Fn(DaemonCommand) -> DaemonResponse + Send + Sync + 'static,
    {
        for stream in listener.incoming() {
            if shutdown.load(Ordering::SeqCst) {
                break;
            }
            let Ok(stream) = stream else { continue };
            // 每个连接独立线程：ReloadConfig（重建数据源）、SetHttpService（停止并 join
            // HTTP 监听线程）等慢命令不得阻塞 Ping / GetStatus / SetGuiAlive 等轻量请求。
            let token = expected_token.clone();
            let handler = handler.clone();
            let spawned = std::thread::Builder::new()
                .name("daemon-ipc-client".into())
                .spawn(move || {
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                    handle_client(stream, &token, &*handler);
                });
            if let Err(e) = spawned {
                log::warn!("[DaemonIPC] 启动 IPC 处理线程失败: {e}");
            }
        }
    }

    pub(super) fn handle_client<F>(mut stream: TcpStream, expected_token: &str, handler: &F)
    where
        F: Fn(DaemonCommand) -> DaemonResponse,
    {
        let mut line = String::new();
        {
            let mut reader = BufReader::new(&stream);
            if reader.read_line(&mut line).is_err() || line.trim().is_empty() {
                return;
            }
        }
        let resp = match serde_json::from_str::<DaemonRequest>(line.trim()) {
            Ok(req) if req.token == expected_token => handler(req.cmd),
            Ok(_) => DaemonResponse::Error {
                message: "unauthorized".to_string(),
            },
            Err(e) => DaemonResponse::Error {
                message: format!("invalid request: {e}"),
            },
        };
        if let Ok(mut encoded) = serde_json::to_string(&resp) {
            encoded.push('\n');
            let _ = stream.write_all(encoded.as_bytes());
            let _ = stream.flush();
        }
    }

    pub fn send_command_to(meta: &DaemonMeta, cmd: DaemonCommand) -> Result<DaemonResponse, String> {
        let addr = std::net::SocketAddr::from(([127, 0, 0, 1], meta.port));
        let mut stream = TcpStream::connect_timeout(&addr, Duration::from_millis(800))
            .map_err(|e| format!("连接 Daemon 失败: {e}"))?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));

        let req = DaemonRequest {
            token: meta.token.clone(),
            cmd,
        };
        let mut line =
            serde_json::to_string(&req).map_err(|e| format!("序列化 IPC 请求失败: {e}"))?;
        line.push('\n');
        stream
            .write_all(line.as_bytes())
            .map_err(|e| format!("发送 IPC 请求失败: {e}"))?;
        stream.flush().ok();

        let mut resp_line = String::new();
        let mut reader = BufReader::new(stream);
        reader
            .read_line(&mut resp_line)
            .map_err(|e| format!("读取 Daemon 响应失败: {e}"))?;
        serde_json::from_str(resp_line.trim())
            .map_err(|e| format!("解析 Daemon 响应失败: {e}"))
    }

    pub fn send_command(cmd: DaemonCommand) -> Result<DaemonResponse, String> {
        let meta = read_meta()?;
        send_command_to(&meta, cmd)
    }

    /// 确保与当前版本一致的 Daemon 正在运行；未运行或版本过期时自动拉起。
    pub fn ensure_daemon_running() -> Result<(), String> {
        if let Ok(meta) = read_meta() {
            if let Ok(DaemonResponse::Pong { pid, version }) =
                send_command_to(&meta, DaemonCommand::Ping)
            {
                if version == CURRENT_VERSION {
                    return Ok(());
                }
                log::info!(
                    "[DaemonIPC] 检测到旧版 Daemon (pid={pid}, v{version} != v{CURRENT_VERSION})，正在重启"
                );
                let _ = send_command_to(&meta, DaemonCommand::Shutdown);
                let deadline = Instant::now() + Duration::from_secs(3);
                while Instant::now() < deadline && is_pid_alive(pid) {
                    std::thread::sleep(Duration::from_millis(50));
                }
                if is_pid_alive(pid) {
                    terminate_pid(pid);
                    let kill_deadline = Instant::now() + Duration::from_millis(500);
                    while Instant::now() < kill_deadline && is_pid_alive(pid) {
                        std::thread::sleep(Duration::from_millis(30));
                    }
                }
            }
        }

        spawn_daemon_process()?;

        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if let Ok(meta) = read_meta() {
                if let Ok(DaemonResponse::Pong { version, .. }) =
                    send_command_to(&meta, DaemonCommand::Ping)
                {
                    if version == CURRENT_VERSION {
                        log::info!("[DaemonIPC] 后台 Daemon 已就绪 (port={})", meta.port);
                        return Ok(());
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(80));
        }
        Err("等待后台 Daemon 启动超时".to_string())
    }

    fn spawn_daemon_process() -> Result<(), String> {
        let exe = std::env::current_exe()
            .map_err(|e| format!("无法获取当前可执行文件路径: {e}"))?;
        let mut cmd = std::process::Command::new(&exe);
        cmd.arg("--daemon")
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        configure_hidden_command(&mut cmd);
        cmd.spawn()
            .map_err(|e| format!("拉起后台 Daemon 失败: {e}"))?;
        log::info!("[DaemonIPC] 已拉起后台 Daemon: {}", exe.display());
        Ok(())
    }

    /// 异步通知 Daemon 重载配置（数据源、定价、过滤设置变更后调用）
    pub fn notify_reload_async() {
        #[cfg(not(test))]
        std::thread::spawn(|| {
            if send_command(DaemonCommand::ReloadConfig).is_err() {
                // 若 Daemon 意外退出则自动拉起（拉起后会直接读取最新 pricing.db）
                let _ = ensure_daemon_running();
            }
        });
    }

    /// 同步通知 Daemon GUI 存活态与 PID（用于同步托盘/菜单栏“后台模式”文案和彻底退出）
    pub fn notify_gui_alive(alive: bool, pid: Option<u32>) {
        let _ = send_command(DaemonCommand::SetGuiAlive { alive, pid });
    }

    /// 同步请求 Daemon 优雅退出并等待（用于彻底退出或自动更新前释放 EXE 文件锁）
    pub fn request_shutdown() {
        let Ok(meta) = read_meta() else { return };
        let pid = meta.pid;
        let _ = send_command_to(&meta, DaemonCommand::Shutdown);
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && is_pid_alive(pid) {
            std::thread::sleep(Duration::from_millis(40));
        }
        if is_pid_alive(pid) {
            log::warn!("[DaemonIPC] Daemon (pid={pid}) 优雅退出超时，强制终止以释放进程锁");
            terminate_pid(pid);
            let kill_deadline = Instant::now() + Duration::from_millis(500);
            while Instant::now() < kill_deadline && is_pid_alive(pid) {
                std::thread::sleep(Duration::from_millis(30));
            }
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
pub use imp::*;

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
#[allow(dead_code)]
pub fn ensure_daemon_running() -> Result<(), String> {
    Ok(())
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
#[allow(dead_code)]
pub fn notify_reload_async() {}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
#[allow(dead_code)]
pub fn notify_gui_alive(_alive: bool, _pid: Option<u32>) {}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
#[allow(dead_code)]
pub fn request_shutdown() {}

#[cfg(all(test, any(target_os = "macos", target_os = "windows")))]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[test]
    fn ipc_roundtrip_and_token_auth() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let token = generate_token();
        assert_eq!(token.len(), 64);
        let expected = token.clone();

        let server = std::thread::spawn(move || {
            for _ in 0..3 {
                let (stream, _) = listener.accept().unwrap();
                imp::handle_client(stream, &expected, &|cmd| match cmd {
                    DaemonCommand::Ping => DaemonResponse::Pong {
                        pid: 42,
                        version: CURRENT_VERSION.to_string(),
                    },
                    DaemonCommand::SetHttpService { enabled } => DaemonResponse::Status {
                        menubar_running: false,
                        menubar_enabled: false,
                        http_running: enabled,
                        http_enabled: enabled,
                        http_port: if enabled { 19810 } else { 0 },
                        collection_errors: vec![],
                    },
                    _ => DaemonResponse::Ok,
                });
            }
        });

        // 1. 合法 token 返回 Pong
        let valid_meta = DaemonMeta {
            pid: 42,
            port,
            token,
            version: CURRENT_VERSION.to_string(),
        };
        let resp = send_command_to(&valid_meta, DaemonCommand::Ping).unwrap();
        assert_eq!(
            resp,
            DaemonResponse::Pong {
                pid: 42,
                version: CURRENT_VERSION.to_string()
            }
        );

        // 2. SetHttpService 返回包含 http 状态的 Status
        let resp =
            send_command_to(&valid_meta, DaemonCommand::SetHttpService { enabled: true }).unwrap();
        assert_eq!(
            resp,
            DaemonResponse::Status {
                menubar_running: false,
                menubar_enabled: false,
                http_running: true,
                http_enabled: true,
                http_port: 19810,
                collection_errors: vec![],
            }
        );

        // 3. 错误 token 返回 unauthorized
        let bad_meta = DaemonMeta {
            token: "wrong-token".to_string(),
            ..valid_meta
        };
        let resp = send_command_to(&bad_meta, DaemonCommand::Ping).unwrap();
        assert!(matches!(resp, DaemonResponse::Error { message } if message == "unauthorized"));

        server.join().unwrap();
    }

    #[test]
    fn current_process_pid_is_alive() {
        assert!(is_pid_alive(std::process::id()));
        assert!(!is_pid_alive(0));
    }

    #[test]
    fn slow_handler_does_not_block_other_connections() {
        use std::sync::atomic::AtomicBool as TestAtomicBool;
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let token = generate_token();
        let expected = token.clone();
        let shutdown = std::sync::Arc::new(TestAtomicBool::new(false));
        let handler = std::sync::Arc::new(|cmd: DaemonCommand| match cmd {
            DaemonCommand::GetStatus => {
                std::thread::sleep(std::time::Duration::from_millis(600));
                DaemonResponse::Ok
            }
            DaemonCommand::Ping => DaemonResponse::Pong {
                pid: std::process::id(),
                version: CURRENT_VERSION.to_string(),
            },
            _ => DaemonResponse::Ok,
        });
        let server_shutdown = shutdown.clone();
        let server = std::thread::spawn(move || {
            imp::run_ipc_loop(listener, expected, server_shutdown, handler);
        });
        let meta = DaemonMeta {
            pid: std::process::id(),
            port,
            token,
            version: CURRENT_VERSION.to_string(),
        };

        // 一个慢命令占住连接期间，另一个连接上的轻量请求仍应立即得到响应。
        let slow_meta = meta.clone();
        let slow = std::thread::spawn(move || send_command_to(&slow_meta, DaemonCommand::GetStatus));
        std::thread::sleep(std::time::Duration::from_millis(80));
        let started = std::time::Instant::now();
        let resp = send_command_to(&meta, DaemonCommand::Ping).unwrap();
        assert!(matches!(resp, DaemonResponse::Pong { .. }));
        assert!(
            started.elapsed() < std::time::Duration::from_millis(400),
            "Ping 被慢命令阻塞: {:?}",
            started.elapsed()
        );
        assert!(slow.join().unwrap().is_ok());

        shutdown.store(true, std::sync::atomic::Ordering::SeqCst);
        let _ = std::net::TcpStream::connect(("127.0.0.1", port));
        server.join().unwrap();
    }
}
