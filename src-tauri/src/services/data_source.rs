use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use rusqlite::{Connection, OpenFlags};
use std::path::Path;

use crate::models::*;

/// 流式去重管道单条原始记录:
/// (session_id, model, provider_id, created_at, input_tokens, output_tokens,
///  cache_read, cache_creation, latency_ms, time_to_first_token, is_codex,
///  request_id)
/// 末尾 `request_id` 为记录在应用库 `session_request_logs` 的主键（空串 = 无），
/// 供去重键匹配（强键）与前端实时指纹判重使用；不改变既有列位语义。
pub type StreamingRecord = (String, String, String, i64, i64, i64, i64, i64, i64, i64, bool, String);

static SOURCE_ID_COUNTER: AtomicU64 = AtomicU64::new(1);

/// 会话粒度声明：决定数据源是否进入会话分析模块。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionGranularity {
    /// 真实端侧或子客户端会话，进入会话分析模块
    Real,
    /// 纯网关或按日聚合（Cursor / AIProxy / Magpie），不进入会话分析模块
    None,
}

/// 项目归属形态：决定一级分组类型，以及是否允许打开本地终端/复制磁盘路径。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectKind {
    /// 真实本地磁盘路径，可跨工具聚合、可打开终端与复制路径
    LocalPath,
    /// 逻辑工作区名（Proma），仅用于分组展示，绝不触发终端打开
    Workspace,
    /// 无项目归属（Antigravity / ZCode / MiniMax 等），按源独立成组
    None,
}

impl ProjectKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            ProjectKind::LocalPath => "local_path",
            ProjectKind::Workspace => "workspace",
            ProjectKind::None => "none",
        }
    }

    pub fn from_str(s: &str) -> Self {
        match s {
            "local_path" => ProjectKind::LocalPath,
            "workspace" => ProjectKind::Workspace,
            _ => ProjectKind::None,
        }
    }
}

/// 数据源能力声明：每个数据源显式标记正交能力，
/// 管道与前端据此分流，取代粗粒度单一开关与字符串特判。
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceCapabilities {
    /// 会话粒度：决定是否进入会话分析视图
    pub session_granularity: SessionGranularity,
    /// 项目归属形态：决定分组区域与终端能力
    pub project_kind: ProjectKind,
    /// 单条会话缺少项目目录时是否按数据源独立成应用分组卡（而非归入「未归属项目」）。
    /// `ProjectKind::None` 的源天然按源分组；`LocalPath` 源允许合法无目录场景（如 Antigravity 全局对话、DSH 无 cwd 记录）时显式开启。
    pub fallback_group_by_source: bool,
    /// 扫描入库 pricing.db 并支持增量（mtime + 行 offset）
    pub incremental_scan: bool,
}

impl SourceCapabilities {
    pub fn supports_sessions(&self) -> bool {
        self.session_granularity == SessionGranularity::Real
    }
}

impl Default for SourceCapabilities {
    fn default() -> Self {
        Self {
            session_granularity: SessionGranularity::None,
            project_kind: ProjectKind::None,
            fallback_group_by_source: false,
            incremental_scan: false,
        }
    }
}

pub trait DataSource: Send + Sync {
    fn open(&mut self, path: &str) -> Result<(), String>;
    fn close(&mut self);
    fn is_open(&self) -> bool;

    fn get_record_count(&self) -> Result<i64, String>;
    fn get_latest_timestamp(&self) -> Option<i64>;
    fn get_providers(&self) -> Result<Vec<Provider>, String>;
    fn get_models(&self) -> Result<Vec<String>, String>;
    fn get_date_range(&self) -> Result<DateRange, String>;

