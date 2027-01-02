# DR: 会话模块重构与多源兼容方案

Status: implemented

## Problem

原有会话模块存在六大结构性痛点，导致大部分新接入的数据源被迫屏蔽在会话视图之外，且已开放源也频繁出现误判：
1. **看用量与终端恢复强耦合**：`SourceCapabilities` 仅有单一 `session_management: bool`，12 个源中 8 个被屏蔽；已放行的 Kimi / PI 因前端 `v-else` 兜底被误识别为 Claude Code 并错误调用 `claude --resume`。
2. **强假设所有源都有本地磁盘路径**：无路径源全部混进「未知项目」黑洞；Proma 将逻辑工作区名写入 `sessions.project_dir`，若直接开放会被当成磁盘目录传给终端。
3. **双表并存与历史死代码**：`sessions` 与 `session_titles` 两张表并存，`query_sessions_with_cost` / `get_session_titles` / `useSessionTitles` 等旧接口残留；`sessions.source` 混杂子终端名、数据源规范名与 `not_found` 状态位。
4. **CCS 子客户端盲猜与跨源去重断层**：`RawRecord` 未透出 CCS `app_type`，查询期只能盲扫本地文件兜底；同时跨源优先级去重让端侧吸收网关后，若端侧被会话页屏蔽，对应会话会双向消失。
5. **筛选上下文隐形与性能重**：会话页不展示 `FilterBar` 却暗中复用其筛选（默认仅 1 天）；点击项目时一次性拉取全部会话的密度图与模型拆解，大项目卡顿。
6. **高风险外部文件删除逻辑**：虽在 UI 注释了删除按钮，但后端仍保留直接删除 `~/.claude/projects/*.jsonl` 的 `delete_claude_session`，与项目“外部数据只读”原则冲突。

## Decision

围绕「**复盘分析为主、终端恢复为辅**」的定位，全面重构会话模块前后端：

1. **正交能力模型与 9 源准入**：
   - 将 `SourceCapabilities` 拆分为 `session_granularity`（`Real` / `None`）、`project_kind`（`LocalPath` / `Workspace` / `None`）、`fallback_group_by_source`（缺少目录时按源独立成卡而非落入「未归属」）和 `incremental_scan`。
   - 纳入全部 9 个真实会话源（CCS、OpenCode、Kimi、PI、DSH、Proma、Antigravity、ZCode、MiniMax）；彻底排除 Cursor（按日聚合 CSV，无真实会话）以及纯网关源 AIProxy / Magpie。
   - 查询管道始终先在**全量已启用数据源**上执行 `fetch_deduped_records` 跨源去重，再按 `session_granularity == Real` 过滤；`claude-desktop` 沿用既有约定继续排除在会话统计外。
2. **客户端粒度拆分与精准元数据解析**：
   - `RawRecord` 透出 `client_hint`（CCS 读取 `proxy_request_logs.app_type`），会话层按真实客户端（`claude` / `codex` / `grokbuild` / `opencode` / `kimi` / `pi` / `dsh` / `proma` / `antigravity` / `zcode` / `minimax` / `gemini` / `mcode` / `hermes`）展示与筛选。
   - `pricing.db` `migrate_v19` 扩展 `sessions` 表增加 `db_type` / `client_type` / `project_kind` / `updated_at`，回填存量行、清除 `not_found` 并删除 `session_titles` 旧表；`migrate_v20` 进一步增加 `parent_session_id` 与 `agent_name` 支持父子代理归并；同时清理 `delete_claude_session` 与旧平铺会话接口。
   - `DataSource` trait 新增可选钩子 `sync_session_metadata(&self, app_db)`（默认空操作，实现方须自带 mtime / content stamp 缓存保证未变更时零 I/O），由查询层统一遍历调用，不再在 `session_query.rs` 里按源名硬编码同步逻辑。
   - 扫描型源统一通过 `upsert_session_meta_on_conn` / `upsert_session_meta_with_parent_on_conn` 写入元数据（空串不覆盖已有有效字段）：
     - **DSH**：兼容插件模式与会话扫描双模式——优先按 mtime 同步插件目录 `<dsh_plugin_data_dir>/sessions.json`（含 `title`、`cwd`、`origin`、`parentSession`、`subagentName`、`subagentLabel`、`subagentMode`），缺失时回填原生 `~/.dsh/sessions/**/session*.jsonl(.zstd)`（解析 `session`、`session/title` last-wins、`subagent/catalog`、`subagent/descriptor`）；严格对齐 `dsh-token-usage` 口径，仅将 `origin=subagent|side` 或 `subagentMode=external` 的子代理/旁路会话归并至父会话，普通分支（fork）保持独立；
     - **Proma**：读取 `agent-sessions.json` 标题与工作区名，标记 `project_kind = 'workspace'`；
     - **Antigravity**：只读读取 `~/.gemini/antigravity*/conversation_summaries.db` 提取 `parent_conversation_id`、`agent_name`、原生 `title` 与 `workspace_uris` 本地路径，将子代理及 swarm worker 归并到顶层父会话统计，且优先使用父会话工作区路径避免临时 worktree 污染；
     - **ZCode / MiniMax**：先按源独立成组 + 短 ID 兜底。
   - 查询期仅对 OpenCode 和 CCS 缺失项按 `client_hint` 精准分发解析，不再全盘盲扫。
