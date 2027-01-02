use rusqlite::{Connection, OpenFlags};
use std::collections::HashMap;
use std::path::Path;
use std::sync::Mutex;

use crate::models::*;
use crate::utils::*;

// AI Proxy 数据库服务（只读，token_stats 表）
pub struct AiProxyDbService {
    db: Option<Mutex<Connection>>,
    db_path: String,
    latest_timestamp: Option<i64>,
}

impl AiProxyDbService {
    pub fn new() -> Self {
        Self {
            db: None,
            db_path: String::new(),
            latest_timestamp: None,
        }
    }

    pub fn open(&mut self, file_path: &str) -> Result<(), String> {
        self.close();
        let conn = Connection::open_with_flags(
            Path::new(file_path),
            OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .map_err(|e| {
            log::error!("[DB] 打开 AI Proxy 数据库失败 (path={}): {}", file_path, e);
            "打开数据库失败，请检查文件路径".to_string()
        })?;
        self.db_path = file_path.to_string();
        self.db = Some(Mutex::new(conn));
        self.latest_timestamp = self.get_latest_timestamp_internal();
        Ok(())
    }

    pub fn close(&mut self) {
        self.db = None;
        self.db_path = String::new();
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

    // ========== 时间表达式 ==========

    /// 获取系统当前 UTC 偏移（秒），用于将 request_ts 本地时间转换为正确的 Unix 时间戳。
    /// AI Proxy 的 request_ts 是本地时间（如 UTC+8 的 "11:53:22"），
    /// 但 SQLite 的 strftime('%s', ...) 按UTC 解析，需减去偏移量。
    fn utc_offset_secs() -> i64 {
        chrono::Local::now().offset().local_minus_utc() as i64
    }

    /// request_ts (TEXT 本地时间) → Unix 秒表达式
    fn ts_epoch(aliased: bool) -> String {
        let col = if aliased { "l.request_ts" } else { "request_ts" };
        let offset = Self::utc_offset_secs();
        if offset != 0 {
            let adj = if offset > 0 { format!("- {}", offset) } else { format!("+ {}", -offset) };
            format!("CAST(strftime('%s', {}) AS INTEGER) {}", col, adj)
        } else {
            format!("CAST(strftime('%s', {}) AS INTEGER)", col)
        }
    }

    /// 列侧 epoch 表达式：仅用于 SELECT 列表与 GROUP BY（不在 WHERE 谓词，
    /// 不影响索引）；WHERE 的时间过滤已在 build_where_clause 参数侧转换。
    fn ts_epoch_col(col: &str) -> String {
        let offset = Self::utc_offset_secs();
        if offset != 0 {
            let adj = if offset > 0 { format!("- {}", offset) } else { format!("+ {}", -offset) };
            format!("CAST(strftime('%s', {}) AS INTEGER) {}", col, adj)
        } else {
            format!("CAST(strftime('%s', {}) AS INTEGER)", col)
        }
    }

    /// MIN/MAX 聚合的 epoch 表达式：聚合参数保持裸列以触发 SQLite 的
    /// min/max 索引优化（直接读 idx_token_stats_request_ts 首尾），
    /// 本地时间 → epoch 的转换在聚合结果上做。
    fn ts_epoch_of_agg(agg: &str) -> String {
        let offset = Self::utc_offset_secs();
        if offset != 0 {
            let adj = if offset > 0 { format!("- {}", offset) } else { format!("+ {}", -offset) };
            format!("CAST(strftime('%s', {}(request_ts)) AS INTEGER) {}", agg, adj)
        } else {
            format!("CAST(strftime('%s', {}(request_ts)) AS INTEGER)", agg)
        }
    }

    fn tz_date_expr(params: &FilterParams) -> String {
        let ts = Self::ts_epoch(true);
        match params.tz_offset {
            Some(tz) if tz != 0 => {
                let sign = if tz > 0 { "+" } else { "" };
                format!("date({}, 'unixepoch', '{}{} hours')", ts, sign, tz)
            }
            _ => format!("date({}, 'unixepoch')", ts),
        }
    }

    fn tz_hour_expr(params: &FilterParams) -> String {
        let ts = Self::ts_epoch(true);
        match params.tz_offset {
            Some(tz) if tz != 0 => {
                let sign = if tz > 0 { "+" } else { "" };
                format!("strftime('%H:00', {}, 'unixepoch', '{}{} hours')", ts, sign, tz)
            }
            _ => format!("strftime('%H:00', {}, 'unixepoch')", ts),
        }
    }

    fn build_where_clause(
        params: &FilterParams,
        aliased: bool,
    ) -> (String, Vec<Box<dyn rusqlite::types::ToSql>>) {
        let prefix = if aliased { "l." } else { "" };
        let ts_col = if aliased { "l.request_ts" } else { "request_ts" };
        let model_expr = if aliased {
            "COALESCE(l.target_model, l.model)"
        } else {
            "COALESCE(target_model, model)"
        };

        let mut clauses: Vec<String> = vec![
            "1=1".to_string(),
            format!(
                "({prefix}input_tokens > 0 OR {prefix}output_tokens > 0 OR {prefix}cached_read_tokens > 0 OR {prefix}cached_write_tokens > 0)",
                prefix = prefix
            ),
        ];
        let mut binds: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();

        // 时间过滤在参数侧转换：strftime 作用于绑定值而非列，request_ts 保持
        // 裸列可用 idx_token_stats_request_ts 走索引（'YYYY-MM-DD HH:MM:SS' 的
        // 字典序与时间序一致）。request_ts 是本地时间文本，绑定值并入 UTC 偏移
        // 后由 'unixepoch' 生成 UTC 文本，与旧列侧表达式语义等价：
        // CAST(strftime('%s', ts) AS INTEGER) - offset >= from
        //   ⇔ ts >= strftime('%Y-%m-%d %H:%M:%S', from + offset, 'unixepoch')
        let offset = Self::utc_offset_secs();
        if let Some(from_epoch) = params.from_epoch {
            if from_epoch > 0 {
                clauses.push(format!(
                    "{ts_col} >= strftime('%Y-%m-%d %H:%M:%S', ?, 'unixepoch')"
                ));
                binds.push(Box::new(from_epoch + offset));
            }
        }
        if let Some(to_epoch) = params.to_epoch {
            if to_epoch > 0 {
                clauses.push(format!(
                    "{ts_col} < strftime('%Y-%m-%d %H:%M:%S', ?, 'unixepoch')"
                ));
                binds.push(Box::new(to_epoch + offset));
            }
        }
        // AI Proxy 无 provider 过滤（固定 "AI Proxy"）
        if let Some(ref model_id) = params.model_id {
            if !model_id.is_empty() {
                clauses.push(format!("{model_expr} = ?"));
                binds.push(Box::new(model_id.clone()));
            }
        }

        (format!("WHERE {}", clauses.join(" AND ")), binds)
    }

    // ========== 基础查询 ==========

    pub fn get_record_count(&self) -> Result<i64, String> {
        let db = self.db()?;
        let count: i64 = db
            .query_row("SELECT COUNT(*) FROM token_stats", [], |row| row.get(0))
            .map_err(|e| format!("查询记录数失败: {}", e))?;
        Ok(count)
    }

    fn get_latest_timestamp_internal(&self) -> Option<i64> {
        let sql = format!(
            "SELECT {} FROM token_stats",
            Self::ts_epoch_of_agg("MAX")
        );
        self.db().ok().and_then(|db| {
            db.query_row(&sql, [], |row| row.get(0))
                .ok()
        })
    }

    pub fn get_latest_timestamp(&self) -> Option<i64> {
        self.get_latest_timestamp_internal()
    }

    pub fn get_providers(&self) -> Result<Vec<Provider>, String> {
        Ok(vec![Provider {
            id: "AIProxy".to_string(),
            name: "AIProxy".to_string(),
        }])
    }

    pub fn get_models(&self) -> Result<Vec<String>, String> {
        let db = self.db()?;
        let mut stmt = db
            .prepare("SELECT DISTINCT COALESCE(target_model, model) FROM token_stats ORDER BY 1")
            .map_err(|e| format!("查询模型失败: {}", e))?;

        let rows = stmt
            .query_map([], |row| row.get::<_, Option<String>>(0))
            .map_err(|e| format!("查询模型失败: {}", e))?;

        Ok(Self::collect_rows(rows, "读取模型")?
            .into_iter()
            .flatten()
            .collect())
    }

    pub fn get_date_range(&self) -> Result<DateRange, String> {
        let db = self.db()?;
        let sql = format!(
            "SELECT {}, {} FROM token_stats",
            Self::ts_epoch_of_agg("MIN"),
            Self::ts_epoch_of_agg("MAX")
        );
        let (min, max): (Option<i64>, Option<i64>) = db
            .query_row(&sql, [], |row| Ok((row.get(0)?, row.get(1)?)))
            .map_err(|e| format!("查询日期范围失败: {}", e))?;
        Ok(DateRange { min: min.unwrap_or(0), max: max.unwrap_or(0) })
    }

    // ========== 筛选查询 ==========

    pub fn get_summary(&self, params: &FilterParams) -> Result<SummaryData, String> {
        let db = self.db()?;
        let (where_sql, binds) = Self::build_where_clause(params, false);
        let sql = format!(
            "SELECT
                COUNT(*) AS total_requests,
                COUNT(*) AS success_count,
                SUM(input_tokens) AS total_input,
                SUM(output_tokens) AS total_output,
                SUM(cached_read_tokens) AS total_cache_read,
                SUM(cached_write_tokens) AS total_cache_creation,
                ROUND(AVG(duration_ms), 0) AS avg_latency
             FROM token_stats {}",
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
        let (where_sql, binds) = Self::build_where_clause(params, true);
        let sql = format!(
            "SELECT
                COALESCE(l.target_model, l.model),
                COUNT(*) AS requests,
                SUM(l.input_tokens) AS input_tokens,
                SUM(l.output_tokens) AS output_tokens,
                SUM(l.cached_read_tokens) AS cache_read,
                SUM(l.cached_write_tokens) AS cache_creation
             FROM token_stats l
             {}
             GROUP BY COALESCE(l.target_model, l.model)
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
        let (where_sql, binds) = Self::build_where_clause(params, false);
        let sql = format!(
            "SELECT
                'AIProxy' AS provider_name,
                'AIProxy' AS provider_id,
                COUNT(*) AS requests,
                COUNT(*) AS successes,
                100.0 AS success_rate,
                ROUND(AVG(duration_ms), 0) AS avg_latency
             FROM token_stats {}",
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
        let (where_sql, binds) = Self::build_where_clause(params, true);
        let day_expr = Self::tz_date_expr(params);
        let sql = format!(
            "SELECT
                {} AS day,
                'AIProxy' AS provider_id,
                COALESCE(l.target_model, l.model),
                COUNT(*) AS requests,
                SUM(l.input_tokens) AS input_tokens,
                SUM(l.output_tokens) AS output_tokens,
                SUM(l.cached_read_tokens) AS cache_read,
                SUM(l.cached_write_tokens) AS cache_creation,
                COALESCE(SUM(l.duration_ms), 0) AS latency_sum
             FROM token_stats l
             {}
             GROUP BY day, COALESCE(l.target_model, l.model)
             ORDER BY day",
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
        let (where_sql, binds) = Self::build_where_clause(params, true);
        let sql = format!(
            "SELECT
                'AIProxy' AS provider_id,
                COALESCE(l.target_model, l.model),
                SUM(l.input_tokens) AS input_tokens,
                SUM(l.output_tokens) AS output_tokens,
                SUM(l.cached_read_tokens) AS cache_read,
                SUM(l.cached_write_tokens) AS cache_creation
             FROM token_stats l
             {}
             GROUP BY COALESCE(l.target_model, l.model)",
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
        let (where_sql, binds) = Self::build_where_clause(params, true);
        let sql = format!(
            "SELECT
                date({}, 'unixepoch') AS day,
                COALESCE(l.target_model, l.model),
                COUNT(*) AS requests,
                SUM(l.input_tokens) AS input_tokens,
                SUM(l.output_tokens) AS output_tokens,
                SUM(l.cached_read_tokens) AS cache_read,
                SUM(l.cached_write_tokens) AS cache_creation,
                ROUND(AVG(l.duration_ms), 0) AS avg_latency
             FROM token_stats l
             {}
             GROUP BY day, COALESCE(l.target_model, l.model)
             ORDER BY day",
            Self::ts_epoch_col("l.request_ts"), where_sql
        );

        let mut stmt = db.prepare(&sql).map_err(|e| format!("查询每日趋势失败: {}", e))?;
        let refs: Vec<&dyn rusqlite::types::ToSql> = binds.iter().map(|b| b.as_ref()).collect();
        let rows = stmt
            .query_map(refs.as_slice(), |row| {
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
            })
            .map_err(|e| format!("查询每日趋势失败: {}", e))?;

        Self::collect_rows(rows, "读取每日趋势")
    }

    pub fn get_hourly_trend(&self, params: &FilterParams) -> Result<Vec<DailyTrendRow>, String> {
        let db = self.db()?;
        let (where_sql, binds) = Self::build_where_clause(params, true);
        let hour_expr = Self::tz_hour_expr(params);
        let sql = format!(
            "SELECT
                {} AS day,
                COALESCE(l.target_model, l.model),
                COUNT(*) AS requests,
                SUM(l.input_tokens) AS input_tokens,
                SUM(l.output_tokens) AS output_tokens,
                SUM(l.cached_read_tokens) AS cache_read,
                SUM(l.cached_write_tokens) AS cache_creation,
                ROUND(AVG(l.duration_ms), 0) AS avg_latency
             FROM token_stats l
             {}
             GROUP BY day, COALESCE(l.target_model, l.model)
             ORDER BY day",
            hour_expr, where_sql
        );

        let mut stmt = db.prepare(&sql).map_err(|e| format!("查询小时趋势失败: {}", e))?;
        let refs: Vec<&dyn rusqlite::types::ToSql> = binds.iter().map(|b| b.as_ref()).collect();
        let rows = stmt
            .query_map(refs.as_slice(), |row| {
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
            })
            .map_err(|e| format!("查询小时趋势失败: {}", e))?;

        Self::collect_rows(rows, "读取小时趋势")
    }

    pub fn get_session_breakdown(&self, params: &FilterParams) -> Result<Vec<SessionBreakdown>, String> {
        let db = self.db()?;
        let (where_sql, binds) = Self::build_where_clause(params, true);
        let ts_expr = Self::ts_epoch_col("l.request_ts");
        let sql = format!(
            "SELECT
                l.session_id,
                COUNT(*) AS requests,
                SUM(l.input_tokens) AS input_tokens,
                SUM(l.output_tokens) AS output_tokens,
                SUM(l.cached_read_tokens) AS cache_read,
                SUM(l.cached_write_tokens) AS cache_creation,
                MIN({ts_expr}) AS first_at,
                MAX({ts_expr}) AS last_at
             FROM token_stats l
             {}
               AND l.session_id IS NOT NULL AND l.session_id != ''
             GROUP BY l.session_id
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
            "SELECT session_id, MAX(input_tokens + cached_read_tokens) AS max_ctx
             FROM token_stats
             WHERE session_id IN ({})
               AND input_tokens + cached_read_tokens > 0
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
        let (where_sql, binds) = Self::build_where_clause(params, true);
        let (sub_where, sub_binds) = Self::build_where_clause(params, false);
        let sql = format!(
            "SELECT
                l.session_id,
                COALESCE(l.target_model, l.model),
                SUM(l.input_tokens) AS input_tokens,
                SUM(l.output_tokens) AS output_tokens,
                SUM(l.cached_read_tokens) AS cache_read,
                SUM(l.cached_write_tokens) AS cache_creation
             FROM token_stats l
             {}
               AND l.session_id IS NOT NULL AND l.session_id != ''
               AND l.session_id IN (
                   SELECT s.session_id FROM token_stats s
                   {}
                     AND s.session_id IS NOT NULL AND s.session_id != ''
                   GROUP BY s.session_id ORDER BY COUNT(*) DESC LIMIT {}
               )
             GROUP BY l.session_id, COALESCE(l.target_model, l.model)",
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
        let (where_sql, binds) = Self::build_where_clause(params, true);
        let (sub_where, sub_binds) = Self::build_where_clause(params, false);
        let ts_expr = Self::ts_epoch_col("l.request_ts");
        let sql = format!(
            "SELECT
                l.session_id,
                COALESCE(l.target_model, l.model),
                {ts_expr},
                l.input_tokens,
                l.output_tokens,
                l.cached_read_tokens,
                l.cached_write_tokens
             FROM token_stats l
             {}
               AND l.session_id IS NOT NULL AND l.session_id != ''
               AND l.session_id IN (
                   SELECT s.session_id FROM token_stats s
                   {}
                     AND s.session_id IS NOT NULL AND s.session_id != ''
                   GROUP BY s.session_id ORDER BY COUNT(*) DESC LIMIT {}
               )
             ORDER BY l.session_id, l.request_ts",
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
                    provider_id: "AIProxy".to_string(),
                    created_at: row.get::<_, Option<i64>>(2)?.unwrap_or(0),
                    input_tokens: row.get::<_, Option<i64>>(3)?.unwrap_or(0),
                    output_tokens: row.get::<_, Option<i64>>(4)?.unwrap_or(0),
                    cache_read: row.get::<_, Option<i64>>(5)?.unwrap_or(0),
                    cache_creation: row.get::<_, Option<i64>>(6)?.unwrap_or(0),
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
        let (where_sql, mut binds) = Self::build_where_clause(params, true);
        let placeholders: Vec<String> = session_ids.iter().map(|_| "?".to_string()).collect();
        for sid in session_ids {
            binds.push(Box::new(sid.clone()));
        }
        let ts_expr = Self::ts_epoch_col("l.request_ts");
        let sql = format!(
            "SELECT
                l.session_id,
                COALESCE(l.target_model, l.model),
                {ts_expr},
                l.input_tokens,
                l.output_tokens,
                l.cached_read_tokens,
                l.cached_write_tokens
             FROM token_stats l
             {}
               AND l.session_id IN ({})
             ORDER BY l.session_id, l.request_ts",
            where_sql, placeholders.join(",")
        );

        let mut stmt = db.prepare(&sql).map_err(|e| format!("查询会话请求Token失败: {}", e))?;
        let refs: Vec<&dyn rusqlite::types::ToSql> = binds.iter().map(|b| b.as_ref()).collect();
        let rows = stmt
            .query_map(refs.as_slice(), |row| {
                Ok(SessionRequestToken {
                    session_id: row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                    model: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                    provider_id: "AIProxy".to_string(),
                    created_at: row.get::<_, Option<i64>>(2)?.unwrap_or(0),
                    input_tokens: row.get::<_, Option<i64>>(3)?.unwrap_or(0),
                    output_tokens: row.get::<_, Option<i64>>(4)?.unwrap_or(0),
                    cache_read: row.get::<_, Option<i64>>(5)?.unwrap_or(0),
                    cache_creation: row.get::<_, Option<i64>>(6)?.unwrap_or(0),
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
        let (where_sql, mut binds) = Self::build_where_clause(params, true);
        let placeholders: Vec<String> = session_ids.iter().map(|_| "?".to_string()).collect();
        for sid in session_ids {
            binds.push(Box::new(sid.clone()));
        }
        let sql = format!(
            "SELECT
                l.session_id,
                COALESCE(l.target_model, l.model),
                SUM(l.input_tokens) AS input_tokens,
                SUM(l.output_tokens) AS output_tokens,
                SUM(l.cached_read_tokens) AS cache_read,
                SUM(l.cached_write_tokens) AS cache_creation
             FROM token_stats l
             {}
               AND l.session_id IN ({})
             GROUP BY l.session_id, COALESCE(l.target_model, l.model)",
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
        let (where_sql, binds) = Self::build_where_clause(params, true);
        let day_expr = Self::tz_date_expr(params);

        let mut case_expr = String::from("CASE");
        for &th in tier_thresholds.iter().rev() {
            case_expr.push_str(&format!(
                " WHEN (l.input_tokens + l.cached_read_tokens) >= {} THEN {}",
                th, th
            ));
        }
        case_expr.push_str(" ELSE 0 END");

        let ts_expr = Self::ts_epoch_col("l.request_ts");
        let sql = format!(
            "SELECT
                COALESCE(l.target_model, l.model),
                {} AS day,
                {} AS context_tier,
                SUM(l.input_tokens) AS input_tokens,
                SUM(l.output_tokens) AS output_tokens,
                SUM(l.cached_read_tokens) AS cache_read,
                SUM(l.cached_write_tokens) AS cache_creation,
                MIN({ts_expr}) AS representative_epoch
             FROM token_stats l
             {}
             GROUP BY COALESCE(l.target_model, l.model), day, context_tier",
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
        let ts_expr = Self::ts_epoch_col("request_ts");
        let sql = format!(
            "SELECT session_id, {} FROM token_stats
             WHERE session_id IN ({})
             ORDER BY session_id, request_ts",
            ts_expr, placeholders.join(",")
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
        let ts_expr = Self::ts_epoch_col("request_ts");
        let sql = format!(
            "SELECT (({ts_expr}) / 10) * 10 AS bucket,
                   COUNT(*) AS requests,
                   SUM(input_tokens) AS input_tokens,
                   SUM(output_tokens) AS output_tokens,
                   SUM(cached_read_tokens) AS cache_read,
                   SUM(cached_write_tokens) AS cache_creation
            FROM token_stats
            WHERE {ts_expr} >= ?
              AND (input_tokens > 0 OR output_tokens > 0 OR cached_read_tokens > 0 OR cached_write_tokens > 0)
            GROUP BY bucket
            ORDER BY bucket"
        );

        let mut stmt = db.prepare(&sql).map_err(|e| format!("查询实时趋势失败: {}", e))?;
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
        let ts_expr = Self::ts_epoch_col("request_ts");
        let (sql, params): (String, Vec<Box<dyn rusqlite::types::ToSql>>) = match since {
            Some(s) => (format!(
                "SELECT session_id,
                       COALESCE(target_model, model),
                       'AIProxy',
                       {ts_expr},
                       input_tokens,
                       output_tokens,
                       cached_read_tokens,
                       cached_write_tokens,
                       duration_ms,
                       request_type,
                       request_id
                FROM token_stats
                WHERE {ts_expr} >= ?
                  AND (input_tokens > 0 OR output_tokens > 0 OR cached_read_tokens > 0 OR cached_write_tokens > 0)
                ORDER BY request_ts DESC"), vec![Box::new(s)]),
            None => (format!(
                "SELECT session_id,
                       COALESCE(target_model, model),
                       'AIProxy',
                       {ts_expr},
                       input_tokens,
                       output_tokens,
                       cached_read_tokens,
                       cached_write_tokens,
                       duration_ms,
                       request_type,
                       request_id
                FROM token_stats
                WHERE (input_tokens > 0 OR output_tokens > 0 OR cached_read_tokens > 0 OR cached_write_tokens > 0)
                ORDER BY request_ts DESC
                LIMIT 500"), vec![]),
        };

        let mut stmt = db.prepare(&sql).map_err(|e| format!("查询最近请求日志失败: {}", e))?;
        let params_refs: Vec<&dyn rusqlite::types::ToSql> = params.iter().map(|p| p.as_ref()).collect();
        let rows = stmt.query_map(params_refs.as_slice(), |row| {
            let request_type: Option<String> = row.get(9).ok().flatten();
            let is_codex = request_type.as_deref() == Some("responses");
            let raw_input: i64 = row.get::<_, Option<i64>>(4)?.unwrap_or(0);
            let cache_read: i64 = row.get::<_, Option<i64>>(6)?.unwrap_or(0);
            let input_tokens = if is_codex { raw_input.saturating_sub(cache_read) } else { raw_input };
            Ok((
                row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                row.get::<_, Option<i64>>(3)?.unwrap_or(0),
                input_tokens,
                row.get::<_, Option<i64>>(5)?.unwrap_or(0),
                cache_read,
                row.get::<_, Option<i64>>(7)?.unwrap_or(0),
                row.get::<_, Option<i64>>(8)?.unwrap_or(0),
                0,
                is_codex,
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
        let ts_expr = Self::ts_epoch_col("request_ts");
        let (sql, params): (String, Vec<Box<dyn rusqlite::types::ToSql>>) = match since {
            Some(s) => (format!(
                "SELECT session_id,
                       COALESCE(target_model, model),
                       'AIProxy',
                       {ts_expr},
                       input_tokens,
                       output_tokens,
                       cached_read_tokens,
                       cached_write_tokens,
                       duration_ms,
                       request_type,
                       request_id
                FROM token_stats
                WHERE {ts_expr} >= ?
                  AND (input_tokens > 0 OR output_tokens > 0 OR cached_read_tokens > 0 OR cached_write_tokens > 0)
                ORDER BY request_ts DESC"), vec![Box::new(s)]),
            None => (format!(
                "SELECT session_id,
                       COALESCE(target_model, model),
                       'AIProxy',
                       {ts_expr},
                       input_tokens,
                       output_tokens,
                       cached_read_tokens,
                       cached_write_tokens,
                       duration_ms,
                       request_type,
                       request_id
                FROM token_stats
                WHERE (input_tokens > 0 OR output_tokens > 0 OR cached_read_tokens > 0 OR cached_write_tokens > 0)
                ORDER BY request_ts DESC
                LIMIT 500"), vec![]),
        };

        let mut stmt = db.prepare(&sql).map_err(|e| format!("stream_records 准备失败: {}", e))?;
        let params_refs: Vec<&dyn rusqlite::types::ToSql> = params.iter().map(|p| p.as_ref()).collect();
        let mut rows = stmt.query_map(params_refs.as_slice(), |row| {
            let request_type: Option<String> = row.get(9).ok().flatten();
            let is_codex = request_type.as_deref() == Some("responses");
            let raw_input: i64 = row.get::<_, Option<i64>>(4)?.unwrap_or(0);
            let cache_read: i64 = row.get::<_, Option<i64>>(6)?.unwrap_or(0);
            let input_tokens = if is_codex { raw_input.saturating_sub(cache_read) } else { raw_input };
            Ok((
                row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                row.get::<_, Option<i64>>(3)?.unwrap_or(0),
                input_tokens,
                row.get::<_, Option<i64>>(5)?.unwrap_or(0),
                cache_read,
                row.get::<_, Option<i64>>(7)?.unwrap_or(0),
                row.get::<_, Option<i64>>(8)?.unwrap_or(0),
                0,
                is_codex,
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
        let db = self.db()?;
        let (where_sql, binds) = Self::build_where_clause(params, false);
        let ts_expr = Self::ts_epoch_col("request_ts");
        let sql = format!(
            "SELECT session_id,
                    COALESCE(target_model, model),
                    'AIProxy',
                    {ts_expr},
                    input_tokens,
                    output_tokens,
                    cached_read_tokens,
                    cached_write_tokens,
                    duration_ms,
                    request_type,
                    request_id
             FROM token_stats {}
             ORDER BY request_ts",
            where_sql
        );

        let mut stmt = db.prepare(&sql).map_err(|e| format!("查询过滤记录失败: {}", e))?;
        let refs: Vec<&dyn rusqlite::types::ToSql> = binds.iter().map(|b| b.as_ref()).collect();
        let rows = stmt.query_map(refs.as_slice(), |row| {
            let request_type: Option<String> = row.get(9).ok().flatten();
            let is_codex = request_type.as_deref() == Some("responses");
            let raw_input: i64 = row.get::<_, Option<i64>>(4)?.unwrap_or(0);
            let cache_read: i64 = row.get::<_, Option<i64>>(6)?.unwrap_or(0);
            let input_tokens = if is_codex { raw_input.saturating_sub(cache_read) } else { raw_input };
            Ok(RawRecord {
                session_id: row.get::<_, Option<String>>(0)?.unwrap_or_default(),
                model: row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                provider_id: row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                request_id: row.get::<_, Option<String>>(10)?.unwrap_or_default(),
                db_type: "AIProxy".to_string(),
                client_hint: String::new(),
                created_at: row.get::<_, Option<i64>>(3)?.unwrap_or(0),
                input_tokens,
                output_tokens: row.get::<_, Option<i64>>(5)?.unwrap_or(0),
                cache_read,
                cache_creation: row.get::<_, Option<i64>>(7)?.unwrap_or(0),
                latency: row.get::<_, Option<i64>>(8)?.unwrap_or(0),
                is_codex,
            })
        }).map_err(|e| format!("查询过滤记录失败: {}", e))?;

        Self::collect_rows(rows, "读取过滤记录")
    }
}

impl super::data_source::DataSource for AiProxyDbService {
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
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 时间过滤改写后 request_ts 保持裸列：EQP 应走 idx_token_stats_request_ts，
    /// 且参数侧时区换算的筛选语义与列侧表达式等价。
    #[test]
    fn test_time_filter_uses_request_ts_index_and_matches_bounds() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("access_log.db");
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(
            "CREATE TABLE token_stats (
                id INTEGER PRIMARY KEY,
                request_ts TEXT,
                input_tokens INTEGER,
                output_tokens INTEGER,
                cached_read_tokens INTEGER,
                cached_write_tokens INTEGER
            );
            CREATE INDEX idx_token_stats_request_ts ON token_stats(request_ts);
            INSERT INTO token_stats (request_ts, input_tokens, output_tokens)
                VALUES ('2026-10-25 10:00:00', 10, 1),
                       ('2026-10-25 11:00:00', 20, 2);",
        )
        .unwrap();
        conn.close().unwrap();

        let mut svc = AiProxyDbService::new();
        svc.open(path.to_str().unwrap()).unwrap();

        // 与应用同口径：request_ts 是本地时间文本，epoch = 该本地时刻的真实时间戳
        let local_epoch = |text: &str| {
            use chrono::TimeZone;
            let naive =
                chrono::NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M:%S").unwrap();
            chrono::Local.from_local_datetime(&naive).single().unwrap().timestamp()
        };

        let params = FilterParams {
            from_epoch: Some(local_epoch("2026-10-25 10:30:00")),
            to_epoch: Some(local_epoch("2026-10-25 12:00:00")),
            tz_offset: None,
            provider_id: None,
            model_id: None,
            ccs_filter_session_apps: None,
        };
        let (where_sql, binds) = AiProxyDbService::build_where_clause(&params, false);
        let sql = format!("SELECT COUNT(*) FROM token_stats {where_sql}");

        let db = svc.db().unwrap();
        let refs: Vec<&dyn rusqlite::types::ToSql> =
            binds.iter().map(|b| b.as_ref()).collect();
        let plan: String = db
            .query_row(
                &format!("EXPLAIN QUERY PLAN {sql}"),
                refs.as_slice(),
                |r| r.get(3),
            )
            .unwrap();
        assert!(
            plan.contains("USING INDEX idx_token_stats_request_ts"),
            "EQP 应走索引: {plan}"
        );
        let count: i64 = db.query_row(&sql, refs.as_slice(), |r| r.get(0)).unwrap();
        assert_eq!(count, 1, "10:30 起的窗口只含 11:00 那行");
    }
}
