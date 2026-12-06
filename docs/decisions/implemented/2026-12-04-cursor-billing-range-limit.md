# DR: Cursor 账单查询按 30 天分段

Status: implemented

## Problem

`GET /api/dashboard/v2/query-billing-items` 拒绝跨度超过 31 天的请求，响应为 HTTP 400，正文是 `Time range must not exceed 31 days`。同步范围选「全部」时，应用从 2023-01-01 一次请求到明天，必然 400。失败后回退的 `export-usage-events-csv` 对 SuperGrok / 合并套餐只有表头，于是同步显示成功，`usage.csv` 却是 0 行。1 天、7 天、30 天窗口不受影响。

## Decision

任何账单查询在发出前都切成若干段，每段是半开区间，跨度不超过 30 天。上一段的 `endTime` 就是下一段的 `startTime`；接口的 `endTime` 为开区间，交界时刻只归下一段，同一条账单不会被两段各计一次。「全部」仍覆盖 2023-01-01 到明天，只是分成多段依次分页；合并用的 `start_epoch` 仍是整段窗口的起点，「全部」继续整文件覆盖。1/7/30 天窗口短于上限，仍然一次请求。单段分页上限仍是 200 页。

## Alternatives considered

- **400 时改请求最近 30 天** —— 能救回近期用量，但「全部」会静默丢掉更早的记录，和选项含义不符。
- **遇到空段就停止回溯** —— 少打几十次空请求，但中间停用超过 30 天时会截断更早的历史。
- **把「全部」从界面去掉** —— 用户无法再拉 30 天以前的 Cursor 用量。

## Consequences

- 换来：选「全部」时，合并套餐账号的 Cursor 内 Grok（如 `grok-4.7-medium`）和没有模型名的 `grok-build` 行能写入 `usage.csv`。已安装的 0.8.22 没有这段逻辑，改范围到 30 天并立即同步即可拿到近 30 天。
- 代价：「全部」会按大约每 30 天一次请求回溯到 2023 年，空段也要打。单段超过 200 页仍会截断并打日志。
- 关联：[dashboard v2 账单明细](./2026-12-03-cursor-v2-billing-items.md)。