    fn get_summary(&self, params: &FilterParams) -> Result<SummaryData, String>;
    fn get_model_breakdown(&self, params: &FilterParams) -> Result<Vec<ModelBreakdown>, String>;
    fn get_provider_breakdown(&self, params: &FilterParams) -> Result<Vec<ProviderBreakdown>, String>;
    fn get_combined_breakdown(&self, params: &FilterParams) -> Result<Vec<CombinedBreakdownRow>, String>;
    fn get_provider_model_tokens(&self, params: &FilterParams) -> Result<Vec<ProviderModelToken>, String>;
    fn get_daily_trend(&self, params: &FilterParams) -> Result<Vec<DailyTrendRow>, String>;
    fn get_hourly_trend(&self, params: &FilterParams) -> Result<Vec<DailyTrendRow>, String>;
    fn get_session_breakdown(&self, params: &FilterParams) -> Result<Vec<SessionBreakdown>, String>;
    fn get_session_max_context_widths(&self, ids: &[String]) -> Result<HashMap<String, i64>, String>;
    fn get_session_model_tokens(&self, params: &FilterParams) -> Result<Vec<SessionModelToken>, String>;
    fn get_session_request_tokens(&self, params: &FilterParams) -> Result<Vec<SessionRequestToken>, String>;
    fn get_session_request_tokens_for_ids(&self, params: &FilterParams, session_ids: &[String]) -> Result<Vec<SessionRequestToken>, String>;
    fn get_session_model_tokens_for_ids(&self, params: &FilterParams, session_ids: &[String]) -> Result<Vec<SessionModelToken>, String>;
    fn get_session_timestamps(&self, ids: &[String]) -> Result<HashMap<String, Vec<i64>>, String>;
    fn get_model_context_tier_buckets(&self, params: &FilterParams, thresholds: &[i64]) -> Result<Vec<ModelContextTierBucket>, String>;
    fn get_minute_level_token_trend(&self) -> Result<Vec<RealtimeBucket>, String>;
    fn get_recent_request_logs_raw(&self, since: Option<i64>) -> Result<Vec<StreamingRecord>, String>;

    /// 按 FilterParams 过滤查询原始请求记录，返回 RawRecord。
    /// 这是去重管道的入口：所有聚合查询应从这里取数据。
    fn get_filtered_records(&self, params: &FilterParams) -> Result<Vec<RawRecord>, String>;

    /// 流式查询请求记录。逐行通过 callback 发射，避免一次性加载全部数据到内存。
    /// 默认实现委托给 `get_recent_request_logs_raw`。
    /// Tuple 结构见 `StreamingRecord` 类型文档（末列为应用库 request_id 主键，
    /// 空串表示无；末前位 `is_codex` 标记该记录是否来自 OpenAI Codex 协议）。
    ///
    /// # 增量游标契约（since 语义）
    ///
    /// `since` 为秒级游标；各实现必须返回 **created_at >= since** 的记录，且过滤
    /// 精度必须与返回的 created_at 精度一致（毫秒存库的源须在过滤侧同样截断到秒，
    /// 否则已见记录会因毫秒尾数反复满足条件，导致实时页每轮轮询重复追加）。
    /// `>=` 会重复返回游标秒内已见记录：同秒后到的记录因此不被漏掉，重复部分由
    /// 前端增量合并去重（useRealtimePolling 的 seen 指纹集）兜底。`None` 时无游标，
    /// 返回最近 SESSION_TOP_N 条。
    fn stream_records(
        &self,
        since: Option<i64>,
        on_record: &mut dyn FnMut(StreamingRecord),
    ) -> Result<(), String> {
        for record in self.get_recent_request_logs_raw(since)? {
            on_record(record);
        }
        Ok(())
    }

    /// 数据源能力声明（默认全不支持，各服务按实际覆盖）
    fn capabilities(&self) -> SourceCapabilities {
        SourceCapabilities::default()
    }

    /// 会话查询前按需同步该数据源的外部元数据（标题 / 项目路径 / 父子代理关系）到 `pricing.db::sessions`。
    /// 实现方必须自带 mtime / content stamp 缓存，确保未变更时零 I/O 开销；默认空操作。
    fn sync_session_metadata(&self, _app_db: &crate::services::app_db::AppDbService) {}

    /// 设置 CCS 会话日志同步记录过滤（app_type 列表）；None/空 = 不过滤。
    /// 仅 CCS（ExternalDb）消费，其余数据源默认忽略。
    fn set_ccs_filter_apps(&mut self, _apps: Option<&[String]>) {}

    /// 数据源提供的标题来源标签，用于 UI 展示。
    /// CC-Switch 返回 None（标题由 JSONL 或其他 provider 解析），OpenCode 返回 "opencode"。
    fn title_source_tag(&self) -> Option<&'static str> { None }

    /// 从数据源获取会话标题和项目名。默认不提供。
    /// 返回 HashMap<session_id, (title, project_name)>
    fn get_session_titles_from_provider(
        &self,
        _session_ids: &[String],
    ) -> Option<Result<HashMap<String, (String, String)>, String>> {
        None
    }

