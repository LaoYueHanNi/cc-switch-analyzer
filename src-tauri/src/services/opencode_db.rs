use rusqlite::{Connection, OpenFlags};
use std::collections::{BTreeSet, HashMap};
use std::path::Path;
use std::sync::Mutex;

use crate::models::*;
use crate::services::dsh_scanner::metadata_modified_nanos;
use crate::utils::*;

// OpenCode SQLite 数据库服务（只读）
pub struct OpenCodeDbService {
    db: Option<Mutex<Connection>>,
    db_path: String,
    /// 源库未变时跳过 message 表全量扫描的结果缓存（见 FilteredRecordsCache）
    filtered_cache: Mutex<Option<FilteredRecordsCache>>,
    /// 源库未变时复用单趟聚合的元数据缓存（计数、模型、供应商、日期范围）
    metadata_cache: Mutex<Option<OpenCodeMetadataCache>>,
}

#[derive(Clone)]
struct OpenCodeMetadataCache {
    stamp: ContentStamp,
    record_count: i64,
    min_ts: i64,
    max_ts: Option<i64>,
    models: Vec<String>,
    providers: Vec<Provider>,
}

/// 源库内容戳：主库与 WAL 文件的 (mtime, size) 合并，任一变化即视为内容变化。
/// 外部库只读不能加索引，message 表过滤查询必然全表 json_extract 扫描，
/// stat 两个文件仅微秒级，用它作为「可以复用上次结果」的判据。
#[derive(Debug, Clone, Copy, PartialEq)]
struct ContentStamp {
    main_mtime: i64,
    main_size: u64,
    wal_mtime: i64,
    wal_size: u64,
}

fn content_stamp(db_path: &str) -> ContentStamp {
    let read = |p: &str| -> (i64, u64) {
        std::fs::metadata(p)
            .map(|m| (metadata_modified_nanos(&m), m.len()))
            .unwrap_or((0, 0))
    };
    let (main_mtime, main_size) = read(db_path);
    let (wal_mtime, wal_size) = read(&format!("{db_path}-wal"));
    ContentStamp {
        main_mtime,
        main_size,
        wal_mtime,
        wal_size,
    }
}

/// filtered_records 的结果缓存。today 轮询每秒调用，OpenCode message 表
/// 的 WHERE 含 json_extract 与 (time_created/1000) 表达式包裹，索引不可达。
/// 源库内容未变且查询区间可被缓存区间覆盖时直接复用上次结果。
struct FilteredRecordsCache {
    stamp: ContentStamp,
    /// build_where_clause 实际消费的参数键（ccs 过滤对 OpenCode 不生效，不入键）
    from_epoch: i64,
    provider_id: String,
    model_id: String,
    /// 缓存结果的查询上界。内容未变时数据集合固定，本次 to ≥ 缓存 to
    /// 则缓存结果即完整答案；to 缩小（历史窄区间）不得复用
    to_epoch: i64,
    records: Vec<RawRecord>,
}

/// 实时记录查询的公共列（表别名固定为 `m`）。
///
/// 第 9 列为耗时、第 10 列为首字、第 11 列为 `m.id`（作为 request_id）：
/// - 耗时 = `message.time.completed - message.time.created`（维持既有口径）
/// - 首字 = 首个带 `data.time.start` 的 part 时间 − `message.time.created`
/// - `m.id` 为 OpenCode message 表主键，充当源库行唯一键；OpenCode 库无
///   request_id 列，跨源去重强键与同源重复行判重以它稳定标识单条请求
///
/// 首字与耗时同以 `message.time.created` 为起点,保证实时页 A/B 两轨同源可比;
/// 无正文 part 时子查询为 NULL,COALESCE 回退到 `time.created` 自身使该列为 0;
/// 时钟偏差导致的负偏移在读取侧 clamp。
const REALTIME_COLUMNS: &str = "m.session_id,
           json_extract(m.data, '$.modelID'),
           json_extract(m.data, '$.providerID'),
           (m.time_created / 1000),
           CAST(json_extract(m.data, '$.tokens.input') AS INTEGER),
           CAST(json_extract(m.data, '$.tokens.output') AS INTEGER),
           CAST(COALESCE(json_extract(m.data, '$.tokens.cache.read'), 0) AS INTEGER),
           CAST(COALESCE(json_extract(m.data, '$.tokens.cache.write'), 0) AS INTEGER),
           (json_extract(m.data, '$.time.completed') - json_extract(m.data, '$.time.created')),
           COALESCE((SELECT MIN(json_extract(p.data, '$.time.start'))
                       FROM part p
                      WHERE p.message_id = m.id
                        AND json_extract(p.data, '$.time.start') IS NOT NULL),
                    json_extract(m.data, '$.time.created')) - json_extract(m.data, '$.time.created'),
           m.id";

/// 实时记录过滤条件:assistant 且任一计费维度 > 0(表别名固定为 `m`)。
const REALTIME_FILTER: &str = "json_extract(m.data, '$.role') = 'assistant'
              AND (CAST(json_extract(m.data, '$.tokens.input') AS INTEGER) > 0
                   OR CAST(json_extract(m.data, '$.tokens.output') AS INTEGER) > 0
                   OR CAST(COALESCE(json_extract(m.data, '$.tokens.cache.read'), 0) AS INTEGER) > 0
                   OR CAST(COALESCE(json_extract(m.data, '$.tokens.cache.write'), 0) AS INTEGER) > 0)";

impl OpenCodeDbService {
    pub fn new() -> Self {
        Self {
            db: None,
            db_path: String::new(),
            filtered_cache: Mutex::new(None),
            metadata_cache: Mutex::new(None),
        }
    }

    pub fn open(&mut self, file_path: &str) -> Result<(), String> {
        self.close();
        let conn = Connection::open_with_flags(
            Path::new(file_path),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .map_err(|e| {
            log::error!("[OpenCode DB] 打开数据库失败 (path={}): {}", file_path, e);
            "打开数据库失败，请检查文件路径".to_string()
        })?;
        self.db_path = file_path.to_string();
        self.db = Some(Mutex::new(conn));
        Ok(())
    }

    pub fn close(&mut self) {
        self.db = None;
        self.db_path = String::new();
        // 换库重开时不得携带旧库的缓存结果
        if let Ok(mut cache) = self.filtered_cache.get_mut() {
            *cache = None;
        }
        if let Ok(meta) = self.metadata_cache.get_mut() {
            *meta = None;
        }
    }

    pub fn is_open(&self) -> bool {
        self.db.is_some()
    }

    fn db(&self) -> Result<std::sync::MutexGuard<'_, Connection>, String> {
        self.db
            .as_ref()
            .ok_or_else(|| "数据库未打开".to_string())?
            .lock()
            .map_err(|e| format!("数据库锁失败: {}", e))
    }

    fn collect_rows<T, F: FnMut(&rusqlite::Row<'_>) -> rusqlite::Result<T>>(
        mut rows: rusqlite::MappedRows<'_, F>,
        context: &str,
    ) -> Result<Vec<T>, String> {
        let mut result = Vec::new();
        while let Some(item) = rows.next() {
            result.push(item.map_err(|e| format!("{}: {}", context, e))?);
        }
        Ok(result)
    }

    // ========== WHERE 子句构建 ==========

    fn map_trend_row(row: &rusqlite::Row) -> rusqlite::Result<DailyTrendRow> {
        Ok(DailyTrendRow {
            day: row.get::<_, Option<String>>(0)?.unwrap_or_default(),
            model: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
            requests: row.get(2)?,
            input_tokens: row.get::<_, Option<i64>>(3)?.unwrap_or(0),
            output_tokens: row.get::<_, Option<i64>>(4)?.unwrap_or(0),
            cache_read: row.get::<_, Option<i64>>(5)?.unwrap_or(0),
            cache_creation: row.get::<_, Option<i64>>(6)?.unwrap_or(0),
            avg_latency: row.get::<_, Option<f64>>(7)?.unwrap_or(0.0),
        })
    }

    fn tz_date_expr(params: &FilterParams) -> String {
        match params.tz_offset {
            Some(tz) if tz != 0 => {
                let sign = if tz > 0 { "+" } else { "" };
                format!("date(time_created / 1000, 'unixepoch', '{}{} hours')", sign, tz)
            }
            _ => "date(time_created / 1000, 'unixepoch')".to_string(),
        }
    }

