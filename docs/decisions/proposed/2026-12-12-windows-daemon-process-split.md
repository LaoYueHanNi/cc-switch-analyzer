# DR: Windows 适配（单二进制双进程后台常驻）

Status: proposed

## Problem

在 macOS 上已落地 [macOS 单二进制双进程后台常驻](../implemented/2026-12-12-macos-daemon-process-split.md)（关闭主窗口后 GUI 进程退出、仅留 `--daemon` 常驻，Physical Footprint 降至 23–37 MB，CPU 0.0%）。

当前 Windows 端仍运行单进程后台常驻模式（[后台常驻模式](../implemented/2026-09-30-headless-background-mode.md)）：关闭窗口时销毁 WebView2，Rust 主进程继续承载 `BackgroundCollector`、`TrafficMonitorServerHandle`（`127.0.0.1:19810–19820`）与 Tauri 系统托盘。存在两点需要评估与推进：
1. 需在 Windows 实机验证单进程销毁 WebView2 后的真实工作集 / 私有提交内存，以及双进程 `--daemon` 模式能否进一步降低后台内存占用；
2. 若 macOS 与 Windows 长期维护两套生命周期路径（双进程 vs 单进程 `prevent_exit` + 重建 WebView），会增加状态机维护成本；统一为单二进制 `--daemon` 双进程模型可同时保留 Windows 免安装单 EXE（`pnpm tauri build --no-bundle`）。

## Proposal

复用 macOS 已验证的单二进制 `--daemon` 双进程架构，将 Windows 后台常驻能力补齐到 `services/daemon_ipc.rs` 与 `services/daemon.rs`：

1. **单实例互斥与进程管理（`services/daemon_ipc.rs`）**：
   - 将 Unix `flock` / `kill` 分支扩展为跨平台实现：Windows 使用命名内核对象 `CreateMutexW("Local\\CCSwitchAnalyzerDaemon")`（或独占文件锁）做单实例互斥，进程存活检测与终止使用 Win32 `OpenProcess` / `GetExitCodeProcess` / `TerminateProcess`（零重型外部依赖）。
   - 复用现有 Loopback TCP（`127.0.0.1:0`）+ `~/.cc-switch-analyzer/daemon.json`（`%USERPROFILE%\.cc-switch-analyzer\daemon.json`）+ 32 字节随机 token NDJSON 协议；token 生成在 Windows 使用 `BCryptGenRandom` 或时间戳+熵源兜底。
   - 双方互拉进程时通过 `std::os::windows::process::CommandExt::creation_flags(0x08000000)`（`CREATE_NO_WINDOW`）启动，避免闪烁黑色控制台窗口。
2. **TrafficMonitor HTTP 服务迁移至 Daemon（`services/daemon.rs` + `commands/traffic_monitor.rs`）**：
   - 扩展 `DaemonCommand` / `DaemonResponse`：新增 `SetHttpService { enabled: bool }`，并在 `DaemonResponse::Status` 中携带 `http_running: bool` 与 `http_port: u16`。
   - Daemon 启动时按 `pricing.db::settings.tm_service_enabled` 恢复 `TrafficMonitorServerHandle`；GUI 侧 `get_http_service_status` / `toggle_http_service` 改走 IPC 委托 Daemon 执行，避免 GUI 退出导致 `/api/today` 端口断连。
3. **Windows 系统托盘迁移至 Daemon（`services/daemon.rs`）**：
   - Daemon 直接使用 Tauri 同源独立 crate `tray-icon` + `muda`（不引入 `wry` / WebView2），在主线程运行轻量 Win32 消息循环（`GetMessageW` / `TranslateMessage` / `DispatchMessageW`）托管托盘图标与右键菜单（显示窗口 / 进入或退出后台模式 / 检查更新 / 退出）。
   - 左键单击托盘或点击「显示窗口」拉起当前 EXE（无参），由 `tauri-plugin-single-instance` 唤醒或新建主窗口；「进入后台模式」/「检查更新」沿用 `--enter-background` / `--check-update` 参数透传；托盘「退出」先终止存活 GUI 再停止 `BackgroundCollector` 与 `TrafficMonitorServerHandle` 退出。