    /// Cursor 本机归因 token 统计；非 Cursor 源返回 None。
    fn get_cursor_attribution_stats(
        &self,
    ) -> Option<crate::services::cursor_attribution::AttributionTokenStats> {
        None
    }

    /// 刷新 Cursor 本机 Hook 事件缓存。
    fn refresh_cursor_local_events(&mut self) {}

    /// 本数据源内容文件的最新 mtime（上次 open 时记录），用于跳过无变化的重复 open。
    /// 文件型源（Cursor CSV / Proma 目录）返回 Some；SQL 型源返回 None（实时读取，无需重开）。
    fn content_mtime(&self) -> Option<std::time::SystemTime> {
        None
    }

    /// Cursor CSV 分页预览；非 Cursor 源返回 None。
    fn get_cursor_csv_preview(
        &self,
        _page: usize,
        _page_size: usize,
        _filtered_only: bool,
        _model_filter: Option<&str>,
    ) -> Option<crate::services::cursor_attribution::CursorCsvPreviewPage> {
        None
    }

    /// 设置 / 更新行级归因改判；非 Cursor 源返回 Err。
    fn set_cursor_attribution_override(
        &mut self,
        _row_key: &str,
        _action: crate::services::cursor_attribution::OverrideAction,
        _created_at: i64,
        _model: &str,
    ) -> Result<(), String> {
        Err("当前数据源不支持归因改判".to_string())
    }