    fn tz_hour_expr(params: &FilterParams) -> String {
        match params.tz_offset {
            Some(tz) if tz != 0 => {
                let sign = if tz > 0 { "+" } else { "" };
                format!("strftime('%H:00', time_created / 1000, 'unixepoch', '{}{} hours')", sign, tz)
            }
            _ => "strftime('%H:00', time_created / 1000, 'unixepoch')".to_string(),
        }
    }

    fn build_where_clause(
        params: &FilterParams,
    ) -> (String, Vec<Box<dyn rusqlite::types::ToSql>>) {
        let mut clauses: Vec<String> = vec![
            "json_extract(data, '$.role') = 'assistant'".to_string(),
            "(CAST(json_extract(data, '$.tokens.input') AS INTEGER) > 0 \
              OR CAST(json_extract(data, '$.tokens.output') AS INTEGER) > 0 \
              OR CAST(COALESCE(json_extract(data, '$.tokens.cache.read'), 0) AS INTEGER) > 0 \
              OR CAST(COALESCE(json_extract(data, '$.tokens.cache.write'), 0) AS INTEGER) > 0)"
                .to_string(),
        ];
        let mut binds: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();

        if let Some(from_epoch) = params.from_epoch {
            if from_epoch > 0 {
                clauses.push("(time_created / 1000) >= ?".to_string());
                binds.push(Box::new(from_epoch));
            }
        }
        if let Some(to_epoch) = params.to_epoch {
            if to_epoch > 0 {
                clauses.push("(time_created / 1000) < ?".to_string());
                binds.push(Box::new(to_epoch));
            }
        }
        if let Some(ref provider_id) = params.provider_id {
            if !provider_id.is_empty() {
                clauses.push("json_extract(data, '$.providerID') = ?".to_string());
                binds.push(Box::new(provider_id.clone()));
            }
        }
        if let Some(ref model_id) = params.model_id {
            if !model_id.is_empty() {
                clauses.push("json_extract(data, '$.modelID') = ?".to_string());
                binds.push(Box::new(model_id.clone()));
            }
        }

        (format!("WHERE {}", clauses.join(" AND ")), binds)
    }

    // ========== 基础查询（单趟元数据缓存）==========

    /// 单趟扫描 `message` 表收集记录数、时间范围、模型集与供应商集，按 `ContentStamp` 缓存。
    fn load_metadata_snapshot(&self) -> Result<OpenCodeMetadataCache, String> {
        let stamp = content_stamp(&self.db_path);
        {
            let cache = self
                .metadata_cache
                .lock()
                .map_err(|e| format!("元数据缓存锁失败: {}", e))?;
            if let Some(c) = cache.as_ref() {
                if c.stamp == stamp {
                    return Ok(c.clone());
                }
            }
        }

        let db = self.db()?;
        let mut stmt = db
            .prepare(
                "SELECT (time_created / 1000),
                        json_extract(data, '$.modelID'),
                        json_extract(data, '$.providerID')
                 FROM message
                 WHERE json_extract(data, '$.role') = 'assistant'",
            )
            .map_err(|e| format!("查询 OpenCode 元数据失败: {}", e))?;

        let mut rows = stmt
            .query([])
            .map_err(|e| format!("查询 OpenCode 元数据失败: {}", e))?;

        let mut record_count: i64 = 0;
        let mut min_ts: Option<i64> = None;
        let mut max_ts: Option<i64> = None;
        let mut model_set: BTreeSet<String> = BTreeSet::new();
        let mut provider_set: BTreeSet<String> = BTreeSet::new();

        while let Some(row) = rows
            .next()
            .map_err(|e| format!("读取 OpenCode 元数据失败: {}", e))?
        {
            record_count += 1;
            if let Some(ts) = row
                .get::<_, Option<i64>>(0)
                .map_err(|e| format!("读取时间戳失败: {}", e))?
            {
                min_ts = Some(min_ts.map_or(ts, |m| m.min(ts)));
                max_ts = Some(max_ts.map_or(ts, |m| m.max(ts)));
            }
            if let Some(model) = row
                .get::<_, Option<String>>(1)
                .map_err(|e| format!("读取模型失败: {}", e))?
            {
                model_set.insert(model);
            }
            if let Some(provider) = row
                .get::<_, Option<String>>(2)
                .map_err(|e| format!("读取供应商失败: {}", e))?
            {
                provider_set.insert(provider);
            }
        }

        let snapshot = OpenCodeMetadataCache {
            stamp,
            record_count,
            min_ts: min_ts.unwrap_or(0),
            max_ts,
            models: model_set.into_iter().collect(),
            providers: provider_set
                .into_iter()
                .map(|id| Provider {
                    name: id.clone(),
                    id,
                })
                .collect(),
        };

        let mut cache = self
            .metadata_cache
            .lock()
            .map_err(|e| format!("元数据缓存锁失败: {}", e))?;
        *cache = Some(snapshot.clone());
        Ok(snapshot)
    }

    pub fn get_record_count(&self) -> Result<i64, String> {
        Ok(self.load_metadata_snapshot()?.record_count)
    }

    fn get_latest_timestamp_internal(&self) -> Option<i64> {
        self.load_metadata_snapshot().ok().and_then(|s| s.max_ts)
    }

    pub fn get_latest_timestamp(&self) -> Option<i64> {
        self.get_latest_timestamp_internal()
    }

    pub fn get_providers(&self) -> Result<Vec<Provider>, String> {
        Ok(self.load_metadata_snapshot()?.providers)
    }

    pub fn get_models(&self) -> Result<Vec<String>, String> {
        Ok(self.load_metadata_snapshot()?.models)
    }

    pub fn get_date_range(&self) -> Result<DateRange, String> {
        let s = self.load_metadata_snapshot()?;
        Ok(DateRange {
            min: s.min_ts,
            max: s.max_ts.unwrap_or(0),
        })
    }

    // ========== 筛选查询 ==========

    pub fn get_summary(&self, params: &FilterParams) -> Result<SummaryData, String> {
        let db = self.db()?;
        let (where_sql, binds) = Self::build_where_clause(params);
        let sql = format!(
            "SELECT
                COUNT(*) AS total_requests,
                SUM(CASE WHEN json_extract(data, '$.finish') IS NOT NULL THEN 1 ELSE 0 END) AS success_count,
                SUM(CAST(json_extract(data, '$.tokens.input') AS INTEGER)) AS total_input,
                SUM(CAST(json_extract(data, '$.tokens.output') AS INTEGER)) AS total_output,
                SUM(CAST(COALESCE(json_extract(data, '$.tokens.cache.read'), 0) AS INTEGER)) AS total_cache_read,
                SUM(CAST(COALESCE(json_extract(data, '$.tokens.cache.write'), 0) AS INTEGER)) AS total_cache_creation,
                ROUND(AVG(json_extract(data, '$.time.completed') - json_extract(data, '$.time.created')), 0) AS avg_latency
             FROM message {}",
            where_sql
        );

        let mut stmt = db.prepare(&sql).map_err(|e| format!("查询汇总失败: {}", e))?;
        let refs: Vec<&dyn rusqlite::types::ToSql> = binds.iter().map(|b| b.as_ref()).collect();
        let row = stmt
            .query_row(refs.as_slice(), |row| {
                Ok(SummaryData {
                    total_requests: row.get::<_, Option<i64>>(0)?.unwrap_or(0),
                    success_count: row.get::<_, Option<i64>>(1)?.unwrap_or(0),
                    total_input: row.get::<_, Option<i64>>(2)?.unwrap_or(0),
                    total_output: row.get::<_, Option<i64>>(3)?.unwrap_or(0),
                    total_cache_read: row.get::<_, Option<i64>>(4)?.unwrap_or(0),
                    total_cache_creation: row.get::<_, Option<i64>>(5)?.unwrap_or(0),
                    avg_latency: row.get::<_, Option<f64>>(6)?.unwrap_or(0.0),
                })
            })
            .map_err(|e| format!("查询汇总失败: {}", e))?;
        Ok(row)
    }

