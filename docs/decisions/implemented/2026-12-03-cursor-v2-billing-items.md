# DR: Cursor 用量改从 dashboard v2 账单明细同步

Status: implemented

## Problem

Cursor 把 SuperGrok / 合并套餐的逐条用量从旧账本挪走了。`export-usage-events-csv` 和 `get-filtered-usage-events` 对这类账号返回空表头或空对象，但同一 Session Token 调用 `GET /api/dashboard/v2/query-billing-items` 仍能拿到每次请求的模型和四类 token。应用只同步旧 CSV，所以新绑定的账号同步成功、界面却没有用量。

## Decision

Cursor 同步优先请求 `/api/dashboard/v2/query-billing-items`（`scope=user`，沿用北京时间 1/7/30 天窗口；「全部」从 2023-01-01 拉到明天）。分页直到没有 `nextCursor`，最多 200 页。只保留 `chargeCategory=usage` 且四类 token 不全为 0 的行，映射成现有 12 列表头后仍写入 `usage.csv`：

- `prompt-text-tokens` → Input (w/o Cache Write)
- `cache-write-text-tokens` → 加进 Input (w/ Cache Write)，解析时差额记为 cache creation
- `cached-prompt-text-tokens` → Cache Read
- `completion-text-tokens` → Output Tokens
- 仪表名用 `displayExtras.model`，缺失时用 `product`（例如 `grok-build`）
- 空格或下划线的 meter 名先归一成连字符再匹配

v2 失败，或成功但 0 行时，回退旧的 `export-usage-events-csv`。窗口外的本地 CSV 行仍按原合并规则保留。

## Alternatives considered

- **只改旧 CSV 的查询参数** —— 7 天、30 天、不带日期、`strategy=requests` 都只有表头，不是窗口或列名问题。
- **改用 `get-current-period-usage` / `query-daily-usage`** —— 只有周期百分比或按日合计，没有单次请求的输入、缓存、输出拆分，计价会失真。
- **直接把 v2 JSON 写成新的缓存格式** —— 读取、合并、归因都认 `usage.csv`；转成既有列后下游不用改。

## Consequences

- 换来：合并套餐账号能再次同步出逐条 token。套餐内请求的契约价仍是 0，费用继续由本地定价按 token 计算。
- 代价：没有 `displayExtras.model` 的行（目前是 `grok-build`）用产品名当模型，对不上模型价目时费用会落空。v2 与旧 CSV 不会合并同一窗口的两份明细，避免重复计数；旧接口仍有、v2 反而为空的账号继续用旧 CSV。
- 后续修正：接口拒绝跨度超过 31 天的单次查询，「全部」从 2023-01-01 一次拉到明天会得到 HTTP 400，并退回空的旧 CSV。分段方式见 [账单时间范围上限](./2026-12-04-cursor-billing-range-limit.md)。
