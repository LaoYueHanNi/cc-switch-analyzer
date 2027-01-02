# DR: 彻底移除任务模块

Status: implemented

## Problem

项目早期在会话分析之外引入了「任务（Task）」Tab，用于把多个目录和 agent 的会话绑定到同一个任务下统一算费，并通过 `multi_terminal` 一键分屏打开。

随着数据源扩展到 12 个（其中多数是桌面应用、IDE 或无终端恢复能力的工具），以及主定位聚焦为多数据源用量与会话复盘分析，任务模块暴露出明显负担：
- **高频失真与维护成本高**：`SessionPickerDialog`、`TaskDetail`、`task.rs` 与会话模块强耦合，每次重构会话契约或扩展新客户端，都要同步维护一套平行的任务 CRUD、会话绑定和跨平台终端分屏代码；
- **实际使用频率极低**：核心价值集中在模型/供应商/趋势/实时/会话复盘，任务编排偏离工具核心职责。

## Decision

彻底移除任务模块的全部前后端实现与历史数据表：
- **前端**：移除侧边栏「任务」入口、`/task` 与 `/task/:id` 路由、`Task.vue`、`TaskDetail.vue`、`src/components/task/`（含 `SessionPickerDialog.vue`）、`stores/task.ts`、`types/task.ts` 及 `platformAdapter` 中全部 Task 方法；
- **后端**：移除 `commands/task.rs`、`services/multi_terminal.rs`、相关 `models.rs` 结构体与 `app_db.rs` 中的任务 CRUD；
- **数据库迁移**：在 `pricing.db` `migrate_v19` 中执行 `DROP TABLE IF EXISTS task_sessions; DROP TABLE IF EXISTS tasks;` 清理历史冗余表。

相关会话重构决策见 [会话模块重构与多源兼容](2027-01-02-session-module-redesign.md)。

## Alternatives considered

- **保留任务模块并同步适配 9 个会话源**：虽然可以借任务核算跨工具需求成本，但仍要持续维护任务 CRUD、独立选择器、跨平台多终端分屏（Windows Terminal / AppleScript）等整套平行链路，收益远低于长期维护负担。
- **仅在侧边栏隐藏任务入口、保留代码与表结构**：会继续产生死代码与契约漂移，反而加大后续会话模块演进时的理解与回归成本。

## Consequences

- **所得**：前后端代码大幅瘦身，会话模块不再受任务选择器与分屏启动契约牵制，演进路径更清晰。
- **代价**：不再提供“跨会话归集为任务”与“一键分屏打开任务内全部终端”功能；升级到 v19 后 `pricing.db` 中旧任务记录会被删除（不影响任何外部数据源与用量账本）。