    pub fn get_model_breakdown(&self, params: &FilterParams) -> Result<Vec<ModelBreakdown>, String> {
        let db = self.db()?;
        let (where_sql, binds) = Self::build_where_clause(params);
        let sql = format!(
            "SELECT
                json_extract(data, '$.modelID') AS model,
                COUNT(*) AS requests,
                SUM(CAST(json_extract(data, '$.tokens.input') AS INTEGER)) AS input_tokens,
                SUM(CAST(json_extract(data, '$.tokens.output') AS INTEGER)) AS output_tokens,
                SUM(CAST(COALESCE(json_extract(data, '$.tokens.cache.read'), 0) AS INTEGER)) AS cache_read,
                SUM(CAST(COALESCE(json_extract(data, '$.tokens.cache.write'), 0) AS INTEGER)) AS cache_creation
             FROM message
             {}
             GROUP BY json_extract(data, '$.modelID')
             ORDER BY requests DESC",
            where_sql
        );

        let mut stmt = db.prepare(&sql).map_err(|e| format!("查询模型统计失败: {}", e))?;
        let refs: Vec<&dyn rusqlite::types::ToSql> = binds.iter().map(|b| b.as_ref()).collect();
        let rows = stmt
            .query_map(refs.as_slice(), |row| {
                Ok(ModelBreakdown {
                    model: row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                    requests: row.get(1)?,
                    input_tokens: row.get::<_, Option<i64>>(2)?.unwrap_or(0),
                    output_tokens: row.get::<_, Option<i64>>(3)?.unwrap_or(0),
                    cache_read: row.get::<_, Option<i64>>(4)?.unwrap_or(0),
                    cache_creation: row.get::<_, Option<i64>>(5)?.unwrap_or(0),
                })
            })
            .map_err(|e| format!("查询模型统计失败: {}", e))?;

        Self::collect_rows(rows, "读取模型统计")
    }

    pub fn get_provider_breakdown(&self, params: &FilterParams) -> Result<Vec<ProviderBreakdown>, String> {
        let db = self.db()?;
        let (where_sql, binds) = Self::build_where_clause(params);
        let sql = format!(
            "SELECT
                json_extract(data, '$.providerID') AS provider_name,
                json_extract(data, '$.providerID') AS provider_id,
                COUNT(*) AS requests,
                SUM(CASE WHEN json_extract(data, '$.finish') IS NOT NULL THEN 1 ELSE 0 END) AS successes,
                ROUND(100.0 * SUM(CASE WHEN json_extract(data, '$.finish') IS NOT NULL THEN 1 ELSE 0 END) / COUNT(*), 1) AS success_rate,
                ROUND(AVG(json_extract(data, '$.time.completed') - json_extract(data, '$.time.created')), 0) AS avg_latency
             FROM message
             {}
             GROUP BY json_extract(data, '$.providerID')
             ORDER BY requests DESC",
            where_sql
        );

        let mut stmt = db.prepare(&sql).map_err(|e| format!("查询供应商统计失败: {}", e))?;
        let refs: Vec<&dyn rusqlite::types::ToSql> = binds.iter().map(|b| b.as_ref()).collect();
        let rows = stmt
            .query_map(refs.as_slice(), |row| {
                Ok(ProviderBreakdown {
                    provider_name: row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                    provider_id: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    requests: row.get(2)?,
                    successes: row.get::<_, Option<i64>>(3)?.unwrap_or(0),
                    success_rate: row.get::<_, Option<f64>>(4)?.unwrap_or(0.0),
                    avg_latency: row.get::<_, Option<f64>>(5)?.unwrap_or(0.0),
                })
            })
            .map_err(|e| format!("查询供应商统计失败: {}", e))?;

        Self::collect_rows(rows, "读取供应商统计")
    }

    pub fn get_combined_breakdown(&self, params: &FilterParams) -> Result<Vec<CombinedBreakdownRow>, String> {
        let db = self.db()?;
        let (where_sql, binds) = Self::build_where_clause(params);
        let day_expr = Self::tz_date_expr(params);
        let sql = format!(
            "SELECT
                {} AS day,
                json_extract(data, '$.providerID') AS provider_id,
                json_extract(data, '$.modelID') AS model,
                COUNT(*) AS requests,
                SUM(CAST(json_extract(data, '$.tokens.input') AS INTEGER)) AS input_tokens,
                SUM(CAST(json_extract(data, '$.tokens.output') AS INTEGER)) AS output_tokens,
                SUM(CAST(COALESCE(json_extract(data, '$.tokens.cache.read'), 0) AS INTEGER)) AS cache_read,
                SUM(CAST(COALESCE(json_extract(data, '$.tokens.cache.write'), 0) AS INTEGER)) AS cache_creation,
                COALESCE(SUM(json_extract(data, '$.time.completed') - json_extract(data, '$.time.created')), 0) AS latency_sum
             FROM message
             {}
             GROUP BY day, json_extract(data, '$.providerID'), json_extract(data, '$.modelID')
             ORDER BY day, json_extract(data, '$.providerID'), json_extract(data, '$.modelID')",
            day_expr, where_sql
        );

        let mut stmt = db.prepare(&sql).map_err(|e| format!("查询合并统计失败: {}", e))?;
        let refs: Vec<&dyn rusqlite::types::ToSql> = binds.iter().map(|b| b.as_ref()).collect();
        let rows = stmt
            .query_map(refs.as_slice(), |row| {
                Ok(CombinedBreakdownRow {
                    day: row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                    provider_id: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    model: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                    requests: row.get(3)?,
                    input_tokens: row.get::<_, Option<i64>>(4)?.unwrap_or(0),
                    output_tokens: row.get::<_, Option<i64>>(5)?.unwrap_or(0),
                    cache_read: row.get::<_, Option<i64>>(6)?.unwrap_or(0),
                    cache_creation: row.get::<_, Option<i64>>(7)?.unwrap_or(0),
                    latency_sum: row.get::<_, Option<f64>>(8)?.unwrap_or(0.0),
                })
            })
            .map_err(|e| format!("查询合并统计失败: {}", e))?;

        Self::collect_rows(rows, "读取合并统计")
    }

    pub fn get_provider_model_tokens(&self, params: &FilterParams) -> Result<Vec<ProviderModelToken>, String> {
        let db = self.db()?;
        let (where_sql, binds) = Self::build_where_clause(params);
        let sql = format!(
            "SELECT
                json_extract(data, '$.providerID') AS provider_id,
                json_extract(data, '$.modelID') AS model,
                SUM(CAST(json_extract(data, '$.tokens.input') AS INTEGER)) AS input_tokens,
                SUM(CAST(json_extract(data, '$.tokens.output') AS INTEGER)) AS output_tokens,
                SUM(CAST(COALESCE(json_extract(data, '$.tokens.cache.read'), 0) AS INTEGER)) AS cache_read,
                SUM(CAST(COALESCE(json_extract(data, '$.tokens.cache.write'), 0) AS INTEGER)) AS cache_creation
             FROM message
             {}
             GROUP BY json_extract(data, '$.providerID'), json_extract(data, '$.modelID')",
            where_sql
        );

        let mut stmt = db.prepare(&sql).map_err(|e| format!("查询供应商模型Token失败: {}", e))?;
        let refs: Vec<&dyn rusqlite::types::ToSql> = binds.iter().map(|b| b.as_ref()).collect();
        let rows = stmt
            .query_map(refs.as_slice(), |row| {
                Ok(ProviderModelToken {
                    provider_id: row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                    model: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    input_tokens: row.get::<_, Option<i64>>(2)?.unwrap_or(0),
                    output_tokens: row.get::<_, Option<i64>>(3)?.unwrap_or(0),
                    cache_read: row.get::<_, Option<i64>>(4)?.unwrap_or(0),
                    cache_creation: row.get::<_, Option<i64>>(5)?.unwrap_or(0),
                })
            })
            .map_err(|e| format!("查询供应商模型Token失败: {}", e))?;

        Self::collect_rows(rows, "读取供应商模型Token")
    }

    pub fn get_daily_trend(&self, params: &FilterParams) -> Result<Vec<DailyTrendRow>, String> {
        let db = self.db()?;
        let (where_sql, binds) = Self::build_where_clause(params);
        let sql = format!(
            "SELECT
                date(time_created / 1000, 'unixepoch') AS day,
                json_extract(data, '$.modelID') AS model,
                COUNT(*) AS requests,
                SUM(CAST(json_extract(data, '$.tokens.input') AS INTEGER)) AS input_tokens,
                SUM(CAST(json_extract(data, '$.tokens.output') AS INTEGER)) AS output_tokens,
                SUM(CAST(COALESCE(json_extract(data, '$.tokens.cache.read'), 0) AS INTEGER)) AS cache_read,
                SUM(CAST(COALESCE(json_extract(data, '$.tokens.cache.write'), 0) AS INTEGER)) AS cache_creation,
                ROUND(AVG(json_extract(data, '$.time.completed') - json_extract(data, '$.time.created')), 0) AS avg_latency
             FROM message
             {}
             GROUP BY day, json_extract(data, '$.modelID')
             ORDER BY day",
            where_sql
        );

        let mut stmt = db.prepare(&sql).map_err(|e| format!("查询每日趋势失败: {}", e))?;
        let refs: Vec<&dyn rusqlite::types::ToSql> = binds.iter().map(|b| b.as_ref()).collect();
        let rows = stmt
            .query_map(refs.as_slice(), Self::map_trend_row)
            .map_err(|e| format!("查询每日趋势失败: {}", e))?;

        Self::collect_rows(rows, "读取每日趋势")
    }