4. **GUI 生命周期统一（`lib.rs` / `services/headless.rs`）**：
   - 移除 `lib.rs` 与 `headless.rs` 中针对 macOS 与 Windows 的双轨分叉：Windows 上「关闭即进入后台模式」同样保存窗口几何、通知 Daemon `SetGuiAlive(false)` 并 `app.exit(0)`，开机自启与双击 EXE 仍直接打开 GUI 主窗口并自动拉起 Daemon。
   - 自动更新安装前同样通过 `shutdown_daemon` 优雅停止 Daemon，防止覆盖 EXE 时因文件句柄占用导致更新失败（Windows 对运行中 EXE 存在文件锁，此步骤尤为关键）。

## Alternatives considered

- **Windows 保持单进程 headless 模式，仅 macOS 使用双进程**：零额外开发量，且 WebView2 本身是独立子进程；但会长期保留单/双进程两套 `headless.rs` 与 `lib.rs` 生命周期代码，且 Windows 实机下 Tauri/wry 宿主进程仍可能保留部分图形/窗口内存。建议在 Windows 实施前先实测单进程 headless 内存基线，若收益明显或为统一双端架构则按本提案推进。
- **拆分独立 `cc-switch-analyzer-daemon.exe`（Cargo Workspace + sidecar）**：编译期隔离更彻底，但会破坏 Windows 免安装单 EXE（`pnpm tauri build --no-bundle`）分发形态，且与 macOS 实测已验证的单二进制 `--daemon` 方案不一致。
- **Windows IPC 改用 Named Pipe**：需要引入新依赖或编写较多异步/同步重叠 IO 代码，而 Loopback TCP + token 已在 macOS 跑通且零新依赖，保持双端一致最简洁。

## Acceptance criteria

- Windows 实机运行 `pnpm tauri build --no-bundle` 仍产出单个免安装 `cc-switch-analyzer.exe`，双击直接打开 GUI 主窗口。
- 开启「关闭窗口时销毁界面」并点关闭按钮后，GUI 进程与 WebView2 子进程全部退出，仅留 1 个 `--daemon` 进程常驻，托盘图标、后台定时采集与 TrafficMonitor `/api/today` 服务持续可用（`traffic-monitor-plugin/test.bat` 断线与恢复测试通过）。
- 点击托盘图标可秒级重新拉起 GUI 并恢复上次窗口尺寸/位置；托盘「退出」与菜单/设置修改数据源、定价、TM 开关均实时同步无残留进程。
- 启动、切换后台、退出全程不闪烁黑色控制台窗口；自动更新替换 EXE 前能干净释放 Daemon 文件锁。
- `pnpm test:rust`、`pnpm test`、`pnpm build:tauri-frontend`、`node docs/decisions/check.mjs` 全部通过。

## Risks

- **Windows 运行中 EXE 文件锁与覆盖更新**：Windows 不允许直接覆盖正在运行的 `.exe`；若 `shutdown_daemon` 未等 Daemon 完全退出即触发安装器，更新会失败。需要在 `request_shutdown` 中等待进程句柄彻底退出（必要时超时强杀）并在实机验证更新链路。
- **Win32 托盘消息循环与 `tray-icon` 线程亲和性**：`tray-icon` 要求在创建它的同一线程泵消息，且退出时需通过 `PostQuitMessage` 唤醒阻塞的 `GetMessageW`，否则 `Shutdown` IPC 无法干净退出主循环。
- **防病毒软件误报**：同一 EXE 自拉起 `--daemon` 子进程且无控制台窗口，个别安全软件在未签名构建下可能提示拦截，需在真机实测确认。
