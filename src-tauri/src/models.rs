use serde::{Deserialize, Serialize};

// ========== 原始请求记录（去重管道的统一数据单元）==========

#[derive(Debug, Clone)]
pub struct RawRecord {
    pub session_id: String,
    pub model: String,
    pub provider_id: String,
    /// 记录在应用库 `session_request_logs` 的主键（或源库行唯一键），空串 = 无。
    /// 供跨源去重键匹配（强键）使用；同源重复行靠它稳定判重。
    pub request_id: String,
    /// 记录所属数据源的 canonical 名（DbType::label），如 "CCS"/"OpenCode"。
    /// 用于供应商一级聚合等按数据源归并的场景；空串表示未标注。
    pub db_type: String,
    /// 源内子客户端标识（如 CCS 的 `app_type`: "claude" / "codex" / "grokbuild" / "gemini" 等）；
    /// 非混合网关源留空，会话层按 `db_type` 映射为规范 `client_type`。
    pub client_hint: String,
    pub created_at: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read: i64,
    pub cache_creation: i64,
    pub latency: i64,
    pub is_codex: bool,
}

// ========== 查询参数 ==========

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FilterParams {
    pub from_epoch: Option<i64>,
    pub to_epoch: Option<i64>,
    pub tz_offset: Option<i64>,
    /// 数据源级筛选值：为数据源 canonical 名（如 "CCS"/"OpenCode"）时按数据源过滤
    /// （scope_to_provider_source 只保留该源并剥离内部 provider 过滤）；
    /// 其他值（历史内部 provider id，如 CCS UUID、OpenCode providerID）按源内
    /// provider 过滤，由各数据源内部处理。
    pub provider_id: Option<String>,
    pub model_id: Option<String>,
    /// CCS 会话日志同步写入记录的过滤：勾选的 app_type 列表
    /// （opencode / claude / codex / grokbuild）。命中
    /// `data_source != 'proxy'`（非代理转发、由会话日志同步写入）
    /// 且 app_type 在列表内的记录被排除；None / 空列表 = 不过滤。
    /// 仅 CCS（ExternalDb）数据源消费，其他数据源忽略。
    pub ccs_filter_session_apps: Option<Vec<String>>,
}

// ========== 数据库元信息 ==========