    pub fn get_hourly_trend(&self, params: &FilterParams) -> Result<Vec<DailyTrendRow>, String> {
        let db = self.db()?;
        let (where_sql, binds) = Self::build_where_clause(params);
        let hour_expr = Self::tz_hour_expr(params);
        let sql = format!(
            "SELECT
                {} AS day,
                json_extract(data, '$.modelID') AS model,
                COUNT(*) AS requests,
                SUM(CAST(json_extract(data, '$.tokens.input') AS INTEGER)) AS input_tokens,
                SUM(CAST(json_extract(data, '$.tokens.output') AS INTEGER)) AS output_tokens,
                SUM(CAST(COALESCE(json_extract(data, '$.tokens.cache.read'), 0) AS INTEGER)) AS cache_read,
                SUM(CAST(COALESCE(json_extract(data, '$.tokens.cache.write'), 0) AS INTEGER)) AS cache_creation,
                ROUND(AVG(json_extract(data, '$.time.completed') - json_extract(data, '$.time.created')), 0) AS avg_latency
             FROM message
             {}
             GROUP BY day, json_extract(data, '$.modelID')
             ORDER BY day",
            hour_expr, where_sql
        );

        let mut stmt = db.prepare(&sql).map_err(|e| format!("查询小时趋势失败: {}", e))?;
        let refs: Vec<&dyn rusqlite::types::ToSql> = binds.iter().map(|b| b.as_ref()).collect();
        let rows = stmt
            .query_map(refs.as_slice(), Self::map_trend_row)
            .map_err(|e| format!("查询小时趋势失败: {}", e))?;

        Self::collect_rows(rows, "读取小时趋势")
    }

    pub fn get_session_breakdown(&self, params: &FilterParams) -> Result<Vec<SessionBreakdown>, String> {
        let db = self.db()?;
        let (where_sql, binds) = Self::build_where_clause(params);
        let sql = format!(
            "SELECT
                session_id,
                COUNT(*) AS requests,
                SUM(CAST(json_extract(data, '$.tokens.input') AS INTEGER)) AS input_tokens,
                SUM(CAST(json_extract(data, '$.tokens.output') AS INTEGER)) AS output_tokens,
                SUM(CAST(COALESCE(json_extract(data, '$.tokens.cache.read'), 0) AS INTEGER)) AS cache_read,
                SUM(CAST(COALESCE(json_extract(data, '$.tokens.cache.write'), 0) AS INTEGER)) AS cache_creation,
                MIN(time_created / 1000) AS first_at,
                MAX(time_created / 1000) AS last_at
             FROM message
             {}
               AND session_id IS NOT NULL AND session_id != ''
             GROUP BY session_id
             ORDER BY requests DESC
             LIMIT {}",
            where_sql, SESSION_TOP_N
        );

        let mut stmt = db.prepare(&sql).map_err(|e| format!("查询会话统计失败: {}", e))?;
        let refs: Vec<&dyn rusqlite::types::ToSql> = binds.iter().map(|b| b.as_ref()).collect();
        let rows = stmt
            .query_map(refs.as_slice(), |row| {
                Ok(SessionBreakdown {
                    session_id: row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                    requests: row.get(1)?,
                    max_context_width: 0,
                    input_tokens: row.get::<_, Option<i64>>(2)?.unwrap_or(0),
                    output_tokens: row.get::<_, Option<i64>>(3)?.unwrap_or(0),
                    cache_read: row.get::<_, Option<i64>>(4)?.unwrap_or(0),
                    cache_creation: row.get::<_, Option<i64>>(5)?.unwrap_or(0),
                    first_at: row.get::<_, Option<i64>>(6)?.unwrap_or(0),
                    last_at: row.get::<_, Option<i64>>(7)?.unwrap_or(0),
                })
            })
            .map_err(|e| format!("查询会话统计失败: {}", e))?;

        Self::collect_rows(rows, "读取会话统计")
    }

    pub fn get_session_max_context_widths(&self, session_ids: &[String]) -> Result<HashMap<String, i64>, String> {
        if session_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let db = self.db()?;
        let placeholders: Vec<String> = session_ids.iter().map(|_| "?".to_string()).collect();
        let sql = format!(
            "SELECT session_id,
                    MAX(CAST(json_extract(data, '$.tokens.input') AS INTEGER)
                        + CAST(COALESCE(json_extract(data, '$.tokens.cache.read'), 0) AS INTEGER)) AS max_ctx
             FROM message
             WHERE session_id IN ({})
               AND json_extract(data, '$.role') = 'assistant'
               AND (CAST(json_extract(data, '$.tokens.input') AS INTEGER)
                    + CAST(COALESCE(json_extract(data, '$.tokens.cache.read'), 0) AS INTEGER)) > 0
             GROUP BY session_id",
            placeholders.join(",")
        );
        let mut stmt = db.prepare(&sql).map_err(|e| format!("查询会话最大上下文失败: {}", e))?;
        let refs: Vec<&dyn rusqlite::types::ToSql> = session_ids.iter().map(|s| s as &dyn rusqlite::types::ToSql).collect();
        let rows = stmt
            .query_map(refs.as_slice(), |row| {
                Ok((row.get::<_, Option<String>>(0)?.unwrap_or_default(), row.get::<_, Option<i64>>(1)?.unwrap_or(0)))
            })
            .map_err(|e| format!("查询会话最大上下文失败: {}", e))?;

        let mut result = HashMap::new();
        for row in rows {
            let (sid, max_ctx) = row.map_err(|e| format!("读取会话最大上下文失败: {}", e))?;
            result.insert(sid, max_ctx);
        }
        Ok(result)
    }

    pub fn get_session_model_tokens(&self, params: &FilterParams) -> Result<Vec<SessionModelToken>, String> {
        let db = self.db()?;
        let (where_sql, binds) = Self::build_where_clause(params);
        let (sub_where, sub_binds) = Self::build_where_clause(params);
        let sql = format!(
            "SELECT
                session_id,
                json_extract(data, '$.modelID') AS model,
                SUM(CAST(json_extract(data, '$.tokens.input') AS INTEGER)) AS input_tokens,
                SUM(CAST(json_extract(data, '$.tokens.output') AS INTEGER)) AS output_tokens,
                SUM(CAST(COALESCE(json_extract(data, '$.tokens.cache.read'), 0) AS INTEGER)) AS cache_read,
                SUM(CAST(COALESCE(json_extract(data, '$.tokens.cache.write'), 0) AS INTEGER)) AS cache_creation
             FROM message
             {}
               AND session_id IS NOT NULL AND session_id != ''
               AND session_id IN (
                   SELECT s.session_id FROM message s
                   {}
                     AND s.session_id IS NOT NULL AND s.session_id != ''
                   GROUP BY s.session_id ORDER BY COUNT(*) DESC LIMIT {}
               )
             GROUP BY session_id, json_extract(data, '$.modelID')",
            where_sql, sub_where, SESSION_TOP_N
        );

        let mut stmt = db.prepare(&sql).map_err(|e| format!("查询会话模型Token失败: {}", e))?;
        let mut all_binds: Vec<Box<dyn rusqlite::types::ToSql>> = binds;
        all_binds.extend(sub_binds);
        let refs: Vec<&dyn rusqlite::types::ToSql> = all_binds.iter().map(|b| b.as_ref()).collect();
        let rows = stmt
            .query_map(refs.as_slice(), |row| {
                Ok(SessionModelToken {
                    session_id: row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                    model: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    input_tokens: row.get::<_, Option<i64>>(2)?.unwrap_or(0),
                    output_tokens: row.get::<_, Option<i64>>(3)?.unwrap_or(0),
                    cache_read: row.get::<_, Option<i64>>(4)?.unwrap_or(0),
                    cache_creation: row.get::<_, Option<i64>>(5)?.unwrap_or(0),
                })
            })
            .map_err(|e| format!("查询会话模型Token失败: {}", e))?;

        Self::collect_rows(rows, "读取会话模型Token")
    }