3. **三段式分类展示、双视图与懒加载契约**：
   - 后端拆为 `commands/session_query.rs` 三个同口径命令：`query_session_groups`（一级分组）、`query_session_list`（分页摘要，扁平流与分组二级页共用，含 `subagentCount`）、`query_session_detail`（展开单会话时按需懒加载上下文、缓存命中率、密度图、模型拆解与归并子代理明细 `subagents`）。
   - 前端 [SessionAnalysis.vue](../../../src/views/SessionAnalysis.vue) 提供独立筛选条（默认近 7 天，支持 1天/7天/30天/全部 + 自定义区间、按工具筛选、关键词搜索、排序与「按分组 / 全部会话」双视图），不与主页 `FilterBar` 互相触发。
   - 「按分组」自动分区：**本地项目**（按规范化路径跨工具聚合，卡片右上角收敛为单个「终端 ▾」菜单）、**工作区与应用分组**（Proma 按工作区，无目录或声明 `fallback_group_by_source` 的源在缺失目录时按源各自独立成卡，无终端按钮）、**未归属**（仅目录型源孤儿会话）。
   - 终端启动与会话恢复严格按显式白名单注册表驱动（当前为 `claude` / `opencode` / `codex` / `grokbuild`）：后端 `can_resume_client` 决定 `can_resume`，前端 [sessionClient.ts](../../../src/utils/sessionClient.ts) 的 `TERMINAL_LAUNCH_CLIENTS` 与 [useSessionResume.ts](../../../src/composables/useSessionResume.ts) 统一驱动下拉菜单、页头按钮与恢复分发，杜绝未知源误调 Claude。
4. **后续持续扩展的接入契约与不变量**：
   - **新增数据源入会话**：只需声明 `SourceCapabilities`（含 `session_granularity`、`project_kind`、`fallback_group_by_source`）、按需覆写 `DataSource::sync_session_metadata` 并在 scanner 写入 `sessions` 表，无需修改 `session_query.rs`；前端仅需在 `sessionClient.ts` 补一条名称与配色（未注册也有安全兜底）。
   - **主键全局唯一性红线**：`sessions` 表沿用单列 `session_id TEXT PRIMARY KEY`；新接入源若原生会话 ID 非全局唯一（如自增整数），必须在入库 `session_request_logs` 与 `sessions` 前加源前缀命名空间（如 `<source>:<id>`），严禁裸用自增 ID 跨源碰撞。
   - **父子代理归并红线**：只有明确由父会话派生的子代理/旁路会话（如 Antigravity `parent_conversation_id`、DSH `origin=subagent|side`）才写入 `parent_session_id`；普通 fork/resume 分支绝不折叠。归并后的标题与项目路径始终以顶层根父会话为准，禁止子代理临时 worktree 路径或空标题反向污染父会话。
   - **新增可恢复 CLI 步骤**：在 `session_manager.rs` 新增启动/恢复命令、`session_query.rs::can_resume_client` 加入白名单，并在前端 `sessionClient.ts`（`RESUMABLE_CLIENT_TYPES`）与 `useSessionResume.ts` 同步登记，菜单与按钮自动生成。

同期移除了耦合的任务模块，见 [彻底移除任务模块](2027-01-02-remove-task-module.md)。

## Alternatives considered

- **允许 AIProxy / Magpie 网关残留记录进入会话页（提供开关）**：跨源去重已优先保留端侧，残留网关记录普遍无标题无目录且 session_id 语义弱，混入会话页会降低信噪比；主页按模型/供应商与实时页已完整覆盖网关账单。
- **默认采用扁平单列表、取消分组视图**：跨工具看同一仓库的成本聚合与目录级打开终端体验会明显退化；双视图兼顾项目复盘与全局检索。
- **将 `sessions` 表主键重构为 `(db_type, session_id)` 复合主键**：会破坏现有 `sessions` 表存量外键/查询习惯并需要整表重建；当前 9 个真实会话源均使用 UUID/带前缀 ID 天然无碰撞，通过在契约中强制非全局唯一 ID 加源前缀即可低成本规避冲突。
- **本期同时补齐 ZCode / MiniMax 标题与 Kimi / PI CLI 恢复**：ZCode / MiniMax 原始标题字段尚待实勘，不同版本 CLI 恢复参数存在兼容风险；先统一底座与兜底展示，后续按契约逐源增量补齐风险更可控。
- **复用主页全局 FilterBar**：全局 `FilterBar` 默认仅查 1 天且数据源下拉含 Cursor / AIProxy / Magpie，与会话页按客户端粒度复盘多日历史的需求冲突，改筛选还会连带触发主页全量重算。

## Consequences

- **所得**：9 个真实会话源全部纳入统一复盘体验，跨源同一本地项目自然聚合，Antigravity 与 DSH 的父子代理自动归并且展开可见独立明细；彻底根除 Kimi/PI 误当 Claude 与 Proma 工作区误作路径的问题；`DataSource::sync_session_metadata` 与前端注册表使新增数据源与新 CLI 遵循开闭原则；分页 + 懒加载显著降低大项目与全量时间窗开销；外部数据严格保持只读。
- **代价**：ZCode 与 MiniMax 暂以短 ID 展示且按源成组（后续在对应 scanner 写入 `sessions` 表即可自动升级，无需改查询与前端）；若未来接入非全局唯一 ID 的新源，须遵守加源前缀契约。