    /// 取消行级归因改判；非 Cursor 源返回 Err。
    fn clear_cursor_attribution_override(&mut self, _row_key: &str) -> Result<(), String> {
        Err("当前数据源不支持归因改判".to_string())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DbType {
    ExternalDb,
    OpenCode,
    AiProxy,
    Cursor,
    ZCode,
    Proma,
    Dsh,
    Minimax,
    Antigravity,
    Kimi,
    Pi,
    Magpie,
}

impl DbType {
    /// 数据源规范名（canonical name）：CCS / OpenCode / AIProxy / Cursor /
    /// ZCode / Proma / DSH / MiniMax / Antigravity / Kimi / PI / Magpie。该名称同时用作：
    /// - 持久化 last_db_paths 的 db_type
    /// - 固定型数据源的 provider_id / provider_name
    /// - session_request_logs 入库的 source 列值
    pub fn label(&self) -> &'static str {
        match self {
            DbType::ExternalDb => "CCS",
            DbType::OpenCode => "OpenCode",
            DbType::AiProxy => "AIProxy",
            DbType::Cursor => "Cursor",
            DbType::ZCode => "ZCode",
            DbType::Proma => "Proma",
            DbType::Dsh => "DSH",
            DbType::Minimax => "MiniMax",
            DbType::Antigravity => "Antigravity",
            DbType::Kimi => "Kimi",
            DbType::Pi => "PI",
            DbType::Magpie => "Magpie",
        }
    }

    /// 由 label 反查类型（前端明确指定时使用，不依赖表名探测）。
    /// 兼容历史持久化值："CC-Switch" 与 "AI-Proxy"。
    pub fn from_label(label: &str) -> Option<DbType> {
        match label {
            "CCS" | "CC-Switch" => Some(DbType::ExternalDb),
            "OpenCode" => Some(DbType::OpenCode),
            "AIProxy" | "AI-Proxy" => Some(DbType::AiProxy),
            "Cursor" => Some(DbType::Cursor),
            "ZCode" => Some(DbType::ZCode),
            "Proma" => Some(DbType::Proma),
            "DSH" => Some(DbType::Dsh),
            "MiniMax" => Some(DbType::Minimax),
            "Antigravity" => Some(DbType::Antigravity),
            "Kimi" => Some(DbType::Kimi),
            "PI" => Some(DbType::Pi),
            "Magpie" => Some(DbType::Magpie),
            _ => None,
        }
    }
}

/// 上下文档位计价用的上下文宽度。
///
/// Cursor 把一段时间内的 token 聚成一条记录，`input + cache_read` 不是单次请求的上下文，
/// 不能用来命中上下文档位（例如 Grok 4.7 的 256K 档会被误判，费用虚高）。
/// 此类记录宽度记 0，只走基础价；峰谷时间规则仍按基础价节点生效。
pub fn pricing_context_width(db_type: &str, provider_id: &str, input_tokens: i64, cache_read: i64) -> i64 {
    if db_type == DbType::Cursor.label() || provider_id == DbType::Cursor.label() {
        0
    } else {
        input_tokens + cache_read
    }
}

/// last_db_paths 持久化条目：路径 + 类型一起保存，重启后不再靠表名探测
#[derive(serde::Serialize, serde::Deserialize)]
pub struct PersistedSource {
    pub path: String,
    pub db_type: String,
}

pub struct SourceEntry {
    pub id: String,
    pub path: String,
    pub db_type: DbType,
    pub source: Box<dyn DataSource>,
    pub enabled: bool,
}

impl SourceEntry {
    pub fn to_info(&self) -> SourceInfo {
        SourceInfo {
            id: self.id.clone(),
            path: self.path.clone(),
            db_type: self.db_type.label().to_string(),
            record_count: self.source.get_record_count().unwrap_or(0),
            enabled: self.enabled,
            capabilities: self.source.capabilities(),
        }
    }
}

pub fn detect_db_type(path: &str) -> Result<DbType, String> {
    let conn = Connection::open_with_flags(
        Path::new(path),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .map_err(|e| format!("无法打开数据库: {}", e))?;

    let has_proxy_logs: bool = conn
        .query_row(
            "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type='table' AND name='proxy_request_logs'",
            [],
            |row| row.get(0),
        )
        .unwrap_or(false);

    if has_proxy_logs {
        return Ok(DbType::ExternalDb);
    }

    let has_model_usage: bool = conn
        .query_row(
            "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type='table' AND name='model_usage'",
            [],
            |row| row.get(0),
        )
        .unwrap_or(false);
    let has_turn_usage: bool = conn
        .query_row(
            "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type='table' AND name='turn_usage'",
            [],
            |row| row.get(0),
        )
        .unwrap_or(false);

    // ZCode 特有问题组合（model_usage + turn_usage），优先于 message（ZCode 也含 message 表）
    if has_model_usage && has_turn_usage {
        return Ok(DbType::ZCode);
    }

    let has_message: bool = conn
        .query_row(
            "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type='table' AND name='message'",
            [],
            |row| row.get(0),
        )
        .unwrap_or(false);

    if has_message {
        return Ok(DbType::OpenCode);
    }

    let has_token_stats: bool = conn
        .query_row(
            "SELECT COUNT(*) > 0 FROM sqlite_master WHERE type='table' AND name='token_stats'",
            [],
            |row| row.get(0),
        )
        .unwrap_or(false);

    if has_token_stats {
        return Ok(DbType::AiProxy);
    }

    Err("无法识别数据库类型".to_string())
}

pub fn create_source_entry(path: &str) -> Result<SourceEntry, String> {
    create_source_entry_with_type(path, None)
}

/// 创建数据源条目。
/// `explicit_type` 为 Some 时使用前端明确指定的类型（不依赖表名探测）；
/// None 时回退到 `detect_db_type` 表名探测（老格式 last_db_paths 一次性迁移兜底）。
pub fn create_source_entry_with_type(path: &str, explicit_type: Option<&DbType>) -> Result<SourceEntry, String> {
    let path_obj = Path::new(path);
    if path_obj.is_dir() && super::cursor_csv::detect_cursor_cache(path) {
        let id = SOURCE_ID_COUNTER.fetch_add(1, Ordering::Relaxed).to_string();
        let mut source = Box::new(super::cursor_csv::CursorCsvService::new()) as Box<dyn DataSource>;
        source.open(path)?;
        return Ok(SourceEntry {
            id,
            path: path.to_string(),
            db_type: DbType::Cursor,
            source,
            enabled: true,
        });
    }

    let db_type = match explicit_type {
        Some(t) => t.clone(),
        None => detect_db_type(path)?,
    };
    let id = SOURCE_ID_COUNTER.fetch_add(1, Ordering::Relaxed).to_string();
    let mut source = match &db_type {
        DbType::ExternalDb => Box::new(super::external_db::ExternalDbService::new()) as Box<dyn DataSource>,
        DbType::OpenCode => Box::new(super::opencode_db::OpenCodeDbService::new()) as Box<dyn DataSource>,
        DbType::AiProxy => Box::new(super::ai_proxy_db::AiProxyDbService::new()) as Box<dyn DataSource>,
        DbType::ZCode => {
            // 查询走应用库(扫描入库);传入路径可能是源 sqlite,这里改打开 pricing.db
            let query_path = crate::utils::get_app_db_path()?;
            let query_str = query_path.to_string_lossy().to_string();
            let mut source = Box::new(super::zcode_db::ZCodeDbService::new()) as Box<dyn DataSource>;
            source.open(&query_str)?;
            return Ok(SourceEntry {
                id,
                path: query_str,
                db_type,
                source,
                enabled: true,
            });
        }
        DbType::Cursor => return Err("Cursor 数据源需使用缓存目录路径".to_string()),
        // Proma 与 DSH/MiniMax/Antigravity 同为扫描入库模式，读取路径为应用库 pricing.db
        DbType::Proma => Box::new(super::proma_db::PromaDbService::new()) as Box<dyn DataSource>,
        DbType::Dsh => Box::new(super::dsh_db::DshDbService::new()) as Box<dyn DataSource>,
        DbType::Minimax => Box::new(super::minimax_db::MinimaxDbService::new()) as Box<dyn DataSource>,
        DbType::Antigravity => {
            Box::new(super::antigravity_db::AntigravityDbService::new()) as Box<dyn DataSource>
        }
        DbType::Kimi => Box::new(super::kimi_db::KimiDbService::new()) as Box<dyn DataSource>,
        DbType::Pi => Box::new(super::pi_db::PiDbService::new()) as Box<dyn DataSource>,
        DbType::Magpie => {
            // Magpie 与 PI/Kimi 同为扫描入库模式，读取路径为应用库 pricing.db
            Box::new(super::magpie_db::MagpieDbService::new()) as Box<dyn DataSource>
        }
    };
    source.open(path)?;
    Ok(SourceEntry { id, path: path.to_string(), db_type, source, enabled: true })
}

// ========== 合并函数（供 realtime 等仍用 per-source SQL 聚合的查询使用）==========

pub fn merge_realtime_buckets(results: Vec<Vec<RealtimeBucket>>) -> Vec<RealtimeBucket> {
    let mut map: HashMap<i64, RealtimeBucket> = HashMap::new();
    for list in results {
        for b in list {
            map.entry(b.bucket)
                .and_modify(|e| {
                    e.requests += b.requests;
                    e.input_tokens += b.input_tokens;
                    e.output_tokens += b.output_tokens;
                    e.cache_read += b.cache_read;
                    e.cache_creation += b.cache_creation;
                })
                .or_insert(b);
        }
    }
    let mut v: Vec<_> = map.into_values().collect();
    v.sort_by_key(|b| b.bucket);
    v
}

pub fn union_models(results: Vec<Vec<String>>) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for list in results {
        for m in list {
            if seen.insert(m.clone()) {
                out.push(m);
            }
        }
    }
    out.sort();
    out
}

/// 合并各数据源的日期范围。
///
/// 无记录的数据源会返回 `(0, 0)`（扫描型源刚被清空、Cursor 新账号 CSV 尚未同步等），
/// 这类 `0` 不参与下界比较：否则全局 min 会被拉成 0，前端据此判定「没有可查询的日期范围」
/// 并把数据源/模型选项一并丢弃。
pub fn merge_date_range(ranges: Vec<DateRange>) -> DateRange {
    if ranges.is_empty() {
        return DateRange { min: 0, max: 0 };
    }
    DateRange {
        min: ranges.iter().map(|r| r.min).filter(|m| *m > 0).min().unwrap_or(0),
        max: ranges.iter().map(|r| r.max).max().unwrap_or(0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_date_range_ignores_sources_without_records() {
        let merged = merge_date_range(vec![
            DateRange { min: 0, max: 0 }, // 已启用但暂无记录的数据源
            DateRange { min: 1000, max: 2000 },
            DateRange { min: 500, max: 1500 },
        ]);
        assert_eq!(merged.min, 500);
        assert_eq!(merged.max, 2000);
    }

    #[test]
    fn merge_date_range_all_sources_empty_stays_zero() {
        let merged = merge_date_range(vec![
            DateRange { min: 0, max: 0 },
            DateRange { min: 0, max: 0 },
        ]);
        assert_eq!(merged.min, 0);
        assert_eq!(merged.max, 0);
    }

    #[test]
    fn merge_date_range_empty_input_stays_zero() {
        let merged = merge_date_range(Vec::new());
        assert_eq!(merged.min, 0);
        assert_eq!(merged.max, 0);
    }
}