    pub fn get_session_request_tokens(&self, params: &FilterParams) -> Result<Vec<SessionRequestToken>, String> {
        let db = self.db()?;
        let (where_sql, binds) = Self::build_where_clause(params);
        let (sub_where, sub_binds) = Self::build_where_clause(params);
        let sql = format!(
            "SELECT
                session_id,
                json_extract(data, '$.modelID') AS model,
                json_extract(data, '$.providerID') AS provider_id,
                (time_created / 1000) AS created_at,
                CAST(json_extract(data, '$.tokens.input') AS INTEGER),
                CAST(json_extract(data, '$.tokens.output') AS INTEGER),
                CAST(COALESCE(json_extract(data, '$.tokens.cache.read'), 0) AS INTEGER),
                CAST(COALESCE(json_extract(data, '$.tokens.cache.write'), 0) AS INTEGER)
             FROM message
             {}
               AND session_id IS NOT NULL AND session_id != ''
               AND session_id IN (
                   SELECT s.session_id FROM message s
                   {}
                     AND s.session_id IS NOT NULL AND s.session_id != ''
                   GROUP BY s.session_id ORDER BY COUNT(*) DESC LIMIT {}
               )
             ORDER BY session_id, time_created",
            where_sql, sub_where, SESSION_TOP_N
        );

        let mut stmt = db.prepare(&sql).map_err(|e| format!("查询会话请求Token失败: {}", e))?;
        let mut all_binds: Vec<Box<dyn rusqlite::types::ToSql>> = binds;
        all_binds.extend(sub_binds);
        let refs: Vec<&dyn rusqlite::types::ToSql> = all_binds.iter().map(|b| b.as_ref()).collect();
        let rows = stmt
            .query_map(refs.as_slice(), |row| {
                Ok(SessionRequestToken {
                    session_id: row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                    model: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    provider_id: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                    created_at: row.get::<_, Option<i64>>(3)?.unwrap_or(0),
                    input_tokens: row.get::<_, Option<i64>>(4)?.unwrap_or(0),
                    output_tokens: row.get::<_, Option<i64>>(5)?.unwrap_or(0),
                    cache_read: row.get::<_, Option<i64>>(6)?.unwrap_or(0),
                    cache_creation: row.get::<_, Option<i64>>(7)?.unwrap_or(0),
                })
            })
            .map_err(|e| format!("查询会话请求Token失败: {}", e))?;

        Self::collect_rows(rows, "读取会话请求Token")
    }

    pub fn get_session_request_tokens_for_ids(&self, params: &FilterParams, session_ids: &[String]) -> Result<Vec<SessionRequestToken>, String> {
        if session_ids.is_empty() {
            return Ok(Vec::new());
        }
        let db = self.db()?;
        let (where_sql, mut binds) = Self::build_where_clause(params);
        let placeholders: Vec<String> = session_ids.iter().map(|_| "?".to_string()).collect();
        for sid in session_ids {
            binds.push(Box::new(sid.clone()));
        }
        let sql = format!(
            "SELECT
                session_id,
                json_extract(data, '$.modelID') AS model,
                json_extract(data, '$.providerID') AS provider_id,
                (time_created / 1000) AS created_at,
                CAST(json_extract(data, '$.tokens.input') AS INTEGER),
                CAST(json_extract(data, '$.tokens.output') AS INTEGER),
                CAST(COALESCE(json_extract(data, '$.tokens.cache.read'), 0) AS INTEGER),
                CAST(COALESCE(json_extract(data, '$.tokens.cache.write'), 0) AS INTEGER)
             FROM message
             {}
               AND session_id IN ({})
             ORDER BY session_id, time_created",
            where_sql, placeholders.join(",")
        );

        let mut stmt = db.prepare(&sql).map_err(|e| format!("查询会话请求Token失败: {}", e))?;
        let refs: Vec<&dyn rusqlite::types::ToSql> = binds.iter().map(|b| b.as_ref()).collect();
        let rows = stmt
            .query_map(refs.as_slice(), |row| {
                Ok(SessionRequestToken {
                    session_id: row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                    model: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    provider_id: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                    created_at: row.get::<_, Option<i64>>(3)?.unwrap_or(0),
                    input_tokens: row.get::<_, Option<i64>>(4)?.unwrap_or(0),
                    output_tokens: row.get::<_, Option<i64>>(5)?.unwrap_or(0),
                    cache_read: row.get::<_, Option<i64>>(6)?.unwrap_or(0),
                    cache_creation: row.get::<_, Option<i64>>(7)?.unwrap_or(0),
                })
            })
            .map_err(|e| format!("查询会话请求Token失败: {}", e))?;

        Self::collect_rows(rows, "读取会话请求Token")
    }

    pub fn get_session_model_tokens_for_ids(&self, params: &FilterParams, session_ids: &[String]) -> Result<Vec<SessionModelToken>, String> {
        if session_ids.is_empty() {
            return Ok(Vec::new());
        }
        let db = self.db()?;
        let (where_sql, mut binds) = Self::build_where_clause(params);
        let placeholders: Vec<String> = session_ids.iter().map(|_| "?".to_string()).collect();
        for sid in session_ids {
            binds.push(Box::new(sid.clone()));
        }
        let sql = format!(
            "SELECT
                session_id,
                json_extract(data, '$.modelID') AS model,
                SUM(CAST(json_extract(data, '$.tokens.input') AS INTEGER)) AS input_tokens,
                SUM(CAST(json_extract(data, '$.tokens.output') AS INTEGER)) AS output_tokens,
                SUM(CAST(COALESCE(json_extract(data, '$.tokens.cache.read'), 0) AS INTEGER)) AS cache_read,
                SUM(CAST(COALESCE(json_extract(data, '$.tokens.cache.write'), 0) AS INTEGER)) AS cache_creation
             FROM message
             {}
               AND session_id IN ({})
             GROUP BY session_id, json_extract(data, '$.modelID')",
            where_sql, placeholders.join(",")
        );

        let mut stmt = db.prepare(&sql).map_err(|e| format!("查询会话模型Token失败: {}", e))?;
        let refs: Vec<&dyn rusqlite::types::ToSql> = binds.iter().map(|b| b.as_ref()).collect();
        let rows = stmt
            .query_map(refs.as_slice(), |row| {
                Ok(SessionModelToken {
                    session_id: row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                    model: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    input_tokens: row.get::<_, Option<i64>>(2)?.unwrap_or(0),
                    output_tokens: row.get::<_, Option<i64>>(3)?.unwrap_or(0),
                    cache_read: row.get::<_, Option<i64>>(4)?.unwrap_or(0),
                    cache_creation: row.get::<_, Option<i64>>(5)?.unwrap_or(0),
                })
            })
            .map_err(|e| format!("查询会话模型Token失败: {}", e))?;

        Self::collect_rows(rows, "读取会话模型Token")
    }

    pub fn get_model_context_tier_buckets(
        &self,
        params: &FilterParams,
        tier_thresholds: &[i64],
    ) -> Result<Vec<ModelContextTierBucket>, String> {
        let db = self.db()?;
        let (where_sql, binds) = Self::build_where_clause(params);
        let day_expr = Self::tz_date_expr(params);

        let mut case_expr = String::from("CASE");
        for &th in tier_thresholds.iter().rev() {
            case_expr.push_str(&format!(
                " WHEN (CAST(json_extract(data, '$.tokens.input') AS INTEGER) \
                       + CAST(COALESCE(json_extract(data, '$.tokens.cache.read'), 0) AS INTEGER)) >= {} THEN {}",
                th, th
            ));
        }
        case_expr.push_str(" ELSE 0 END");

        let sql = format!(
            "SELECT
                json_extract(data, '$.modelID') AS model,
                {} AS day,
                {} AS context_tier,
                SUM(CAST(json_extract(data, '$.tokens.input') AS INTEGER)) AS input_tokens,
                SUM(CAST(json_extract(data, '$.tokens.output') AS INTEGER)) AS output_tokens,
                SUM(CAST(COALESCE(json_extract(data, '$.tokens.cache.read'), 0) AS INTEGER)) AS cache_read,
                SUM(CAST(COALESCE(json_extract(data, '$.tokens.cache.write'), 0) AS INTEGER)) AS cache_creation,
                MIN(time_created / 1000) AS representative_epoch
             FROM message
             {}
             GROUP BY json_extract(data, '$.modelID'), day, context_tier",
            day_expr, case_expr, where_sql
        );

        let mut stmt = db.prepare(&sql).map_err(|e| format!("查询上下文档位聚合失败: {}", e))?;
        let refs: Vec<&dyn rusqlite::types::ToSql> = binds.iter().map(|b| b.as_ref()).collect();
        let rows = stmt
            .query_map(refs.as_slice(), |row| {
                Ok(ModelContextTierBucket {
                    model: row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                    day: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    context_tier: row.get::<_, Option<i64>>(2)?.unwrap_or(0),
                    input_tokens: row.get::<_, Option<i64>>(3)?.unwrap_or(0),
                    output_tokens: row.get::<_, Option<i64>>(4)?.unwrap_or(0),
                    cache_read: row.get::<_, Option<i64>>(5)?.unwrap_or(0),
                    cache_creation: row.get::<_, Option<i64>>(6)?.unwrap_or(0),
                    representative_epoch: row.get::<_, Option<i64>>(7)?.unwrap_or(0),
                    slot_key: -1,
                })
            })
            .map_err(|e| format!("查询上下文档位聚合失败: {}", e))?;

        Self::collect_rows(rows, "读取上下文档位聚合")
    }