#[derive(Debug, Clone, Serialize)]
pub struct Provider {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct DateRange {
    pub min: i64,
    pub max: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DatabaseInfo {
    pub path: String,
    pub record_count: i64,
    pub date_range: DateRange,
    pub providers: Vec<Provider>,
    pub models: Vec<String>,
}

// ========== 基础定价 ==========

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelPricing {
    pub model_id: String,
    pub input_cost_per_million: f64,
    pub output_cost_per_million: f64,
    pub cache_read_cost_per_million: f64,
    pub cache_creation_cost_per_million: f64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub daily_slots: Vec<DailySlot>,
}

// ========== 汇总统计 ==========

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SummaryData {
    pub total_requests: i64,
    pub success_count: i64,
    pub total_input: i64,
    pub total_output: i64,
    pub total_cache_read: i64,
    pub total_cache_creation: i64,
    pub avg_latency: f64,
}

// ========== 模型/供应商分组 ==========

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelBreakdown {
    pub model: String,
    pub requests: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read: i64,
    pub cache_creation: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderBreakdown {
    pub provider_name: String,
    pub provider_id: String,
    pub requests: i64,
    pub successes: i64,
    pub success_rate: f64,
    pub avg_latency: f64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderModelToken {
    pub provider_id: String,
    pub model: String,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read: i64,
    pub cache_creation: i64,
}

#[derive(Debug, Clone)]
pub struct CombinedBreakdownRow {
    pub day: String,
    pub provider_id: String,
    pub model: String,
    pub requests: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read: i64,
    pub cache_creation: i64,
    pub latency_sum: f64,
}

#[derive(Debug, Clone)]
pub struct ModelContextTierBucket {
    pub model: String,
    #[allow(dead_code)] // 从 SQL 查询结果中填充，当前计算流程不直接读取
    pub day: String,
    pub context_tier: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read: i64,
    pub cache_creation: i64,
    pub representative_epoch: i64,
    /// -1 = 谷价/无峰谷；>=0 = 命中的 dailySlot 下标
    pub slot_key: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DailyTrendRow {
    pub day: String,
    pub model: String,
    pub requests: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read: i64,
    pub cache_creation: i64,
    pub avg_latency: f64,
}

// ========== 实时趋势 ==========

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RealtimeBucket {
    pub bucket: i64,
    pub requests: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read: i64,
    pub cache_creation: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RealtimeRequestLog {
    pub session_id: String,
    /// 数据源原始会话 ID：不随 Codex 会话归属映射变化，供前端稳定去重。
    pub source_session_id: String,
    /// 记录在应用库 `session_request_logs` 的主键（空串 = 源未提供）。
    /// 前端实时指纹优先用它判重；为空时退回七元组指纹。
    pub request_id: String,
    pub model: String,
    pub provider_id: String,
    /// 记录所属数据源 canonical 名(如 "CCS")，用于实时 Tab 行首数据源标记；
    /// 动态供应商经 provider→数据源映射归并
    pub db_type: String,
    pub created_at: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_creation_tokens: i64,
    pub latency_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub time_to_first_token: Option<i64>,
    pub input_cost: f64,
    pub output_cost: f64,
    pub cache_read_cost: f64,
    pub cache_creation_cost: f64,
    pub total_cost: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_tier_threshold: Option<i64>,
}

/// 实时请求列表响应：去重后记录 + 本轮被端侧吸收的网关行 request_id。
/// `absorbed` 供前端移除早前轮次已显示的残留行（两源扫描轮错峰时，
/// 网关行会先于端侧行被单独放出一轮，之后才在配对窗口内被端侧吸收）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RealtimeLogsPage {
    pub logs: Vec<RealtimeRequestLog>,
    pub absorbed: Vec<String>,
}

// ========== 会话分析 ==========

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionBreakdown {
    pub session_id: String,
    pub requests: i64,
    pub max_context_width: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read: i64,
    pub cache_creation: i64,
    pub first_at: i64,
    pub last_at: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionModelToken {
    pub session_id: String,
    pub model: String,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read: i64,
    pub cache_creation: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionRequestToken {
    pub session_id: String,
    pub model: String,
    pub provider_id: String,
    pub created_at: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read: i64,
    pub cache_creation: i64,
}

// ========== 定价相关 ==========

/// 日内峰时窗口（当天分钟数，半开区间 [start, end)）
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct DailyWindow {
    pub start_minute: i64,
    pub end_minute: i64,
}

/// 扁平峰时价：挂在价格节点上，不再嵌套 contextTiers
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DailySlot {
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub windows: Vec<DailyWindow>,
    /// ISO 周几（1=周一..7=周日）限定生效日；None/空 = 每天生效
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub days_of_week: Option<Vec<u8>>,
    pub input_cost_per_million: f64,
    pub output_cost_per_million: f64,
    pub cache_read_cost_per_million: f64,
    pub cache_creation_cost_per_million: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextTier {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<i64>,
    pub threshold: i64,
    pub input_cost_per_million: f64,
    pub output_cost_per_million: f64,
    pub cache_read_cost_per_million: f64,
    pub cache_creation_cost_per_million: f64,
    #[serde(default)]
    pub daily_slots: Vec<DailySlot>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MergedPricing {
    pub model_id: String,
    pub input_cost_per_million: f64,
    pub output_cost_per_million: f64,
    pub cache_read_cost_per_million: f64,
    pub cache_creation_cost_per_million: f64,
    pub is_override: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PricingOverride {
    pub model_id: String,
    pub input_cost_per_million: f64,
    pub output_cost_per_million: f64,
    pub cache_read_cost_per_million: f64,
    pub cache_creation_cost_per_million: f64,
    pub updated_at: i64,
    #[serde(default)]
    pub context_tiers: Vec<ContextTier>,
    #[serde(default)]
    pub daily_slots: Vec<DailySlot>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TimePricingRule {
    pub id: i64,
    pub model_id: String,
    pub start_time: i64,
    pub end_time: i64,
    pub input_cost_per_million: f64,
    pub output_cost_per_million: f64,
    pub cache_read_cost_per_million: f64,
    pub cache_creation_cost_per_million: f64,
    pub label: String,
    #[serde(default)]
    pub context_tiers: Vec<ContextTier>,
    #[serde(default)]
    pub daily_slots: Vec<DailySlot>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PricingData {
    pub model_id: String,
    pub input_cost_per_million: f64,
    pub output_cost_per_million: f64,
    pub cache_read_cost_per_million: f64,
    pub cache_creation_cost_per_million: f64,
    pub is_override: bool,
    pub has_time_pricing: bool,
    pub time_rules: Vec<TimePricingRule>,
    pub is_used: bool,
    #[serde(default)]
    pub context_tiers: Vec<ContextTier>,
    #[serde(default)]
    pub cloud_time_rules: Vec<CloudPricingTimeRule>,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub alias_patterns: Vec<String>,
    #[serde(default)]
    pub user_aliases: Vec<String>,
    #[serde(default)]
    pub no_cache_support: bool,
    #[serde(default)]
    pub family: String,
    #[serde(default)]
    pub daily_slots: Vec<DailySlot>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompareBucket {
    pub threshold: i64,
    pub representative_epoch: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read: i64,
    pub cache_creation: i64,
    /// -1 = 谷价/无峰谷；>=0 = 命中的 dailySlot 下标
    #[serde(default = "default_compare_slot_key")]
    pub slot_key: i64,
}

fn default_compare_slot_key() -> i64 {
    -1
}

// ========== 预计算结果 ==========

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrecomputedResult {
    pub model_costs: std::collections::HashMap<String, f64>,
    pub model_cost_breakdown: std::collections::HashMap<String, Vec<f64>>,
    pub provider_costs: std::collections::HashMap<String, f64>,
    pub day_cost_map: std::collections::HashMap<String, f64>,
    pub day_requests_map: std::collections::HashMap<String, i64>,
    pub day_input_tokens: std::collections::HashMap<String, i64>,
    pub day_output_tokens: std::collections::HashMap<String, i64>,
    pub day_cache_read: std::collections::HashMap<String, i64>,
    pub day_cache_creation: std::collections::HashMap<String, i64>,
    pub day_latency_sum: std::collections::HashMap<String, f64>,
    pub day_latency_count: std::collections::HashMap<String, i64>,
    pub daily_by_model: std::collections::HashMap<String, Vec<DailyTrendRow>>,
    #[serde(skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub model_context_tier_costs: std::collections::HashMap<String, Vec<ContextTierCost>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub unpriced_models: Vec<String>,
    #[serde(skip_serializing_if = "std::collections::HashMap::is_empty")]
    pub model_compare_buckets: std::collections::HashMap<String, Vec<CompareBucket>>,
}

// ========== 组合查询结果 ==========

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PrecomputeQueryResult {
    pub summary: SummaryData,
    pub model_breakdown: Vec<ModelBreakdown>,
    pub provider_breakdown: Vec<ProviderBreakdown>,
    pub precomputed: PrecomputedResult,
}

// ========== 会话费用数据 ==========

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextTierCost {
    pub threshold: i64,
    pub cost: f64,
    pub tokens: i64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionModelCostEntry {
    pub session_id: String,
    pub model: String,
    pub cost: f64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_creation_tokens: i64,
    pub input_cost: f64,
    pub output_cost: f64,
    pub cache_read_cost: f64,
    pub cache_creation_cost: f64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub context_tier_costs: Vec<ContextTierCost>,
}

// ========== 刷新检测结果 ==========

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RefreshResult {
    pub has_new: bool,
    pub record_count: Option<i64>,
}

// ========== 云端定价 ==========

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudPricingTimeRule {
    #[serde(default)]
    pub model_id: String,
    pub label: String,
    pub start_time: i64,
    pub end_time: i64,
    pub input_cost_per_million: f64,
    pub output_cost_per_million: f64,
    pub cache_read_cost_per_million: f64,
    pub cache_creation_cost_per_million: f64,
    #[serde(default)]
    pub context_tiers: Vec<ContextTier>,
    #[serde(default)]
    pub daily_slots: Vec<DailySlot>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PricingFamily {
    pub id: String,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudPricingModel {
    pub model_id: String,
    pub input_cost_per_million: f64,
    pub output_cost_per_million: f64,
    pub cache_read_cost_per_million: f64,
    pub cache_creation_cost_per_million: f64,
    #[serde(default)]
    pub context_tiers: Vec<ContextTier>,
    #[serde(default)]
    pub time_rules: Vec<CloudPricingTimeRule>,
    #[serde(default)]
    pub aliases: Vec<String>,
    #[serde(default)]
    pub alias_patterns: Vec<String>,
    #[serde(default)]
    pub no_cache_support: bool,
    #[serde(default)]
    pub family: String,
    #[serde(default)]
    pub daily_slots: Vec<DailySlot>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudPricingData {
    pub version: i64,
    pub updated_at: i64,
    pub currency: String,
    #[serde(default)]
    pub families: Vec<PricingFamily>,
    pub models: Vec<CloudPricingModel>,
}

// ========== 筛选选项 ==========

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FilterOptions {
    pub providers: Vec<Provider>,
    pub models: Vec<String>,
    pub date_range: DateRange,
}

// ========== 数据源信息 ==========

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceInfo {
    pub id: String,
    pub path: String,
    pub db_type: String,
    pub record_count: i64,
    pub enabled: bool,
    pub capabilities: crate::services::data_source::SourceCapabilities,
}

// ========== 新版会话分析契约（v19） ==========

/// 应用库 `sessions` 表的结构化元数据行
#[derive(Debug, Clone, Default)]
pub struct SessionMetaRow {
    pub session_id: String,
    pub db_type: String,
    pub client_type: String,
    pub project_dir: String,
    pub project_kind: String,
    pub title: String,
    pub parent_session_id: String,
    pub agent_name: String,
    pub updated_at: i64,
}

/// 会话页独立查询参数（不依赖主页 FilterBar 的 provider/model 筛选）
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionQueryParams {
    pub from_epoch: Option<i64>,
    pub to_epoch: Option<i64>,
    pub tz_offset: Option<i64>,
    /// 按规范客户端标识过滤（如 ["claude", "opencode", "dsh"]）；None/空 = 不过滤
    #[serde(default)]
    pub client_types: Option<Vec<String>>,
    /// 搜索关键词（匹配标题 / 项目名 / session_id，大小写不敏感）
    #[serde(default)]
    pub search: Option<String>,
    /// 排序维度："last_active" | "cost" | "tokens" | "requests"
    #[serde(default)]
    pub sort_by: Option<String>,
    /// 沿用设置页的 CCS 会话同步过滤口径
    #[serde(default)]
    pub ccs_filter_session_apps: Option<Vec<String>>,
}

/// 会话列表分页参数（扁平会话流与分组二级列表共用）
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionListParams {
    #[serde(flatten)]
    pub query: SessionQueryParams,
    /// 指定分组键时仅返回该分组内会话；None/空 = 全部会话流
    #[serde(default)]
    pub group_key: Option<String>,
    /// 1-based 页码，默认 1
    #[serde(default)]
    pub page: Option<usize>,
    /// 每页条数，默认 50，上限 200
    #[serde(default)]
    pub page_size: Option<usize>,
}

/// 当前筛选条件下的汇总指标
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionOverviewStats {
    pub session_count: i64,
    pub group_count: i64,
    pub total_cost: f64,
    pub total_tokens: i64,
    pub total_requests: i64,
}

/// 分组卡片（一级视图）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionGroupCard {
    /// 稳定分组键：如 "local:/path/to/repo" / "workspace:Proma:ws" / "source:Antigravity" / "unassigned"
    pub group_key: String,
    /// "local_path" | "workspace" | "source" | "unassigned"
    pub group_kind: String,
    pub display_name: String,
    /// 真实本地路径（仅 local_path 有值，其他为空串）
    pub project_dir: String,
    /// 逻辑工作区名或来源说明（副标题展示用）
    pub subtitle: String,
    /// 该分组下出现过的客户端类型列表（去重有序）
    pub client_types: Vec<String>,
    pub session_count: i64,
    pub total_cost: f64,
    pub total_tokens: i64,
    pub total_requests: i64,
    pub first_at: i64,
    pub last_at: i64,
    /// 仅真实本地路径为 true，控制是否展示「打开终端」入口
    pub can_open_terminal: bool,
}

/// `query_session_groups` 响应
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionGroupsResponse {
    pub summary: SessionOverviewStats,
    /// 当前时间窗内出现过的全部客户端类型（供顶部筛选下拉使用，不受 client_types 自身筛选影响）
    pub available_clients: Vec<String>,
    pub groups: Vec<SessionGroupCard>,
}

/// 会话列表轻量摘要行（分组二级页与扁平会话流共用）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionSummaryItem {
    pub session_id: String,
    pub db_type: String,
    pub client_type: String,
    pub title: String,
    pub project_dir: String,
    /// "local_path" | "workspace" | "none"
    pub project_kind: String,
    pub group_key: String,
    pub group_name: String,
    pub request_count: i64,
    pub total_tokens: i64,
    pub total_cost: f64,
    pub start_time: i64,
    pub end_time: i64,
    pub duration_sec: i64,
    /// 由后端显式白名单注册表决定（claude / opencode / codex / grokbuild）
    pub can_resume: bool,
    /// 归并到该父会话下的子代理会话数（无子代理为 0）
    pub subagent_count: i64,
}

/// `query_session_list` 响应
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionListResponse {
    pub summary: SessionOverviewStats,
    pub available_clients: Vec<String>,
    pub total: usize,
    pub page: usize,
    pub page_size: usize,
    pub items: Vec<SessionSummaryItem>,
}

/// 归并到父会话下的单个子代理摘要（用于展开详情透视）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubagentSummary {
    pub session_id: String,
    pub agent_name: String,
    pub request_count: i64,
    pub total_tokens: i64,
    pub total_cost: f64,
    pub start_time: i64,
    pub end_time: i64,
}

/// `query_session_detail` 响应（点击展开某条会话时懒加载）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionExpandedDetail {
    pub session_id: String,
    pub max_context_width: i64,
    pub cache_hit_rate: f64,
    pub timestamps: Vec<i64>,
    pub model_breakdown: Vec<SessionModelCostEntry>,
    #[serde(default)]
    pub subagents: Vec<SubagentSummary>,
}
