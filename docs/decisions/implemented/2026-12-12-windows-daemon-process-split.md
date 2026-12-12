# DR: Windows 适配（单二进制双进程后台常驻）

Status: implemented

## Problem

在 macOS 上已落地 [macOS 单二进制双进程后台常驻](./2026-12-12-macos-daemon-process-split.md)（关闭主窗口后 GUI 进程退出、仅留 `--daemon` 常驻，Physical Footprint 降至 23–37 MB，CPU 0.0%）。

此前 Windows 端运行单进程后台常驻模式（[后台常驻模式](./2026-09-30-headless-background-mode.md)）：关闭窗口时销毁 WebView2，Rust 主进程继续承载 `BackgroundCollector`、`TrafficMonitorServerHandle`（`127.0.0.1:19810–19820`）与 Tauri 系统托盘。若 macOS 与 Windows 长期维护两套生命周期路径（双进程 vs 单进程 `prevent_exit` + 重建 WebView），会增加 `lib.rs` / `headless.rs` 状态机维护成本，且单进程宿主在销毁 WebView2 后仍保留 Tauri/wry 运行时开销。

同时需要保留 Windows 免安装单 EXE（`pnpm tauri build --no-bundle`）分发形态，且开机自启与双击 EXE 仍直接打开 GUI 主窗口。

## Decision

复用 macOS 已验证的单二进制 `--daemon` 双进程架构，将 Windows 后台常驻能力补齐到 `services/daemon_ipc.rs` 与 `services/daemon.rs`，实现 macOS / Windows 生命周期统一：

1. **跨平台单实例互斥与进程管理（`services/daemon_ipc.rs`）**：
   - 将 Unix `flock` / `kill` 扩展为跨平台实现：Windows 使用命名内核互斥体 `CreateMutexW("Local\\CCSwitchAnalyzerDaemon")` 做单实例互斥（进程崩溃或强杀时内核自动释放），进程存活检测与终止使用 Win32 `OpenProcess` / `GetExitCodeProcess` / `TerminateProcess`。
   - 复用 Loopback TCP（`127.0.0.1:0`）+ `~/.cc-switch-analyzer/daemon.json`（Windows 为 `%USERPROFILE%\.cc-switch-analyzer\daemon.json`）+ 32 字节随机 token NDJSON 协议；Windows token 通过 `BCryptGenRandom` 生成。
   - 双方互拉进程均设置 `CREATE_NO_WINDOW`（`0x08000000`），避免弹出或闪烁黑色控制台窗口。
   - `request_shutdown` 发出 `Shutdown` 后等待进程彻底退出（最长 3 秒），超时后强制 `TerminateProcess` 并再次确认退出，避免自动更新覆盖 EXE 时因运行中文件句柄占用失败。
2. **TrafficMonitor HTTP 服务迁移至 Daemon（`services/daemon.rs` + `commands/traffic_monitor.rs`）**：
   - 扩展 `DaemonCommand::SetHttpService { enabled }` 与 `DaemonResponse::Status`（新增 `http_running`、`http_enabled`、`http_port`，带 `#[serde(default)]` 兼容）。
   - Daemon 启动时按 `pricing.db::settings.tm_service_enabled` 恢复 `TrafficMonitorServerHandle`；GUI 侧 `get_http_service_status` / `toggle_http_service` 通过 IPC 委托 Daemon 执行，GUI 退出不影响 `/api/today` 服务。
3. **Windows 系统托盘迁移至 Daemon（`services/daemon.rs`）**：
   - Daemon 直接使用与 Tauri 依赖树同版本的独立 crate `tray-icon` + `muda`（不引入 `wry` / WebView2），在主线程先建立 Win32 消息队列再运行 `GetMessageW` / `TranslateMessage` / `DispatchMessageW` 轻量消息循环，承载托盘图标（加载 EXE 嵌入的 `32512` 图标资源）与右键菜单（显示窗口 / 进入或退出后台模式 / 检查更新 / 退出）。
   - 左键单击托盘或点击「显示窗口」无参拉起当前 EXE，由 `tauri-plugin-single-instance` 唤醒或新建主窗口；「进入后台模式」/「检查更新」透传 `--enter-background` / `--check-update`；`SetGuiAlive` 通过自定义线程消息 `WM_USER + 1` 在主线程安全同步菜单文案；`Shutdown` 与托盘「退出」通过 `PostThreadMessageW(..., WM_QUIT)` 唤醒主线程退出循环，有序 `drop(tray)` 移除托盘图标（避免残留幽灵图标）并停止采集、HTTP 与 IPC 服务。
4. **GUI 生命周期统一（`lib.rs` / `services/headless.rs`）**：
   - macOS 与 Windows 共用双进程分支：关闭主窗口（开启 `destroy_on_close`）或触发「立即进入后台模式」（`toggle_headless_mode`）时，保存窗口几何、通知 Daemon `SetGuiAlive(false)`，置 `keep_daemon = true` 后 `app.exit(0)`，彻底退出 GUI 与 WebView2 子进程；彻底退出或自动更新前经 `shutdown_daemon` 同步关闭 Daemon。Linux 保留单进程回退分支。

## Alternatives considered

- **Windows 保持单进程 headless 模式，仅 macOS 使用双进程**：零额外开发量，且 WebView2 本身是独立子进程；但会长期维护单/双进程两套 `headless.rs` 与 `lib.rs` 生命周期状态机，且 GUI 宿主进程无法彻底退出。统一为双进程模型后，双端维护面与行为语义一致。
- **拆分独立 `cc-switch-analyzer-daemon.exe`（Cargo Workspace + sidecar）**：编译期隔离更彻底，但会破坏 Windows 免安装单 EXE（`pnpm tauri build --no-bundle`）分发形态，且与 macOS 已落地的单二进制 `--daemon` 方案不一致。
- **Windows IPC 改用 Named Pipe**：需要额外依赖或复杂重叠 IO 代码，而 Loopback TCP + 随机 token 零重型依赖且已在 macOS 验证，双端复用同一协议最简洁。

## Consequences

- **所得**：Windows 与 macOS 统一为单二进制 `--daemon` 双进程模型，保留 `pnpm tauri build --no-bundle` 免安装单 EXE；关闭窗口进入后台后 GUI 与 WebView2 子进程全部退出（Windows release 实测：前台 8 进程工作集 517.1 MB / 私有提交 256.6 MB，进入后台后仅留 1 个 `--daemon` 进程，工作集降至 **35.6 MB**、私有提交 **18.3 MB**），系统托盘、后台定时采集与 TrafficMonitor `/api/today` 服务持续可用；退出时主线程有序销毁托盘与服务句柄，不留幽灵图标或残留文件锁。
- **代价**：Windows 后台唤醒 GUI 需经历冷启动（约 0.5–1.5s）；新增 `tray-icon`、`muda`、`windows-sys` 为 Windows 目标直接依赖（均复用 Tauri 已有依赖树版本）；与 macOS 相同，`--daemon` 分支靠入口分流而非 Cargo 编译期隔离 Tauri 依赖。