    pub fn get_session_timestamps(&self, session_ids: &[String]) -> Result<HashMap<String, Vec<i64>>, String> {
        if session_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let db = self.db()?;
        let placeholders: Vec<String> = session_ids.iter().map(|_| "?".to_string()).collect();
        let sql = format!(
            "SELECT session_id, (time_created / 1000) AS created_at
             FROM message
             WHERE session_id IN ({})
               AND json_extract(data, '$.role') = 'assistant'
             ORDER BY session_id, time_created",
            placeholders.join(",")
        );

        let mut stmt = db.prepare(&sql).map_err(|e| format!("查询会话时间戳失败: {}", e))?;
        let refs: Vec<&dyn rusqlite::types::ToSql> = session_ids.iter().map(|s| s as &dyn rusqlite::types::ToSql).collect();
        let rows = stmt
            .query_map(refs.as_slice(), |row| {
                Ok((row.get::<_, Option<String>>(0)?.unwrap_or_default(), row.get::<_, Option<i64>>(1)?.unwrap_or(0)))
            })
            .map_err(|e| format!("查询会话时间戳失败: {}", e))?;

        let mut result: HashMap<String, Vec<i64>> = HashMap::new();
        for row in rows {
            let (session_id, ts) = row.map_err(|e| format!("读取会话时间戳失败: {}", e))?;
            result.entry(session_id).or_default().push(ts);
        }
        Ok(result)
    }

    pub fn get_minute_level_token_trend(&self) -> Result<Vec<RealtimeBucket>, String> {
        let db = self.db()?;
        let one_hour_ago = now_epoch_seconds() - REALTIME_WINDOW_SEC;
        let sql = "
            SELECT ((time_created / 1000) / 10) * 10 AS bucket,
                   COUNT(*) AS requests,
                   SUM(CAST(json_extract(data, '$.tokens.input') AS INTEGER)) AS input_tokens,
                   SUM(CAST(json_extract(data, '$.tokens.output') AS INTEGER)) AS output_tokens,
                   SUM(CAST(COALESCE(json_extract(data, '$.tokens.cache.read'), 0) AS INTEGER)) AS cache_read,
                   SUM(CAST(COALESCE(json_extract(data, '$.tokens.cache.write'), 0) AS INTEGER)) AS cache_creation
            FROM message
            WHERE (time_created / 1000) >= ?
              AND json_extract(data, '$.role') = 'assistant'
              AND (CAST(json_extract(data, '$.tokens.input') AS INTEGER) > 0
                   OR CAST(json_extract(data, '$.tokens.output') AS INTEGER) > 0
                   OR CAST(COALESCE(json_extract(data, '$.tokens.cache.read'), 0) AS INTEGER) > 0
                   OR CAST(COALESCE(json_extract(data, '$.tokens.cache.write'), 0) AS INTEGER) > 0)
            GROUP BY bucket
            ORDER BY bucket";

        let mut stmt = db.prepare(sql).map_err(|e| format!("查询实时趋势失败: {}", e))?;
        let rows = stmt
            .query_map(rusqlite::params![one_hour_ago], |row| {
                Ok(RealtimeBucket {
                    bucket: row.get::<_, Option<i64>>(0)?.unwrap_or(0),
                    requests: row.get(1)?,
                    input_tokens: row.get::<_, Option<i64>>(2)?.unwrap_or(0),
                    output_tokens: row.get::<_, Option<i64>>(3)?.unwrap_or(0),
                    cache_read: row.get::<_, Option<i64>>(4)?.unwrap_or(0),
                    cache_creation: row.get::<_, Option<i64>>(5)?.unwrap_or(0),
                })
            })
            .map_err(|e| format!("查询实时趋势失败: {}", e))?;

        Self::collect_rows(rows, "读取实时趋势")
    }

    pub fn get_recent_request_logs_raw(&self, since: Option<i64>) -> Result<Vec<crate::services::data_source::StreamingRecord>, String> {
        let db = self.db()?;

        let sql;
        let params: Vec<Box<dyn rusqlite::types::ToSql>> = match since {
            Some(s) => {
                sql = format!(
                    "SELECT {}
                     FROM message m
                     WHERE (m.time_created / 1000) >= ?
                       AND {}
                     ORDER BY m.time_created DESC",
                    REALTIME_COLUMNS, REALTIME_FILTER);
                vec![Box::new(s)]
            }
            None => {
                sql = format!(
                    "SELECT {}
                     FROM message m
                     WHERE {}
                     ORDER BY m.time_created DESC
                     LIMIT 500",
                    REALTIME_COLUMNS, REALTIME_FILTER);
                vec![]
            }
        };

        let mut stmt = db.prepare(&sql).map_err(|e| format!("查询最近请求日志失败: {}", e))?;
        let params_refs: Vec<&dyn rusqlite::types::ToSql> = params.iter().map(|p| p.as_ref()).collect();
        let rows = stmt.query_map(params_refs.as_slice(), |row| {
            Ok((
                row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                row.get::<_, Option<i64>>(3)?.unwrap_or(0),
                row.get::<_, Option<i64>>(4)?.unwrap_or(0),
                row.get::<_, Option<i64>>(5)?.unwrap_or(0),
                row.get::<_, Option<i64>>(6)?.unwrap_or(0),
                row.get::<_, Option<i64>>(7)?.unwrap_or(0),
                row.get::<_, Option<i64>>(8)?.unwrap_or(0),
                row.get::<_, Option<i64>>(9)?.unwrap_or(0).max(0),
                false,
                row.get::<_, Option<String>>(10)?.unwrap_or_default(),
            ))
        }).map_err(|e| format!("查询最近请求日志失败: {}", e))?;

        Self::collect_rows(rows, "读取请求日志")
    }

    pub fn stream_records(
        &self,
        since: Option<i64>,
        on_record: &mut dyn FnMut(crate::services::data_source::StreamingRecord),
    ) -> Result<(), String> {
        let db = self.db()?;

        let sql;
        let params: Vec<Box<dyn rusqlite::types::ToSql>> = match since {
            Some(s) => {
                sql = format!(
                    "SELECT {}
                     FROM message m
                     WHERE (m.time_created / 1000) >= ?
                       AND {}
                     ORDER BY m.time_created DESC",
                    REALTIME_COLUMNS, REALTIME_FILTER);
                vec![Box::new(s)]
            }
            None => {
                sql = format!(
                    "SELECT {}
                     FROM message m
                     WHERE {}
                     ORDER BY m.time_created DESC
                     LIMIT 500",
                    REALTIME_COLUMNS, REALTIME_FILTER);
                vec![]
            }
        };

        let mut stmt = db.prepare(&sql).map_err(|e| format!("stream_records 准备失败: {}", e))?;
        let params_refs: Vec<&dyn rusqlite::types::ToSql> = params.iter().map(|p| p.as_ref()).collect();
        let mut rows = stmt.query_map(params_refs.as_slice(), |row| {
            Ok((
                row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                row.get::<_, Option<i64>>(3)?.unwrap_or(0),
                row.get::<_, Option<i64>>(4)?.unwrap_or(0),
                row.get::<_, Option<i64>>(5)?.unwrap_or(0),
                row.get::<_, Option<i64>>(6)?.unwrap_or(0),
                row.get::<_, Option<i64>>(7)?.unwrap_or(0),
                row.get::<_, Option<i64>>(8)?.unwrap_or(0),
                row.get::<_, Option<i64>>(9)?.unwrap_or(0).max(0),
                false,
                row.get::<_, Option<String>>(10)?.unwrap_or_default(),
            ))
        }).map_err(|e| format!("stream_records 查询失败: {}", e))?;

        while let Some(item) = rows.next() {
            let record = item.map_err(|e| format!("stream_records 读取行失败: {}", e))?;
            on_record(record);
        }
        Ok(())
    }

