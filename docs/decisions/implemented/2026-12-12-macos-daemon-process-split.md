# DR: macOS 单二进制双进程后台常驻（`--daemon`）

Status: implemented

## Problem

在 [后台常驻模式](./2026-09-30-headless-background-mode.md) 中，关闭主窗口时销毁 `WKWebView` 并保留 Rust 主进程。但在 macOS 上实测发现：只要创建并打开过一次主窗口，即使销毁窗口进入纯后台，主进程 RSS 仍常驻 161–164 MB（CPU 约 0.36%）；在 `window_destroyed` 中调用 `malloc_zone_pressure_relief(null, 0)` 后仅下降约 2.9 MB，说明主要内存被 AppKit / WKWebView / 系统图形框架持有，单进程内无法彻底回收。

同时需要满足：
- 开机自启或点击图标时仍直接打开 GUI 进入软件；
- 用户关闭窗口（开启后台模式）后彻底释放 GUI 进程内存，但后台采集与 macOS 原生菜单栏（`NSStatusItem`）继续运行；
- 不破坏 Windows 免安装单 EXE（`--no-bundle`）与现有打包/签名流程。

## Decision

在 macOS 上采用**单二进制双进程架构**（同一可执行文件按 `--daemon` 参数分流），由两个独立进程分担职责：

1. **Daemon 进程（`--daemon`，`services/daemon.rs`）**：
   - `main.rs` 入口顶部识别 `--daemon`，直接进入 `app_lib::run_daemon()`，完全跳过 `tauri::Builder` 与 `WKWebView`；
   - 通过 `~/.cc-switch-analyzer/daemon.lock`（`flock` 非阻塞独占锁）保证单实例；
   - 独占后台定时采集（`BackgroundCollector::start_with_state`，每轮结束后调用 `malloc_zone_pressure_relief` 归还空闲页）、原生菜单栏（入口最开头即设为 `NSApplication(Accessory)` 避免 Dock 露脸，并挂载 `NSApplicationDelegate::applicationShouldHandleReopen:` 兜底 Dock 点击唤醒 + `menubar_macos` + `MenubarHandle`，主线程调度走 libSystem `dispatch_async_f`）与本地 IPC 服务；
   - 实测 macOS arm64 release 构建下稳定运行 Physical Footprint 为 **23–37 MB**（CPU 0.0%）。
2. **GUI 进程（默认无参启动）**：
   - 开机自启 / 双击图标直接启动 GUI，在后台线程调用 `daemon_ipc::ensure_daemon_running()` 自动拉起或版本校验 Daemon（版本不一致时自动重启旧 Daemon），并上报 `SetGuiAlive(true, pid)`；
   - 关闭主窗口（开启 `destroy_on_close`）或点击「进入后台模式」时，保存窗口几何、通知 Daemon `SetGuiAlive(false)`，置 `keep_daemon = true` 后直接 `app.exit(0)`，由操作系统 100% 回收全部 GUI/WKWebView 内存；
   - `Cmd+Q` 彻底退出时 `keep_daemon = false`，连同 Daemon 一并关闭；自动更新 `downloadAndInstall` 前先调用 `shutdown_daemon` 防止旧版 Daemon 残留；
   - 点击菜单栏图标或「显示窗口」/「检查更新」/「进入后台模式」时，Daemon 直接拉起当前可执行文件（可附带 `--check-update` / `--enter-background`），复用现有 `tauri-plugin-single-instance` 唤醒或指令透传，无需反向 IPC。
3. **轻量 IPC 与 SQLite 并发（`services/daemon_ipc.rs`、`services/app_db.rs`）**：
   - 仍以 `~/.cc-switch-analyzer/pricing.db`（WAL + 5s `busy_timeout`）为配置单一事实源；
   - Daemon 绑定 `127.0.0.1:0` 随机空闲端口，原子写入 `0600` 权限的 `~/.cc-switch-analyzer/daemon.json`（含 `pid/port/token/version`），通过行分隔 JSON（NDJSON）接收 `Ping`、`GetStatus`、`SetMenubar`、`ReloadConfig`、`SetGuiAlive`、`Shutdown` 控制指令；
   - GUI 侧修改数据源、CCS 过滤、DSH/Magpie 目录或定价规则后，异步发 `ReloadConfig` 通知 Daemon 即时重载 `SharedState`。

Windows / Linux 暂维持现有单进程模式（WebView2 本身已是独立子进程），同时共享已解耦的 `BackgroundCollector`、`MenubarHandle` 与 SQLite `busy_timeout`；Windows 后续适配见 [Windows 适配提案](../proposed/2026-12-12-windows-daemon-process-split.md)。

## Alternatives considered

- **Cargo Workspace 拆分为独立 Daemon 二进制（`externalBin` sidecar）**：编译期可硬隔离 `tauri`/`wry` 依赖，但 Phase 0 实测表明单二进制 `--daemon` 跳过 Tauri 初始化后 Physical Footprint 已降至 23 MB（接近 SQLite + `NSStatusItem` 理论下限），拆独立二进制仅减少共享只读代码页（几乎不再省独占物理内存），却会显著增加 sidecar 多架构打包、macOS 签名配置及 Windows 免安装单 EXE 分发复杂度。当前 `BackgroundCollector` 与 `MenubarHandle` 已脱离 `tauri::AppHandle`，未来若确实需要独立 crate 仍可低成本迁移。
- **在单进程内继续尝试内存回收（`malloc_zone_pressure_relief` / 重建 WebView）**：实测仅释放约 2.9 MB（RSS 仍约 161.2 MB），无法解决 AppKit / WKWebView 图形框架常驻占用问题。
- **使用 Unix Domain Socket / Named Pipe 或引入 `tokio`/`interprocess` 做 IPC**：本项目后端为同步线程模型且 IPC 仅承载极低频控制指令，复用 `std::net::TcpListener` + 随机端口 + `0600` token 文件零新增依赖、无残留 socket 文件清理问题且未来易于跨平台复用。

## Consequences

- **所得**：macOS 关闭窗口进入后台后，GUI 进程完全退出、100% 释放 ~160 MB 内存，后台常驻 Physical Footprint 稳定在 ~23 MB、CPU 0.0%；开机自启与双击图标仍直接进入软件，Windows 单 EXE 与 macOS `.app` 打包流程零变化。
- **代价**：GUI 重新打开需经历冷启动（约 0.5–1.5s），且 macOS 上需要维护 Daemon 单实例锁、版本一致性检查及自动更新前停服逻辑；`--daemon` 分支依赖代码约定避免调用 Tauri API，而非 Cargo 编译期强隔离。
