# DR: GUI 双进程模式下只读采集结果与异步等待 Daemon IPC

Status: implemented

## Problem

macOS / Windows 改用单二进制双进程（GUI + `--daemon`）后，前台仍保留与单进程时代相同的 UI 线程阻塞路径：

- 前端自动刷新（默认每 1 分钟）调用 `refresh_database`，该同步 Tauri 命令在 GUI 进程内执行 `collect_local_sources`，扫描全部本地源并写 `pricing.db`；同时 Daemon 的采集线程也在每 15 秒扫描同一批源。两个进程各有独立的 `collection_gate` 与 SQLite 连接，同一批文件被重复解析、争抢写锁（`busy_timeout` 5 秒），且扫描期间 WebView2 的 UI 线程被占住，窗口整体无响应。
- 一类 GUI 命令（TrafficMonitor / 菜单栏状态查询与开关、`shutdown_daemon`、`toggle_headless_mode`）在同步命令里调用 `send_command` / `ensure_daemon_running`，同步等待 Loopback IPC（单次最长约 3.8 秒，`ensure_daemon_running` 最坏 5 秒轮询以上）；进入后台时 `notify_gui_alive(false)` 也在窗口关闭事件的主线程同步执行。Daemon 的 IPC 服务单线程串行处理，`ReloadConfig`（全量重建数据源）或 `SetHttpService`（`stop` 并 join HTTP 线程）会把后续轻量请求排在后面，造成界面数秒级冻结。

## Decision

1. 双进程下采集只归 Daemon。`commands::database::refresh_database` 在 macOS / Windows 不再调用 `collect_local_sources`，仅依赖 Daemon 的 15 秒采集循环写入 `pricing.db`，GUI 继续用现有 mtime 变更检测 + SQL 读取拿到新数据；Linux 单进程保留进程内采集与 `collection_gate`。`refresh_database` 改为 `#[tauri::command(async)]`。手动“立即扫描”命令（`scan_*_now`）同样改为异步命令，但仍在 GUI 进程执行。
2. 所有会同步等待 Daemon IPC 的 GUI 命令改为 `#[tauri::command(async)]`：`get_http_service_status`、`toggle_http_service`、`get_menubar_status`、`toggle_menubar_display`、`set_background_mode`、`toggle_headless_mode`、`shutdown_daemon`。Tauri 在异步运行时线程调用命令体，WebView 的 UI 线程只负责 IPC 收发。
3. `enter_headless_mode` 在 macOS / Windows 改为：先隐藏主窗口，再在 `enter-background` 后台线程中执行保存几何、`notify_gui_alive(false, None)`、置 `ExitFlags` 与 `app.exit(0)`。新增 `BACKGROUND_EXIT_PENDING` 原子标志，保证同一时间只运行一个退后台流程，避免窗口关闭与设置页命令并发重复触发。
4. Daemon 的 IPC 服务（`daemon_ipc::run_ipc_loop`）由“accept 后同步处理”改为“每个连接一个线程”，慢命令不再堵住 `Ping` / `GetStatus` / `SetGuiAlive` 等轻量请求；命令处理函数涉及的状态均由 `AppState` 的 Mutex/RwLock 保护。
5. 项目约定文档（AGENTS.md / CLAUDE.md）同步更新采集运行位置、异步命令与 IPC 并发行为。

## Alternatives considered

- **保留 GUI 本地采集，只把 `refresh_database` 改成 async**：UI 不再冻结，但两个进程仍会重复扫描同一批源并争抢 `pricing.db` 写锁，`database is locked` 与重复 CPU/IO 开销仍在，且违背“Daemon 独占后台采集”的分工，放弃。
- **新增 `RefreshNow` 命令让 Daemon 按需立即扫描并等待完成**：能让手动刷新立即看到新数据，但前端默认每 60 秒刷新一次，Daemon 已有 15 秒循环，按需强制扫描会增加一份重复扫描；还要扩展协议、长超时与采集控制通道，超出本次修复范围，放弃（如后续需要即时刷新可再评估）。
- **GUI 侧所有等待改为异步线程而非 `#[tauri::command(async)]`**：需要在每个命令内自行 `spawn_blocking` 并搬运 `AppState` / `AppHandle`，改动面更大；Tauri 的 `async` 属性是官方支持的移出主线程方式，放弃。
- **把 `notify_gui_alive(false)` 改为完全 fire-and-forget 线程**：GUI 可能在发送前就退出，Daemon 的托盘文案与 GUI 存活态会滞留旧值；改为整个“保存几何 → 通知 → 退出”在后台线程串行执行，既释放 UI 线程又保证通知先于退出，放弃纯 fire-and-forget。
- **把 Daemon IPC 改为 Named Pipe 或引入异步运行时**：与本次卡顿无直接关系，且破坏免安装单 EXE 与零重型依赖约束，放弃。

## Consequences

- 所得：GUI 进程不再执行定时本地采集，macOS / Windows 双进程下消除重复扫描与 GUI↔Daemon 写锁争用；等待 IPC 的命令不再占用 WebView UI 线程，设置页状态查询、服务开关、进入后台和关闭 Daemon 都不会因 Daemon 繁忙而冻结窗口；Daemon 侧慢命令不阻塞轻量命令。
- 代价与边界：前端自动刷新在双进程下只做变更检测，新数据最多滞后 Daemon 的 15 秒采集周期（加扫描耗时）；未新增 `RefreshNow`，手动刷新可能需等待下一次 Daemon 采集后才显示。手动“立即扫描”命令仍在 GUI 进程执行并写 `pricing.db`，虽已异步化，但与 Daemon 采集并发的写锁竞争尚未根除，后续可评估委托 Daemon 执行。Tauri `#[tauri::command(async)]` 的同步函数体仍在异步运行时工作线程上内联执行，不应放入分钟级阻塞任务。`RunEvent::Exit` 中的 `request_shutdown` 仍在退出阶段同步等待 Daemon 关闭（最多数秒），此时窗口已不可交互，未在本次调整。