    pub fn get_filtered_raw_records(&self, params: &FilterParams) -> Result<Vec<RawRecord>, String> {
        // 源库未变时的短路：见 FilteredRecordsCache 注释
        let stamp = content_stamp(&self.db_path);
        let from_key = params.from_epoch.filter(|v| *v > 0).unwrap_or(i64::MIN);
        let provider_key = params.provider_id.clone().unwrap_or_default();
        let model_key = params.model_id.clone().unwrap_or_default();
        let to_key = params.to_epoch.filter(|v| *v > 0).unwrap_or(i64::MAX);
        {
            let cache = self
                .filtered_cache
                .lock()
                .map_err(|e| format!("缓存锁失败: {}", e))?;
            if let Some(c) = cache.as_ref() {
                if c.stamp == stamp
                    && c.from_epoch == from_key
                    && c.provider_id == provider_key
                    && c.model_id == model_key
                    && to_key >= c.to_epoch
                {
                    return Ok(c.records.clone());
                }
            }
        }
        let db = self.db()?;
        let (where_sql, binds) = Self::build_where_clause(params);
        let sql = format!(
            "SELECT session_id,
                    json_extract(data, '$.modelID'),
                    json_extract(data, '$.providerID'),
                    (time_created / 1000),
                    CAST(json_extract(data, '$.tokens.input') AS INTEGER),
                    CAST(json_extract(data, '$.tokens.output') AS INTEGER),
                    CAST(COALESCE(json_extract(data, '$.tokens.cache.read'), 0) AS INTEGER),
                    CAST(COALESCE(json_extract(data, '$.tokens.cache.write'), 0) AS INTEGER),
                    (json_extract(data, '$.time.completed') - json_extract(data, '$.time.created')),
                    id
             FROM message
             {}
             ORDER BY time_created",
            where_sql
        );

        let mut stmt = db.prepare(&sql).map_err(|e| format!("查询过滤记录失败: {}", e))?;
        let refs: Vec<&dyn rusqlite::types::ToSql> = binds.iter().map(|b| b.as_ref()).collect();
        let rows = stmt.query_map(refs.as_slice(), |row| {
            Ok(RawRecord {
                session_id: row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                model: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                provider_id: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                // id 列为 OpenCode message 表主键（源库行唯一键）；OpenCode 库无
                // request_id 列，用它填入 request_id 供去重强键与同源重复行判重。
                request_id: row.get::<_, Option<String>>(9)?.unwrap_or_default(),
                db_type: "OpenCode".to_string(),
                client_hint: String::new(),
                created_at: row.get::<_, Option<i64>>(3)?.unwrap_or(0),
                input_tokens: row.get::<_, Option<i64>>(4)?.unwrap_or(0),
                output_tokens: row.get::<_, Option<i64>>(5)?.unwrap_or(0),
                cache_read: row.get::<_, Option<i64>>(6)?.unwrap_or(0),
                cache_creation: row.get::<_, Option<i64>>(7)?.unwrap_or(0),
                latency: row.get::<_, Option<i64>>(8)?.unwrap_or(0),
                is_codex: false,
            })
        }).map_err(|e| format!("查询过滤记录失败: {}", e))?;

        let records = Self::collect_rows(rows, "读取过滤记录")?;
        // 写回缓存；查询失败时不动缓存（stamp 已不匹配，旧缓存不会误用）。
        // 同内容下若已有上界更大的缓存（如 today 的宽区间），保留宽的，
        // 避免偶发的历史窄区间查询把高频 today 轮询的缓存挤掉。
        let mut cache = self
            .filtered_cache
            .lock()
            .map_err(|e| format!("缓存锁失败: {}", e))?;
        let keep_wider = cache.as_ref().is_some_and(|c| {
            c.stamp == stamp
                && c.from_epoch == from_key
                && c.provider_id == provider_key
                && c.model_id == model_key
                && c.to_epoch > to_key
        });
        if !keep_wider {
            *cache = Some(FilteredRecordsCache {
                stamp,
                from_epoch: from_key,
                provider_id: provider_key,
                model_id: model_key,
                to_epoch: to_key,
                records: records.clone(),
            });
        }
        Ok(records)
    }

    pub fn get_session_titles_from_db(
        &self,
        session_ids: &[String],
    ) -> Result<HashMap<String, (String, String)>, String> {
        if session_ids.is_empty() {
            return Ok(HashMap::new());
        }
        let db = self.db()?;
        let placeholders: Vec<String> = session_ids.iter().map(|_| "?".to_string()).collect();
        let sql = format!(
            "SELECT s.id, s.title, s.directory
             FROM session s
             WHERE s.id IN ({})",
            placeholders.join(",")
        );
        let mut stmt = db.prepare(&sql).map_err(|e| format!("查询会话标题失败: {}", e))?;
        let refs: Vec<&dyn rusqlite::types::ToSql> = session_ids.iter().map(|s| s as &dyn rusqlite::types::ToSql).collect();
        let rows = stmt
            .query_map(refs.as_slice(), |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })
            .map_err(|e| format!("查询会话标题失败: {}", e))?;

        let mut result = HashMap::new();
        for row in rows {
            let (id, title, directory) = row.map_err(|e| format!("读取会话标题失败: {}", e))?;
            result.insert(id, (title, directory));
        }
        Ok(result)
    }
}

impl super::data_source::DataSource for OpenCodeDbService {
    fn open(&mut self, path: &str) -> Result<(), String> { self.open(path) }
    fn close(&mut self) { self.close() }
    fn is_open(&self) -> bool { self.is_open() }
    fn get_record_count(&self) -> Result<i64, String> { self.get_record_count() }
    fn get_latest_timestamp(&self) -> Option<i64> { self.get_latest_timestamp() }
    fn get_providers(&self) -> Result<Vec<Provider>, String> { self.get_providers() }
    fn get_models(&self) -> Result<Vec<String>, String> { self.get_models() }
    fn get_date_range(&self) -> Result<DateRange, String> { self.get_date_range() }
    fn get_summary(&self, params: &FilterParams) -> Result<SummaryData, String> { self.get_summary(params) }
    fn get_model_breakdown(&self, params: &FilterParams) -> Result<Vec<ModelBreakdown>, String> { self.get_model_breakdown(params) }
    fn get_provider_breakdown(&self, params: &FilterParams) -> Result<Vec<ProviderBreakdown>, String> { self.get_provider_breakdown(params) }
    fn get_combined_breakdown(&self, params: &FilterParams) -> Result<Vec<CombinedBreakdownRow>, String> { self.get_combined_breakdown(params) }
    fn get_provider_model_tokens(&self, params: &FilterParams) -> Result<Vec<ProviderModelToken>, String> { self.get_provider_model_tokens(params) }
    fn get_daily_trend(&self, params: &FilterParams) -> Result<Vec<DailyTrendRow>, String> { self.get_daily_trend(params) }
    fn get_hourly_trend(&self, params: &FilterParams) -> Result<Vec<DailyTrendRow>, String> { self.get_hourly_trend(params) }
    fn get_session_breakdown(&self, params: &FilterParams) -> Result<Vec<SessionBreakdown>, String> { self.get_session_breakdown(params) }
    fn get_session_max_context_widths(&self, ids: &[String]) -> Result<HashMap<String, i64>, String> { self.get_session_max_context_widths(ids) }
    fn get_session_model_tokens(&self, params: &FilterParams) -> Result<Vec<SessionModelToken>, String> { self.get_session_model_tokens(params) }
    fn get_session_request_tokens(&self, params: &FilterParams) -> Result<Vec<SessionRequestToken>, String> { self.get_session_request_tokens(params) }
    fn get_session_request_tokens_for_ids(&self, params: &FilterParams, session_ids: &[String]) -> Result<Vec<SessionRequestToken>, String> { self.get_session_request_tokens_for_ids(params, session_ids) }
    fn get_session_model_tokens_for_ids(&self, params: &FilterParams, session_ids: &[String]) -> Result<Vec<SessionModelToken>, String> { self.get_session_model_tokens_for_ids(params, session_ids) }
    fn get_session_timestamps(&self, ids: &[String]) -> Result<HashMap<String, Vec<i64>>, String> { self.get_session_timestamps(ids) }
    fn get_model_context_tier_buckets(&self, params: &FilterParams, thresholds: &[i64]) -> Result<Vec<ModelContextTierBucket>, String> { self.get_model_context_tier_buckets(params, thresholds) }
    fn get_minute_level_token_trend(&self) -> Result<Vec<RealtimeBucket>, String> { self.get_minute_level_token_trend() }
    fn get_recent_request_logs_raw(&self, since: Option<i64>) -> Result<Vec<super::data_source::StreamingRecord>, String> { self.get_recent_request_logs_raw(since) }
    fn stream_records(&self, since: Option<i64>, on_record: &mut dyn FnMut(super::data_source::StreamingRecord)) -> Result<(), String> { self.stream_records(since, on_record) }
    fn get_filtered_records(&self, params: &FilterParams) -> Result<Vec<RawRecord>, String> { self.get_filtered_raw_records(params) }
    fn title_source_tag(&self) -> Option<&'static str> { Some("opencode") }
    fn get_session_titles_from_provider(
        &self,
        session_ids: &[String],
    ) -> Option<Result<HashMap<String, (String, String)>, String>> {
        Some(self.get_session_titles_from_db(session_ids))
    }
    fn capabilities(&self) -> super::data_source::SourceCapabilities {
        super::data_source::SourceCapabilities {
            session_granularity: super::data_source::SessionGranularity::Real,
            project_kind: super::data_source::ProjectKind::LocalPath,
            fallback_group_by_source: false,
            incremental_scan: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rusqlite::params;
    use tempfile::tempdir;

    fn insert_msg(conn: &Connection, id: &str, ts_ms: i64, model: &str) {
        let data = format!(
            r#"{{"role":"assistant","modelID":"{model}","providerID":"anthropic","tokens":{{"input":100,"output":10,"cache":{{"read":0,"write":0}}}},"time":{{"created":{ts_ms},"completed":{}}}}}"#,
            ts_ms + 5000
        );
        conn.execute(
            "INSERT INTO message (id, session_id, time_created, data) VALUES (?1, 's1', ?2, ?3)",
            params![id, ts_ms, data],
        )
        .unwrap();
    }

    fn range_params(from: i64, to: i64) -> FilterParams {
        FilterParams {
            from_epoch: Some(from),
            to_epoch: Some(to),
            tz_offset: None,
            provider_id: None,
            model_id: None,
            ccs_filter_session_apps: None,
        }
    }

    /// 源库未变时按内容戳复用缓存；to 缩小、from 变化不得复用；内容变化后失效。
    #[test]
    fn test_filtered_records_content_stamp_cache() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("opencode.db");
        let path_str = path.to_str().unwrap().to_string();
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE message (
                id TEXT PRIMARY KEY,
                session_id TEXT,
                time_created INTEGER,
                data TEXT
            )",
        )
        .unwrap();
        insert_msg(&conn, "m1", 1_000_000, "claude-3");
        insert_msg(&conn, "m2", 2_000_000, "claude-3");
        drop(conn);

        let mut svc = OpenCodeDbService::new();
        svc.open(&path_str).unwrap();

        // 首查 [0, 3000]（秒）→ 2 行
        assert_eq!(svc.get_filtered_raw_records(&range_params(0, 3000)).unwrap().len(), 2);
        // to 增大（内容未变）→ 复用缓存，仍 2 行
        assert_eq!(svc.get_filtered_raw_records(&range_params(0, 4000)).unwrap().len(), 2);
        // to 缩小为窄区间 → 不得误用宽缓存，重查得 1 行
        assert_eq!(svc.get_filtered_raw_records(&range_params(0, 2000)).unwrap().len(), 1);
        // from 变化（参数键不同）→ 重查，0 行
        assert_eq!(svc.get_filtered_raw_records(&range_params(2500, 4000)).unwrap().len(), 0);

        // 源库追加新行（内容戳变化）→ 缓存失效，宽区间查到 3 行
        let conn = Connection::open(&path).unwrap();
        insert_msg(&conn, "m3", 3_500_000, "claude-3");
        drop(conn);
        assert_eq!(svc.get_filtered_raw_records(&range_params(0, 4000)).unwrap().len(), 3);

        // 换库重开 → 缓存清空，不携带旧库结果
        svc.close();
        svc.open(&path_str).unwrap();
        assert_eq!(svc.get_filtered_raw_records(&range_params(0, 4000)).unwrap().len(), 3);
    }

    /// 真实数据验证:实时记录的首字应取自 part 表,且与耗时同源不倒挂。
    /// 需 `CCSA_REAL_OPENCODE_DB` 指向 opencode.db(只读打开,不改源库)。
    #[test]
    #[ignore]
    fn test_realtime_ttft_from_real_db() {
        let path = match std::env::var("CCSA_REAL_OPENCODE_DB") {
            Ok(p) => p,
            Err(_) => {
                eprintln!("跳过:未设置 CCSA_REAL_OPENCODE_DB");
                return;
            }
        };
        if !Path::new(&path).is_file() {
            eprintln!("跳过:文件不存在 {}", path);
            return;
        }
        let mut svc = OpenCodeDbService::new();
        svc.open(&path).expect("应能只读打开 OpenCode 库");
        let rows = svc
            .get_recent_request_logs_raw(None)
            .expect("应能查询实时记录");
        assert!(!rows.is_empty(), "应至少有一条记录");

        let with_latency = rows.iter().filter(|r| r.8 > 0).count();
        let with_ttft = rows.iter().filter(|r| r.9 > 0).count();
        println!(
            "[REAL-OPENCODE] 记录 {} 条, 有耗时 {}, 有首字 {}",
            rows.len(),
            with_latency,
            with_ttft
        );
        assert!(with_latency > 0, "应至少有一条算出耗时");
        assert!(with_ttft > 0, "应至少有一条算出首字");
        // 首字不得大于耗时(首字与耗时同以 time.created 为起点)
        let inverted = rows.iter().filter(|r| r.9 > r.8 && r.8 > 0).count();
        assert_eq!(inverted, 0, "首字大于耗时的记录数应为 0");

        let sample = &rows[0];
        println!(
            "[REAL-OPENCODE] 样例: session={} model={} created_at={} latency={} ttft={}",
            sample.0, sample.1, sample.3, sample.8, sample.9
        );
    }

    /// 源库未变时单趟元数据缓存复用结果；内容变化后自动刷新；close 清空缓存。
    #[test]
    fn test_metadata_snapshot_content_stamp_cache() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("opencode.db");
        let path_str = path.to_str().unwrap().to_string();
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE message (
                id TEXT PRIMARY KEY,
                session_id TEXT,
                time_created INTEGER,
                data TEXT
            )",
        )
        .unwrap();
        insert_msg(&conn, "m1", 2_000_000, "z-model");
        insert_msg(&conn, "m2", 1_000_000, "a-model");
        conn.execute(
            "INSERT INTO message (id, session_id, time_created, data) VALUES ('u1', 's1', 500000, '{\"role\":\"user\"}')",
            [],
        )
        .unwrap();
        drop(conn);

        let mut svc = OpenCodeDbService::new();
        svc.open(&path_str).unwrap();
        assert!(svc.metadata_cache.lock().unwrap().is_none(), "open 时不应提前扫库");

        assert_eq!(svc.get_record_count().unwrap(), 2);
        assert!(svc.metadata_cache.lock().unwrap().is_some());
        assert_eq!(svc.get_models().unwrap(), vec!["a-model", "z-model"]);
        assert_eq!(svc.get_providers().unwrap().len(), 1);
        assert_eq!(svc.get_providers().unwrap()[0].id, "anthropic");
        let range = svc.get_date_range().unwrap();
        assert_eq!((range.min, range.max), (1000, 2000));
        assert_eq!(svc.get_latest_timestamp(), Some(2000));

        // 写库后内容戳变化，元数据自动失效并更新
        let conn = Connection::open(&path).unwrap();
        insert_msg(&conn, "m3", 3_500_000, "m-model");
        drop(conn);
        assert_eq!(svc.get_record_count().unwrap(), 3);
        assert_eq!(svc.get_models().unwrap(), vec!["a-model", "m-model", "z-model"]);
        assert_eq!(svc.get_latest_timestamp(), Some(3500));

        // close 清空缓存
        svc.close();
        assert!(svc.metadata_cache.lock().unwrap().is_none());
    }
}
