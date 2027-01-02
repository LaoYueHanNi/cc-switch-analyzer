use rusqlite::{params, Connection};
use std::collections::HashMap;
use std::path::Path;

use crate::models::*;
use crate::services::model_resolver::ModelResolver;
use crate::utils::*;

fn serialize_daily_slots(slots: &[DailySlot]) -> String {
    serde_json::to_string(slots).unwrap_or_else(|_| "[]".to_string())
}

fn parse_daily_slots(raw: Option<String>) -> Vec<DailySlot> {
    let s = raw.unwrap_or_default();
    if s.is_empty() {
        return Vec::new();
    }
    serde_json::from_str(&s).unwrap_or_default()
}

// 应用自有数据库服务（读写）
pub struct AppDbService {
    db: Connection,
}

impl AppDbService {
    pub fn new() -> Result<Self, String> {
        let db_path = get_app_db_path()?;
        let conn = Connection::open(Path::new(&db_path))
            .map_err(|e| format!("打开应用数据库失败: {}", e))?;
        conn.pragma_update(None, "journal_mode", "WAL")
            .map_err(|e| format!("设置 WAL 模式失败: {}", e))?;
        conn.busy_timeout(std::time::Duration::from_secs(5))
            .map_err(|e| format!("设置 busy_timeout 失败: {}", e))?;
        let mut svc = Self { db: conn };
        svc.init_schema()?;
        svc.db.execute_batch("CREATE INDEX IF NOT EXISTS idx_srl_source_created ON session_request_logs(source, created_at);").map_err(|e| e.to_string())?;
        svc.sync_antigravity_seed_model_map()?;
        Ok(svc)
    }

    fn init_schema(&mut self) -> Result<(), String> {
        self.db
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS settings (
                    key TEXT PRIMARY KEY,
                    value TEXT NOT NULL,
                    updated_at INTEGER DEFAULT (strftime('%s','now'))
                );

                CREATE TABLE IF NOT EXISTS session_titles (
                    session_id TEXT PRIMARY KEY,
                    title TEXT NOT NULL,
                    created_at INTEGER DEFAULT (strftime('%s','now'))
                );",
            )
            .map_err(|e| format!("初始化基础表失败: {}", e))?;

        let version = self.get_schema_version();

        if version < 1 {
            self.backup_before_migration(version)?;
            self.migrate_v1()?;
        }
        if version < 2 {
            self.backup_before_migration(1)?;
            self.migrate_v2()?;
        }
        if version < 3 {
            self.backup_before_migration(2)?;
            self.migrate_v3()?;
        }
        if version < 4 {
            self.backup_before_migration(3)?;
            self.migrate_v4()?;
        }
        if version < 5 {
            self.backup_before_migration(4)?;
            self.migrate_v5()?;
        }
        if version < 6 {
            self.backup_before_migration(5)?;
            self.migrate_v6()?;
        }
        if version < 7 {
            self.migrate_v7()?;
        }
        if version < 8 {
            self.backup_before_migration(7)?;
            self.migrate_v8()?;
        }
        if version < 9 {
            self.migrate_v9()?;
        }
        if version < 10 {
            self.migrate_v10()?;
        }
        if version < 11 {
            self.migrate_v11()?;
        }
        if version < 12 {
            self.migrate_v12()?;
        }
        if version < 13 {
            self.migrate_v13()?;
        }
        if version < 14 {
            self.migrate_v14()?;
        }
        if version < 15 {
            self.migrate_v15()?;
        }
        if version < 16 {
            self.migrate_v16()?;
        }
        if version < 17 {
            self.migrate_v17()?;
        }
        if version < 18 {
            self.migrate_v18()?;
        }
        if version < 19 {
            self.migrate_v19()?;
        }
        if version < 20 {
            self.migrate_v20()?;
        }

        Ok(())
    }

    fn get_schema_version(&self) -> i64 {
        self.get_setting("schema_version")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
    }

    fn set_schema_version(&self, version: i64) -> Result<(), String> {
        self.set_setting("schema_version", &version.to_string())
    }

    fn backup_before_migration(&self, from_version: i64) -> Result<(), String> {
        let db_path = get_app_db_path()?;
        let backup_path = format!("{}.v{}.bak", db_path.display(), from_version);
        let backup = Path::new(&backup_path);
        if !backup.exists() {
            std::fs::copy(Path::new(&db_path), backup)
                .map_err(|e| format!("备份数据库失败: {}", e))?;
        }
        Ok(())
    }

    fn migrate_v1(&mut self) -> Result<(), String> {
        // pricing_overrides: 改 PK 为复合主键 (model_id, threshold)
        self.db.execute_batch(
            "CREATE TABLE IF NOT EXISTS pricing_overrides (
                model_id TEXT NOT NULL,
                threshold INTEGER NOT NULL DEFAULT 0,
                input_cost_per_million REAL NOT NULL,
                output_cost_per_million REAL NOT NULL,
                cache_read_cost_per_million REAL NOT NULL,
                cache_creation_cost_per_million REAL NOT NULL,
                updated_at INTEGER DEFAULT (strftime('%s','now')),
                PRIMARY KEY (model_id, threshold)
            );"
        ).map_err(|e| format!("创建 pricing_overrides 失败: {}", e))?;

        // 如果旧表结构是单列 PK（无 threshold 列），需要迁移
        let has_threshold = self.db
            .prepare("SELECT threshold FROM pricing_overrides LIMIT 0")
            .is_ok();
        if !has_threshold {
            self.db.execute_batch(
                "CREATE TABLE pricing_overrides_new (
                    model_id TEXT NOT NULL,
                    threshold INTEGER NOT NULL DEFAULT 0,
                    input_cost_per_million REAL NOT NULL,
                    output_cost_per_million REAL NOT NULL,
                    cache_read_cost_per_million REAL NOT NULL,
                    cache_creation_cost_per_million REAL NOT NULL,
                    updated_at INTEGER DEFAULT (strftime('%s','now')),
                    PRIMARY KEY (model_id, threshold)
                );
                INSERT INTO pricing_overrides_new
                    (model_id, threshold, input_cost_per_million, output_cost_per_million,
                     cache_read_cost_per_million, cache_creation_cost_per_million, updated_at)
                SELECT model_id, 0, input_cost_per_million, output_cost_per_million,
                       cache_read_cost_per_million, cache_creation_cost_per_million, updated_at
                FROM pricing_overrides;
                DROP TABLE pricing_overrides;
                ALTER TABLE pricing_overrides_new RENAME TO pricing_overrides;"
            ).map_err(|e| format!("迁移 pricing_overrides 失败: {}", e))?;
        }

        // time_pricing_overrides: 添加 threshold 列
        self.db.execute_batch(
            "CREATE TABLE IF NOT EXISTS time_pricing_overrides (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                model_id TEXT NOT NULL,
                start_time INTEGER NOT NULL,
                end_time INTEGER NOT NULL,
                input_cost_per_million REAL NOT NULL,
                output_cost_per_million REAL NOT NULL,
                cache_read_cost_per_million REAL NOT NULL,
                cache_creation_cost_per_million REAL NOT NULL,
                label TEXT DEFAULT '',
                threshold INTEGER NOT NULL DEFAULT 0
            );"
        ).map_err(|e| format!("创建 time_pricing_overrides 失败: {}", e))?;

        // 检查是否已有 threshold 列，没有则添加
        let has_time_threshold = self.db
            .prepare("SELECT threshold FROM time_pricing_overrides LIMIT 0")
            .is_ok();
        if !has_time_threshold {
            self.db.execute_batch(
                "ALTER TABLE time_pricing_overrides ADD COLUMN threshold INTEGER NOT NULL DEFAULT 0;"
            ).map_err(|e| format!("迁移 time_pricing_overrides 失败: {}", e))?;
        }

        self.set_schema_version(1)?;
        Ok(())
    }

    fn migrate_v2(&mut self) -> Result<(), String> {
        self.db.execute_batch(
            "CREATE TABLE IF NOT EXISTS cloud_pricing_cache (
                model_id TEXT NOT NULL,
                display_name TEXT NOT NULL,
                input_cost_per_million REAL NOT NULL,
                output_cost_per_million REAL NOT NULL,
                cache_read_cost_per_million REAL NOT NULL,
                cache_creation_cost_per_million REAL NOT NULL,
                threshold INTEGER NOT NULL DEFAULT 0,
                PRIMARY KEY (model_id, threshold)
            );

            CREATE TABLE IF NOT EXISTS cloud_time_rules (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                model_id TEXT NOT NULL,
                start_time INTEGER NOT NULL,
                end_time INTEGER NOT NULL,
                input_cost_per_million REAL NOT NULL,
                output_cost_per_million REAL NOT NULL,
                cache_read_cost_per_million REAL NOT NULL,
                cache_creation_cost_per_million REAL NOT NULL,
                label TEXT DEFAULT '',
                threshold INTEGER NOT NULL DEFAULT 0
            );"
        ).map_err(|e| format!("迁移 v2 (云端定价缓存) 失败: {}", e))?;

        self.set_schema_version(2)?;
        Ok(())
    }

    fn migrate_v3(&mut self) -> Result<(), String> {
        // cloud_pricing_cache 加 aliases 列
        let has_cloud_aliases = self.db
            .prepare("SELECT aliases FROM cloud_pricing_cache LIMIT 0")
            .is_ok();
        if !has_cloud_aliases {
            self.db.execute_batch(
                "ALTER TABLE cloud_pricing_cache ADD COLUMN aliases TEXT NOT NULL DEFAULT '';"
            ).map_err(|e| format!("迁移 v3 (cloud aliases) 失败: {}", e))?;
        }
        // pricing_overrides 加 user_aliases 列
        let has_user_aliases = self.db
            .prepare("SELECT user_aliases FROM pricing_overrides LIMIT 0")
            .is_ok();
        if !has_user_aliases {
            self.db.execute_batch(
                "ALTER TABLE pricing_overrides ADD COLUMN user_aliases TEXT NOT NULL DEFAULT '';"
            ).map_err(|e| format!("迁移 v3 (user aliases) 失败: {}", e))?;
        }

        self.set_schema_version(3)?;
        Ok(())
    }

    fn migrate_v4(&mut self) -> Result<(), String> {
        // 新建 model_aliases 独立表，将别名与定价覆盖解耦
        self.db.execute_batch(
            "CREATE TABLE IF NOT EXISTS model_aliases (
                model_id TEXT NOT NULL,
                alias TEXT NOT NULL,
                PRIMARY KEY (model_id, alias)
            );"
        ).map_err(|e| format!("迁移 v4 (model_aliases) 失败: {}", e))?;
        // 迁移已有数据：从 pricing_overrides 读取逗号分隔的 user_aliases，逐个插入新表
        let existing: Vec<(String, String)> = {
            let mut stmt = self.db
                .prepare("SELECT model_id, user_aliases FROM pricing_overrides WHERE user_aliases != ''")
                .map_err(|e| format!("迁移 v4 查询失败: {}", e))?;
            let mut rows = stmt.query([]).map_err(|e| format!("迁移 v4 查询失败: {}", e))?;
            let mut pairs = Vec::new();
            while let Some(row) = rows.next().map_err(|e| format!("迁移 v4 查询失败: {}", e))? {
                let model_id: String = row.get(0).map_err(|e| format!("迁移 v4 读取失败: {}", e))?;
                let aliases_str: String = row.get(1).map_err(|e| format!("迁移 v4 读取失败: {}", e))?;
                pairs.push((model_id, aliases_str));
            }
            pairs
        };
        let mut insert = self.db
            .prepare("INSERT OR IGNORE INTO model_aliases (model_id, alias) VALUES (?, ?)")
            .map_err(|e| format!("迁移 v4 准备插入失败: {}", e))?;
        for (model_id, aliases_str) in existing {
            for alias in aliases_str.split(',').map(|s| s.trim().to_string()).filter(|s| !s.is_empty()) {
                insert.execute(params![model_id, alias])
                    .map_err(|e| format!("迁移 v4 插入失败: {}", e))?;
            }
        }
        self.set_schema_version(4)?;
        Ok(())
    }

    fn migrate_v5(&mut self) -> Result<(), String> {
        // 先添加 source 列（0.5.1 的 session_titles 没有此列）
        self.db.execute_batch("ALTER TABLE session_titles ADD COLUMN source TEXT NOT NULL DEFAULT ''")
            .map_err(|e| format!("迁移 v5 添加 source 列失败: {}", e))?;
        // 清空旧标题缓存，触发按新 source 逻辑重新拉取
        self.db.execute_batch("DELETE FROM session_titles")
            .map_err(|e| format!("迁移 v5 清空标题缓存失败: {}", e))?;
        self.set_schema_version(5)?;
        Ok(())
    }

    fn migrate_v6(&mut self) -> Result<(), String> {
        // cloud_pricing_cache 加 no_cache_support 列
        let has_no_cache = self.db
            .prepare("SELECT no_cache_support FROM cloud_pricing_cache LIMIT 0")
            .is_ok();
        if !has_no_cache {
            self.db.execute_batch(
                "ALTER TABLE cloud_pricing_cache ADD COLUMN no_cache_support INTEGER NOT NULL DEFAULT 0;"
            ).map_err(|e| format!("迁移 v6 (no_cache_support) 失败: {}", e))?;
        }
        self.set_schema_version(6)?;
        Ok(())
    }

    fn migrate_v7(&mut self) -> Result<(), String> {
        self.db.execute_batch(
            "CREATE TABLE IF NOT EXISTS sessions (
                session_id TEXT PRIMARY KEY,
                project_dir TEXT NOT NULL DEFAULT '',
                title TEXT NOT NULL DEFAULT '',
                source TEXT NOT NULL DEFAULT ''
            );"
        ).map_err(|e| format!("迁移 v7 (sessions 表) 失败: {}", e))?;
        self.set_schema_version(7)?;
        Ok(())
    }

    fn migrate_v8(&mut self) -> Result<(), String> {
        self.db.execute_batch(
            "CREATE TABLE IF NOT EXISTS tasks (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                title TEXT NOT NULL,
                description TEXT NOT NULL DEFAULT '',
                status TEXT NOT NULL DEFAULT 'todo'
                    CHECK (status IN ('todo','in_progress','done','archived')),
                created_at INTEGER NOT NULL DEFAULT (strftime('%s','now')),
                updated_at INTEGER NOT NULL DEFAULT (strftime('%s','now'))
            );

            CREATE TABLE IF NOT EXISTS task_sessions (
                task_id INTEGER NOT NULL,
                session_id TEXT NOT NULL,
                source TEXT NOT NULL DEFAULT '',
                project_dir TEXT NOT NULL DEFAULT '',
                title TEXT NOT NULL DEFAULT '',
                added_at INTEGER NOT NULL DEFAULT (strftime('%s','now')),
                PRIMARY KEY (task_id, session_id, source),
                FOREIGN KEY (task_id) REFERENCES tasks(id) ON DELETE CASCADE
            );

            CREATE INDEX IF NOT EXISTS idx_task_sessions_task ON task_sessions(task_id);"
        ).map_err(|e| format!("迁移 v8 (tasks/task_sessions 表) 失败: {}", e))?;
        self.set_schema_version(8)?;
        Ok(())
    }

    fn migrate_v9(&mut self) -> Result<(), String> {
        let has_family = self.db
            .prepare("SELECT family FROM cloud_pricing_cache LIMIT 0")
            .is_ok();
        if !has_family {
            self.db.execute_batch(
                "ALTER TABLE cloud_pricing_cache ADD COLUMN family TEXT NOT NULL DEFAULT '';"
            ).map_err(|e| format!("迁移 v9 (cloud family) 失败: {}", e))?;
        }
        self.set_schema_version(9)?;
        Ok(())
    }

    fn migrate_v10(&mut self) -> Result<(), String> {
        let add_col = |table: &str| -> Result<(), String> {
            let has = self.db
                .prepare(&format!("SELECT daily_slots FROM {} LIMIT 0", table))
                .is_ok();
            if !has {
                self.db.execute_batch(&format!(
                    "ALTER TABLE {} ADD COLUMN daily_slots TEXT NOT NULL DEFAULT '[]';",
                    table
                )).map_err(|e| format!("迁移 v10 ({}.daily_slots) 失败: {}", table, e))?;
            }
            Ok(())
        };
        add_col("pricing_overrides")?;
        add_col("time_pricing_overrides")?;
        add_col("cloud_pricing_cache")?;
        add_col("cloud_time_rules")?;
        self.set_schema_version(10)?;
        Ok(())
    }

    /// v11: DSH 等本地会话源的通用扫描入库表
    fn migrate_v11(&mut self) -> Result<(), String> {
        self.db.execute_batch(
            "CREATE TABLE IF NOT EXISTS session_request_logs (
                request_id TEXT PRIMARY KEY,
                source TEXT NOT NULL DEFAULT '',
                session_id TEXT NOT NULL DEFAULT '',
                model TEXT NOT NULL DEFAULT '',
                provider_id TEXT NOT NULL DEFAULT '',
                input_tokens INTEGER NOT NULL DEFAULT 0,
                output_tokens INTEGER NOT NULL DEFAULT 0,
                cache_read INTEGER NOT NULL DEFAULT 0,
                cache_creation INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL,
                latency INTEGER NOT NULL DEFAULT 0,
                first_token_latency INTEGER NOT NULL DEFAULT 0
            );
            CREATE INDEX IF NOT EXISTS idx_srl_source_created ON session_request_logs(source, created_at);
            CREATE INDEX IF NOT EXISTS idx_srl_source  ON session_request_logs(source);
            CREATE INDEX IF NOT EXISTS idx_srl_created ON session_request_logs(created_at);
            CREATE INDEX IF NOT EXISTS idx_srl_model   ON session_request_logs(model);
            CREATE INDEX IF NOT EXISTS idx_srl_session ON session_request_logs(session_id);

            CREATE TABLE IF NOT EXISTS session_log_sync (
                file_path TEXT PRIMARY KEY,
                source TEXT NOT NULL DEFAULT '',
                last_modified INTEGER NOT NULL,
                last_line_offset INTEGER NOT NULL DEFAULT 0,
                last_synced_at INTEGER NOT NULL
            );",
        )
        .map_err(|e| format!("迁移 v11 (session_request_logs/session_log_sync) 失败: {}", e))?;
        self.set_schema_version(11)?;
        Ok(())
    }

    /// v12: 数据源标识规范化——source/provider_id 统一为 canonical 名
    /// （'dsh'→'DSH'、'minimax'→'MiniMax'，与 DbType::label 对齐）。
    /// request_id 主键前缀同步迁移（scanner 以 "{source}:" 生成主键），
    /// 否则游标丢失触发重扫时同一消息会以两种前缀并存，绕过去重造成双计。
    fn migrate_v12(&mut self) -> Result<(), String> {
        self.db.execute_batch(
            "UPDATE session_request_logs SET source = 'DSH', provider_id = 'DSH' WHERE source = 'dsh';
             UPDATE session_log_sync SET source = 'DSH' WHERE source = 'dsh';
             UPDATE session_request_logs SET source = 'MiniMax', provider_id = 'MiniMax' WHERE source = 'minimax';
             UPDATE session_log_sync SET source = 'MiniMax' WHERE source = 'minimax';
             -- GLOB 为大小写敏感匹配:避免 LIKE 对 ASCII 不敏感导致
             -- 已规范化的 'DSH:x' 再次被切片成 'DSH::x'
             UPDATE session_request_logs SET request_id = 'DSH:' || substr(request_id, 5)
               WHERE request_id GLOB 'dsh:*';
             UPDATE session_request_logs SET request_id = 'MiniMax:' || substr(request_id, 9)
               WHERE request_id GLOB 'minimax:*';",
        )
        .map_err(|e| format!("迁移 v12 (数据源标识规范化) 失败: {}", e))?;
        self.set_schema_version(12)?;
        Ok(())
    }

    /// v13: session_request_logs 增加 latency 列（毫秒），
    /// 支持扫描型数据源保留延迟字段（如 Proma 的 durationMs）
    fn migrate_v13(&mut self) -> Result<(), String> {
        let has_col = self
            .db
            .query_row(
                "SELECT COUNT(*) > 0 FROM pragma_table_info('session_request_logs') WHERE name='latency'",
                [],
                |row| row.get::<_, bool>(0),
            )
            .map_err(|e| format!("检查 session_request_logs 列失败: {}", e))?;
        if !has_col {
            self.db
                .execute_batch("ALTER TABLE session_request_logs ADD COLUMN latency INTEGER NOT NULL DEFAULT 0;")
                .map_err(|e| format!("迁移 v13 (session_request_logs.latency) 失败: {}", e))?;
        }
        self.set_schema_version(13)?;
        Ok(())
    }

    /// v14: session_request_logs 增加 first_token_latency 列（毫秒），
    /// 并清空 Antigravity 缓存记录与扫描游标以触发重新完整扫描，
    /// 修复历史数据中错误的几毫秒延迟与缺失的首字耗时。
    fn migrate_v14(&mut self) -> Result<(), String> {
        let has_col = self
            .db
            .query_row(
                "SELECT COUNT(*) > 0 FROM pragma_table_info('session_request_logs') WHERE name='first_token_latency'",
                [],
                |row| row.get::<_, bool>(0),
            )
            .map_err(|e| format!("检查 session_request_logs 列失败: {}", e))?;
        if !has_col {
            self.db
                .execute_batch(
                    "ALTER TABLE session_request_logs ADD COLUMN first_token_latency INTEGER NOT NULL DEFAULT 0;
                     DELETE FROM session_request_logs WHERE source = 'Antigravity';
                     DELETE FROM session_log_sync WHERE source = 'Antigravity';",
                )
                .map_err(|e| format!("迁移 v14 (session_request_logs.first_token_latency) 失败: {}", e))?;
        }
        self.set_schema_version(14)?;
        Ok(())
    }

    /// v15: MiniMax 数据源升级为直读 SQLite (local_runtime_message_rows)，
    /// 清空旧的 JSONL 扫描记录与旧文件游标以触发全新的完整扫描，
    /// 解决主键格式不兼容问题并导入请求耗时 (latency) 与首字耗时 (first_token_latency)。
    fn migrate_v15(&mut self) -> Result<(), String> {
        self.db
            .execute_batch(
                "DELETE FROM session_request_logs WHERE source = 'MiniMax';
                 DELETE FROM session_log_sync WHERE source = 'MiniMax';",
            )
            .map_err(|e| format!("迁移 v15 (MiniMax 数据源重置) 失败: {}", e))?;
        self.set_schema_version(15)?;
        Ok(())
    }

    /// v16: 清理 MiniMax 数据源在 v15 之后误入的"非 LLM 调用"脏数据。
    ///
    /// v15 升级后直读 SQLite 时，过滤条件只看 token 字段是否非零，导致 MiniMax Code
    /// 在 assistant 行写入的累计 `context_usage`（如 18718 这种）被当作单次请求消耗。
    /// 这类行无 `usage.request_duration_ms`，可用 latency=0 识别。v16 同时清掉游标，
    /// 让新过滤条件（必须 request_duration_ms>0）下的扫描器重新导入真实记录。
    fn migrate_v16(&mut self) -> Result<(), String> {
        self.db
            .execute_batch(
                "DELETE FROM session_request_logs WHERE source = 'MiniMax' AND latency = 0;
                 DELETE FROM session_log_sync WHERE source = 'MiniMax';",
            )
            .map_err(|e| format!("迁移 v16 (MiniMax 脏数据清理) 失败: {}", e))?;
        self.set_schema_version(16)?;
        Ok(())
    }


    fn migrate_v17(&mut self) -> Result<(), String> {
        if self.db.prepare("SELECT alias_patterns FROM cloud_pricing_cache LIMIT 0").is_err() {
            self.db.execute_batch(
                "ALTER TABLE cloud_pricing_cache ADD COLUMN alias_patterns TEXT NOT NULL DEFAULT '[]';"
            ).map_err(|e| format!("迁移 v17 (模型别名正则) 失败: {}", e))?;
        }
        // Do not mark the cache complete until a full table has been downloaded.
        self.set_schema_version(17)
    }

    /// v18: 新建 Antigravity 占位符映射表 antigravity_model_map，
    /// 并清空 Antigravity 同步游标以触发重扫补采历史压缩（CHECKPOINT）用量。
    fn migrate_v18(&mut self) -> Result<(), String> {
        self.db
            .execute_batch(
                "CREATE TABLE IF NOT EXISTS antigravity_model_map (
                    placeholder TEXT PRIMARY KEY,
                    model_id TEXT NOT NULL,
                    updated_at INTEGER NOT NULL DEFAULT (strftime('%s','now'))
                );
                DELETE FROM session_log_sync WHERE source = 'Antigravity';",
            )
            .map_err(|e| format!("迁移 v18 (antigravity_model_map) 失败: {}", e))?;
        self.set_schema_version(18)
    }

    /// 迁移 v19：会话模块重构 + 彻底清理任务与旧 session_titles 表。
    /// - `sessions` 表幂等补齐 `db_type` / `client_type` / `project_kind` / `updated_at`
    /// - 回填存量 `sessions.source` 到规范 `(db_type, client_type, project_kind)`，并清除 `not_found` 占位行
    /// - 删除不再使用的 `session_titles`、`task_sessions`、`tasks` 表
    fn migrate_v19(&mut self) -> Result<(), String> {
        let existing_cols: std::collections::HashSet<String> = {
            let mut stmt = self
                .db
                .prepare("PRAGMA table_info(sessions)")
                .map_err(|e| format!("读取 sessions 列信息失败: {}", e))?;
            let rows = stmt
                .query_map([], |row| row.get::<_, String>(1))
                .map_err(|e| format!("读取 sessions 列名失败: {}", e))?;
            rows.filter_map(|r| r.ok()).collect()
        };

        let alter_cols = [
            ("db_type", "ALTER TABLE sessions ADD COLUMN db_type TEXT NOT NULL DEFAULT ''"),
            ("client_type", "ALTER TABLE sessions ADD COLUMN client_type TEXT NOT NULL DEFAULT ''"),
            ("project_kind", "ALTER TABLE sessions ADD COLUMN project_kind TEXT NOT NULL DEFAULT 'none'"),
            ("updated_at", "ALTER TABLE sessions ADD COLUMN updated_at INTEGER NOT NULL DEFAULT 0"),
        ];
        for (col, sql) in alter_cols {
            if !existing_cols.contains(col) {
                self.db
                    .execute_batch(sql)
                    .map_err(|e| format!("迁移 v19 添加 sessions.{} 列失败: {}", col, e))?;
            }
        }

        // 回填存量 sessions 行到规范字段
        self.db
            .execute_batch(
                "DELETE FROM sessions WHERE source = 'not_found';

                UPDATE sessions
                SET db_type = CASE
                        WHEN db_type <> '' THEN db_type
                        WHEN source IN ('claudecode', 'claude', 'codex', 'grokbuild') THEN 'CCS'
                        WHEN source = 'opencode' THEN 'OpenCode'
                        WHEN source IN ('kimi', 'Kimi') THEN 'Kimi'
                        WHEN source IN ('pi', 'PI') THEN 'PI'
                        WHEN source IN ('dsh', 'DSH') THEN 'DSH'
                        WHEN source IN ('proma', 'Proma') THEN 'Proma'
                        WHEN source IN ('zcode', 'ZCode') THEN 'ZCode'
                        WHEN source IN ('minimax', 'MiniMax') THEN 'MiniMax'
                        WHEN source IN ('antigravity', 'Antigravity') THEN 'Antigravity'
                        ELSE ''
                    END,
                    client_type = CASE
                        WHEN client_type <> '' THEN client_type
                        WHEN source IN ('claudecode', 'claude') THEN 'claude'
                        WHEN source = 'codex' THEN 'codex'
                        WHEN source = 'grokbuild' THEN 'grokbuild'
                        WHEN source = 'opencode' THEN 'opencode'
                        WHEN source IN ('kimi', 'Kimi') THEN 'kimi'
                        WHEN source IN ('pi', 'PI') THEN 'pi'
                        WHEN source IN ('dsh', 'DSH') THEN 'dsh'
                        WHEN source IN ('proma', 'Proma') THEN 'proma'
                        WHEN source IN ('zcode', 'ZCode') THEN 'zcode'
                        WHEN source IN ('minimax', 'MiniMax') THEN 'minimax'
                        WHEN source IN ('antigravity', 'Antigravity') THEN 'antigravity'
                        ELSE ''
                    END,
                    project_kind = CASE
                        WHEN project_kind <> 'none' THEN project_kind
                        WHEN project_dir = '' THEN 'none'
                        WHEN source IN ('proma', 'Proma') THEN 'workspace'
                        WHEN source IN ('claudecode', 'claude', 'codex', 'grokbuild', 'opencode', 'kimi', 'Kimi', 'pi', 'PI', 'dsh', 'DSH') THEN 'local_path'
                        ELSE 'none'
                    END,
                    updated_at = CASE
                        WHEN updated_at > 0 THEN updated_at
                        ELSE strftime('%s','now')
                    END;

                DROP TABLE IF EXISTS session_titles;
                DROP TABLE IF EXISTS task_sessions;
                DROP TABLE IF EXISTS tasks;",
            )
            .map_err(|e| format!("迁移 v19 回填 sessions 与清理旧表失败: {}", e))?;

        self.set_schema_version(19)
    }

    /// 迁移 v20：`sessions` 表增加 `parent_session_id` 与 `agent_name`，
    /// 支持子代理会话（如 Antigravity subagent / swarm worker）归并到父会话统计与展示。
    fn migrate_v20(&mut self) -> Result<(), String> {
        let existing_cols: std::collections::HashSet<String> = {
            let mut stmt = self
                .db
                .prepare("PRAGMA table_info(sessions)")
                .map_err(|e| format!("读取 sessions 列信息失败: {}", e))?;
            let rows = stmt
                .query_map([], |row| row.get::<_, String>(1))
                .map_err(|e| format!("读取 sessions 列名失败: {}", e))?;
            rows.filter_map(|r| r.ok()).collect()
        };

        let alter_cols = [
            ("parent_session_id", "ALTER TABLE sessions ADD COLUMN parent_session_id TEXT NOT NULL DEFAULT ''"),
            ("agent_name", "ALTER TABLE sessions ADD COLUMN agent_name TEXT NOT NULL DEFAULT ''"),
        ];
        for (col, sql) in alter_cols {
            if !existing_cols.contains(col) {
                self.db
                    .execute_batch(sql)
                    .map_err(|e| format!("迁移 v20 添加 sessions.{} 列失败: {}", col, e))?;
            }
        }
        self.db
            .execute_batch(
                "CREATE INDEX IF NOT EXISTS idx_sessions_parent ON sessions(parent_session_id);",
            )
            .map_err(|e| format!("迁移 v20 创建 parent 索引失败: {}", e))?;

        self.set_schema_version(20)
    }

    // ========== 设置管理 ==========

    pub fn get_setting(&self, key: &str) -> Option<String> {
        self.db
            .query_row(
                "SELECT value FROM settings WHERE key = ?",
                params![key],
                |row| row.get(0),
            )
            .ok()
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<(), String> {
        self.db
            .execute(
                "INSERT OR REPLACE INTO settings (key, value, updated_at) VALUES (?, ?, strftime('%s','now'))",
                params![key, value],
            )
            .map_err(|e| format!("保存设置失败: {}", e))?;
        Ok(())
    }

    // ========== 本地会话源扫描入库(session_request_logs / session_log_sync)==========
    //
    // 通用表,带 source 列区分来源('dsh' / 未来其他本地会话源)。
    // 写入走 AppDbService(Mutex 保护);读取侧(各 SourceService)用只读连接打开同一库(WAL 并发读)。

    /// 暴露内部连接,供 scanner 在一个 unchecked_transaction 内绑定"插入新行 + 推进游标"为原子提交。
    pub fn conn(&self) -> &Connection {
        &self.db
    }

    /// 查询某来源某文件的增量扫描游标 (last_modified 纳秒, last_line_offset 行号);无记录返回 None。
    pub fn get_session_log_sync_state(&self, source: &str, file_path: &str) -> Option<(i64, i64)> {
        self.db
            .query_row(
                "SELECT last_modified, last_line_offset FROM session_log_sync
                 WHERE file_path = ? AND source = ?",
                params![file_path, source],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
            )
            .ok()
    }

    /// 插入一条会话请求日志(主键 request_id 去重)。返回是否实际写入/更新。
    /// 接收已开事务的连接,供 scanner 批量提交。
    ///
    /// 冲突时按四维 token 总和"取更大者"更新（复刻 Proma 分片快照
    /// 取最大语义）；对 request_id 唯一的源(DSH/MiniMax)行为等同 IGNORE。
    pub fn insert_session_log_on_conn(
        conn: &Connection,
        source: &str,
        request_id: &str,
        session_id: &str,
        model: &str,
        provider_id: &str,
        input_tokens: i64,
        output_tokens: i64,
        cache_read: i64,
        cache_creation: i64,
        created_at: i64,
        latency: i64,
        first_token_latency: i64,
    ) -> Result<bool, String> {
        let changed = conn
            .execute(
                "INSERT INTO session_request_logs
                    (request_id, source, session_id, model, provider_id,
                     input_tokens, output_tokens, cache_read, cache_creation, created_at, latency, first_token_latency)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT(request_id) DO UPDATE SET
                   input_tokens = excluded.input_tokens,
                   output_tokens = excluded.output_tokens,
                   cache_read = excluded.cache_read,
                   cache_creation = excluded.cache_creation,
                   latency = excluded.latency,
                   first_token_latency = excluded.first_token_latency
                 WHERE (excluded.input_tokens + excluded.output_tokens + excluded.cache_read + excluded.cache_creation)
                     > (session_request_logs.input_tokens + session_request_logs.output_tokens
                        + session_request_logs.cache_read + session_request_logs.cache_creation)",
                params![
                    request_id,
                    source,
                    session_id,
                    model,
                    provider_id,
                    input_tokens,
                    output_tokens,
                    cache_read,
                    cache_creation,
                    created_at,
                    latency,
                    first_token_latency
                ],
            )
            .map_err(|e| format!("插入会话日志失败: {}", e))?;
        Ok(changed > 0)
    }

    /// 更新某来源某文件的增量扫描游标。接收已开事务的连接。
    pub fn update_session_log_sync_on_conn(
        conn: &Connection,
        source: &str,
        file_path: &str,
        last_modified: i64,
        last_offset: i64,
    ) -> Result<(), String> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        conn.execute(
            "INSERT OR REPLACE INTO session_log_sync
                (file_path, source, last_modified, last_line_offset, last_synced_at)
             VALUES (?, ?, ?, ?, ?)",
            params![file_path, source, last_modified, last_offset, now],
        )
        .map_err(|e| format!("更新同步状态失败: {}", e))?;
        Ok(())
    }

    /// 统计某来源已入库的记录数。
    pub fn get_session_log_count(&self, source: &str) -> Result<i64, String> {
        self.db
            .query_row(
                "SELECT COUNT(*) FROM session_request_logs WHERE source = ?",
                params![source],
                |row| row.get(0),
            )
            .map_err(|e| format!("查询会话日志数量失败: {}", e))
    }

    /// 读取持久化的 Antigravity 占位符 → 真实模型 ID 映射表。
    pub fn load_antigravity_model_map(&self) -> Result<HashMap<String, String>, String> {
        let mut stmt = self
            .db
            .prepare("SELECT placeholder, model_id FROM antigravity_model_map")
            .map_err(|e| format!("查询 Antigravity 模型映射失败: {}", e))?;
        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|e| format!("查询 Antigravity 模型映射失败: {}", e))?;
        let mut out = HashMap::new();
        for row in rows {
            let (placeholder, model_id) =
                row.map_err(|e| format!("读取 Antigravity 模型映射失败: {}", e))?;
            out.insert(placeholder, model_id);
        }
        Ok(out)
    }

    /// 批量写入 Antigravity 占位符 → 真实模型 ID 映射。
    ///
    /// - `overwrite = true`：用于来自真实 `chatModel` 的观测，更新已变更的模型名；
    /// - `overwrite = false`：用于内置种子字典初始化，不覆盖运行期已观测到的最新映射。
    /// 返回实际新增或变更的条数。
    pub fn upsert_antigravity_model_map_on_conn<K: AsRef<str>, V: AsRef<str>>(
        conn: &Connection,
        entries: &[(K, V)],
        overwrite: bool,
    ) -> Result<usize, String> {
        if entries.is_empty() {
            return Ok(0);
        }
        let sql = if overwrite {
            "INSERT INTO antigravity_model_map (placeholder, model_id, updated_at)
             VALUES (?1, ?2, strftime('%s','now'))
             ON CONFLICT(placeholder) DO UPDATE SET
               model_id = excluded.model_id,
               updated_at = strftime('%s','now')
             WHERE antigravity_model_map.model_id <> excluded.model_id"
        } else {
            "INSERT OR IGNORE INTO antigravity_model_map (placeholder, model_id, updated_at)
             VALUES (?1, ?2, strftime('%s','now'))"
        };
        let mut stmt = conn
            .prepare(sql)
            .map_err(|e| format!("准备写入 Antigravity 模型映射失败: {}", e))?;
        let mut changed = 0usize;
        for (placeholder, model_id) in entries {
            let p = placeholder.as_ref().trim();
            let m = model_id.as_ref().trim();
            if p.is_empty() || m.is_empty() || p == m {
                continue;
            }
            changed += stmt
                .execute(params![p, m])
                .map_err(|e| format!("写入 Antigravity 模型映射失败: {}", e))?;
        }
        Ok(changed)
    }

    /// 用当前映射表回刷历史上因未命中字典而保留了占位符原 ID 的 Antigravity 记录。
    /// 仅更新仍等于占位符的行，不动已解析为真实模型 ID 的行。
    pub fn backfill_antigravity_model_ids_on_conn(conn: &Connection) -> Result<usize, String> {
        conn.execute(
            "UPDATE session_request_logs
             SET model = (
                 SELECT m.model_id
                 FROM antigravity_model_map m
                 WHERE m.placeholder = session_request_logs.model
             )
             WHERE source = 'Antigravity'
               AND EXISTS (
                   SELECT 1
                   FROM antigravity_model_map m
                   WHERE m.placeholder = session_request_logs.model
                     AND m.model_id <> session_request_logs.model
               )",
            [],
        )
        .map_err(|e| format!("回刷 Antigravity 历史模型名失败: {}", e))
    }

    /// 合并内置 Antigravity 模型种子字典并回刷历史上仍保留占位符原 ID 的记录。
    pub fn sync_antigravity_seed_model_map(&self) -> Result<usize, String> {
        let tx = self
            .db
            .unchecked_transaction()
            .map_err(|e| format!("开启 Antigravity 映射同步事务失败: {}", e))?;
        Self::upsert_antigravity_model_map_on_conn(
            &tx,
            crate::services::antigravity_scanner::DEFAULT_MODEL_MAP,
            false,
        )?;
        let updated = Self::backfill_antigravity_model_ids_on_conn(&tx)?;
        tx.commit()
            .map_err(|e| format!("提交 Antigravity 映射同步事务失败: {}", e))?;
        Ok(updated)
    }

    /// 清空某来源的全部入库数据与同步游标。
    pub fn clear_session_logs(&self, source: &str) -> Result<(), String> {
        let tx = self
            .db
            .unchecked_transaction()
            .map_err(|e| format!("开启事务失败: {}", e))?;
        tx.execute(
            "DELETE FROM session_request_logs WHERE source = ?",
            params![source],
        )
        .map_err(|e| format!("清理会话日志失败: {}", e))?;
        tx.execute(
            "DELETE FROM session_log_sync WHERE source = ?",
            params![source],
        )
        .map_err(|e| format!("清理同步状态失败: {}", e))?;
        tx.commit()
            .map_err(|e| format!("提交清理失败: {}", e))?;
        Ok(())
    }

    // ========== 定价覆盖 CRUD ==========

    /// 将历史名称迁移到规范 ID。只改应用自有库，所有解析先完成再事务写入。
    pub fn normalize_pricing_model_ids(
        &self,
        resolver: &ModelResolver,
        alias_owners: &HashMap<String, String>,
    ) -> Result<(), String> {
        let mut stmt = self.db.prepare(
            "SELECT model_id FROM pricing_overrides UNION SELECT model_id FROM time_pricing_overrides ORDER BY model_id",
        ).map_err(|e| e.to_string())?;
        let ids = stmt.query_map([], |row| row.get::<_, String>(0))
            .map_err(|e| e.to_string())?
            .collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())?;
        let mut moves = Vec::new();
        for old in ids {
            if let Some(canonical) = resolver.resolve(&old)? {
                if old != canonical {
                    // Unknown user owners may themselves be another alias. Never move
                    // stored rows through a chain/cycle: that can overwrite custom models.
                    if resolver.resolve(&canonical)?.is_some_and(|target| target != canonical) {
                        return Err(format!("模型别名归属存在链式或循环引用: {} → {}", old, canonical));
                    }
                    moves.push((old, canonical));
                }
            }
        }
        let mut alias_moves: Vec<_> = alias_owners.iter().filter(|(old, canonical)| old != canonical).collect();
        alias_moves.sort_by(|a, b| a.0.cmp(b.0));
        if moves.is_empty() && alias_moves.is_empty() { return Ok(()); }
        let tx = self.db.unchecked_transaction().map_err(|e| e.to_string())?;
        for (old, canonical) in &moves {
            // 每个档位保留较新的价格及峰谷；同秒优先现有规范键，其余按旧键字典序。
            tx.execute(
                "INSERT INTO pricing_overrides
                    (model_id, threshold, input_cost_per_million, output_cost_per_million,
                     cache_read_cost_per_million, cache_creation_cost_per_million, updated_at, daily_slots)
                 SELECT ?, threshold, input_cost_per_million, output_cost_per_million,
                        cache_read_cost_per_million, cache_creation_cost_per_million, updated_at, daily_slots
                 FROM pricing_overrides WHERE model_id = ?
                 ON CONFLICT(model_id, threshold) DO UPDATE SET
                    input_cost_per_million = excluded.input_cost_per_million,
                    output_cost_per_million = excluded.output_cost_per_million,
                    cache_read_cost_per_million = excluded.cache_read_cost_per_million,
                    cache_creation_cost_per_million = excluded.cache_creation_cost_per_million,
                    updated_at = excluded.updated_at, daily_slots = excluded.daily_slots
                 WHERE COALESCE(excluded.updated_at, 0) > COALESCE(pricing_overrides.updated_at, 0)",
                params![canonical, old],
            ).map_err(|e| e.to_string())?;
            tx.execute("DELETE FROM pricing_overrides WHERE model_id = ?", params![old])
                .map_err(|e| e.to_string())?;
            tx.execute("UPDATE time_pricing_overrides SET model_id = ? WHERE model_id = ?", params![canonical, old])
                .map_err(|e| e.to_string())?;
            // 相同时间范围和档位保留最新 id；其他范围/档位及其 id 保留。
            tx.execute(
                "DELETE FROM time_pricing_overrides WHERE model_id = ? AND id NOT IN
                 (SELECT MAX(id) FROM time_pricing_overrides WHERE model_id = ? GROUP BY start_time, end_time, threshold)",
                params![canonical, canonical],
            ).map_err(|e| e.to_string())?;
        }
        for (old, canonical) in alias_moves {
            tx.execute(
                "INSERT OR IGNORE INTO model_aliases (model_id, alias) SELECT ?, alias FROM model_aliases WHERE model_id = ?",
                params![canonical, old],
            ).map_err(|e| e.to_string())?;
            tx.execute("DELETE FROM model_aliases WHERE model_id = ?", params![old])
                .map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())
    }

    pub fn get_all_overrides(&self) -> Result<Vec<PricingOverride>, String> {
        let mut stmt = self
            .db
            .prepare("SELECT * FROM pricing_overrides ORDER BY model_id, threshold")
            .map_err(|e| format!("查询定价覆盖失败: {}", e))?;

        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, String>("model_id")?,
                    row.get::<_, i64>("threshold")?,
                    row.get::<_, f64>("input_cost_per_million")?,
                    row.get::<_, f64>("output_cost_per_million")?,
                    row.get::<_, f64>("cache_read_cost_per_million")?,
                    row.get::<_, f64>("cache_creation_cost_per_million")?,
                    row.get::<_, i64>("updated_at")?,
                    row.get::<_, Option<String>>("daily_slots")?,
                ))
            })
            .map_err(|e| format!("查询定价覆盖失败: {}", e))?;

        let mut map: HashMap<String, PricingOverride> = HashMap::new();
        for row in rows {
            let (model_id, threshold, inp, out, cr, cc, updated_at, daily_raw) =
                row.map_err(|e| format!("读取定价覆盖失败: {}", e))?;
            let slots = parse_daily_slots(daily_raw);
            let entry = map.entry(model_id.clone()).or_insert_with(|| PricingOverride {
                model_id: model_id.clone(),
                input_cost_per_million: inp,
                output_cost_per_million: out,
                cache_read_cost_per_million: cr,
                cache_creation_cost_per_million: cc,
                updated_at,
                context_tiers: Vec::new(),
                daily_slots: if threshold == 0 { slots.clone() } else { Vec::new() },
            });
            if threshold == 0 {
                entry.daily_slots = slots;
            } else if threshold > 0 {
                entry.context_tiers.push(ContextTier {
                    id: None,
                    threshold,
                    input_cost_per_million: inp,
                    output_cost_per_million: out,
                    cache_read_cost_per_million: cr,
                    cache_creation_cost_per_million: cc,
                    daily_slots: slots,
                });
            }
        }

        let mut result: Vec<PricingOverride> = map.into_values().collect();
        result.sort_by(|a, b| a.model_id.cmp(&b.model_id));
        Ok(result)
    }

    pub fn save_override(
        &self,
        model_id: &str,
        input_cost: f64,
        output_cost: f64,
        cache_read_cost: f64,
        cache_creation_cost: f64,
    ) -> Result<(), String> {
        let existing = self.get_override_daily_slots(model_id, 0);
        self.save_override_with_slots(model_id, input_cost, output_cost, cache_read_cost, cache_creation_cost, &existing)
    }

    fn get_override_daily_slots(&self, model_id: &str, threshold: i64) -> Vec<DailySlot> {
        self.db
            .query_row(
                "SELECT daily_slots FROM pricing_overrides WHERE model_id = ? AND threshold = ?",
                params![model_id, threshold],
                |row| Ok(parse_daily_slots(row.get::<_, Option<String>>(0)?)),
            )
            .unwrap_or_default()
    }

    pub fn save_override_with_slots(
        &self,
        model_id: &str,
        input_cost: f64,
        output_cost: f64,
        cache_read_cost: f64,
        cache_creation_cost: f64,
        daily_slots: &[DailySlot],
    ) -> Result<(), String> {
        let slots_json = serialize_daily_slots(daily_slots);
        self.db
            .execute(
                "INSERT OR REPLACE INTO pricing_overrides
                    (model_id, threshold, input_cost_per_million, output_cost_per_million,
                     cache_read_cost_per_million, cache_creation_cost_per_million, updated_at, daily_slots)
                 VALUES (?, 0, ?, ?, ?, ?, strftime('%s','now'), ?)",
                params![model_id, input_cost, output_cost, cache_read_cost, cache_creation_cost, slots_json],
            )
            .map_err(|e| format!("保存定价覆盖失败: {}", e))?;
        Ok(())
    }

    pub fn save_override_tier(
        &self,
        model_id: &str,
        threshold: i64,
        input_cost: f64,
        output_cost: f64,
        cache_read_cost: f64,
        cache_creation_cost: f64,
    ) -> Result<(), String> {
        self.save_override_tier_with_slots(model_id, threshold, input_cost, output_cost, cache_read_cost, cache_creation_cost, &[])
    }

    pub fn save_override_tier_with_slots(
        &self,
        model_id: &str,
        threshold: i64,
        input_cost: f64,
        output_cost: f64,
        cache_read_cost: f64,
        cache_creation_cost: f64,
        daily_slots: &[DailySlot],
    ) -> Result<(), String> {
        let slots_json = serialize_daily_slots(daily_slots);
        self.db
            .execute(
                "INSERT OR REPLACE INTO pricing_overrides
                    (model_id, threshold, input_cost_per_million, output_cost_per_million,
                     cache_read_cost_per_million, cache_creation_cost_per_million, updated_at, daily_slots)
                 VALUES (?, ?, ?, ?, ?, ?, strftime('%s','now'), ?)",
                params![model_id, threshold, input_cost, output_cost, cache_read_cost, cache_creation_cost, slots_json],
            )
            .map_err(|e| format!("保存上下文档位失败: {}", e))?;
        Ok(())
    }

    pub fn delete_override_tier(
        &self,
        model_id: &str,
        threshold: i64,
    ) -> Result<(), String> {
        self.db
            .execute(
                "DELETE FROM pricing_overrides WHERE model_id = ? AND threshold = ?",
                params![model_id, threshold],
            )
            .map_err(|e| format!("删除上下文档位失败: {}", e))?;
        Ok(())
    }

    pub fn delete_override(&self, model_id: &str) -> Result<(), String> {
        self.db
            .execute(
                "DELETE FROM pricing_overrides WHERE model_id = ?",
                params![model_id],
            )
            .map_err(|e| format!("删除定价覆盖失败: {}", e))?;
        Ok(())
    }

    // ========== 时间定价 CRUD ==========

    pub fn get_all_time_overrides(&self) -> Result<Vec<TimePricingRule>, String> {
        let mut stmt = self
            .db
            .prepare("SELECT * FROM time_pricing_overrides ORDER BY model_id, start_time, threshold")
            .map_err(|e| format!("查询时间定价失败: {}", e))?;

        let rows = stmt
            .query_map([], |row| {
                Ok((
                    row.get::<_, i64>("id")?,
                    row.get::<_, String>("model_id")?,
                    row.get::<_, i64>("start_time")?,
                    row.get::<_, i64>("end_time")?,
                    row.get::<_, f64>("input_cost_per_million")?,
                    row.get::<_, f64>("output_cost_per_million")?,
                    row.get::<_, f64>("cache_read_cost_per_million")?,
                    row.get::<_, f64>("cache_creation_cost_per_million")?,
                    row.get::<_, Option<String>>("label")?.unwrap_or_default(),
                    row.get::<_, i64>("threshold")?,
                    row.get::<_, Option<String>>("daily_slots")?,
                ))
            })
            .map_err(|e| format!("查询时间定价失败: {}", e))?;

        // 按 (model_id, start_time, end_time) 分组
        let mut map: HashMap<(String, i64, i64), TimePricingRule> = HashMap::new();
        for row in rows {
            let (id, model_id, start_time, end_time, inp, out, cr, cc, label, threshold, daily_raw) =
                row.map_err(|e| format!("读取时间定价失败: {}", e))?;
            let slots = parse_daily_slots(daily_raw);
            let key = (model_id.clone(), start_time, end_time);
            let entry = map.entry(key.clone()).or_insert_with(|| TimePricingRule {
                id,
                model_id,
                start_time,
                end_time,
                input_cost_per_million: inp,
                output_cost_per_million: out,
                cache_read_cost_per_million: cr,
                cache_creation_cost_per_million: cc,
                label: label.clone(),
                context_tiers: Vec::new(),
                daily_slots: if threshold == 0 { slots.clone() } else { Vec::new() },
            });
            if threshold == 0 {
                entry.id = id;
                entry.daily_slots = slots;
                entry.input_cost_per_million = inp;
                entry.output_cost_per_million = out;
                entry.cache_read_cost_per_million = cr;
                entry.cache_creation_cost_per_million = cc;
                entry.label = label;
            } else if threshold > 0 {
                entry.context_tiers.push(ContextTier {
                    id: Some(id),
                    threshold,
                    input_cost_per_million: inp,
                    output_cost_per_million: out,
                    cache_read_cost_per_million: cr,
                    cache_creation_cost_per_million: cc,
                    daily_slots: slots,
                });
            }
        }

        let mut result: Vec<TimePricingRule> = map.into_values().collect();
        result.sort_by(|a, b| (&a.model_id, a.start_time, a.end_time).cmp(&(&b.model_id, b.start_time, b.end_time)));
        Ok(result)
    }

    pub fn add_time_override(
        &self,
        model_id: &str,
        start_time: i64,
        end_time: i64,
        input_cost: f64,
        output_cost: f64,
        cache_read_cost: f64,
        cache_creation_cost: f64,
        label: &str,
    ) -> Result<i64, String> {
        self.add_time_override_with_slots(
            model_id, start_time, end_time, input_cost, output_cost, cache_read_cost, cache_creation_cost, label, &[],
        )
    }

    pub fn add_time_override_with_slots(
        &self,
        model_id: &str,
        start_time: i64,
        end_time: i64,
        input_cost: f64,
        output_cost: f64,
        cache_read_cost: f64,
        cache_creation_cost: f64,
        label: &str,
        daily_slots: &[DailySlot],
    ) -> Result<i64, String> {
        let slots_json = serialize_daily_slots(daily_slots);
        self.db
            .execute(
                "INSERT INTO time_pricing_overrides
                    (model_id, start_time, end_time, input_cost_per_million, output_cost_per_million,
                     cache_read_cost_per_million, cache_creation_cost_per_million, label, threshold, daily_slots)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, 0, ?)",
                params![
                    model_id,
                    start_time,
                    end_time,
                    input_cost,
                    output_cost,
                    cache_read_cost,
                    cache_creation_cost,
                    label,
                    slots_json,
                ],
            )
            .map_err(|e| format!("添加时间定价失败: {}", e))?;
        Ok(self.db.last_insert_rowid())
    }

    pub fn add_time_override_tier(
        &self,
        model_id: &str,
        start_time: i64,
        end_time: i64,
        threshold: i64,
        input_cost: f64,
        output_cost: f64,
        cache_read_cost: f64,
        cache_creation_cost: f64,
    ) -> Result<i64, String> {
        self.add_time_override_tier_with_slots(
            model_id, start_time, end_time, threshold, input_cost, output_cost, cache_read_cost, cache_creation_cost, &[],
        )
    }

    pub fn add_time_override_tier_with_slots(
        &self,
        model_id: &str,
        start_time: i64,
        end_time: i64,
        threshold: i64,
        input_cost: f64,
        output_cost: f64,
        cache_read_cost: f64,
        cache_creation_cost: f64,
        daily_slots: &[DailySlot],
    ) -> Result<i64, String> {
        let slots_json = serialize_daily_slots(daily_slots);
        self.db
            .execute(
                "INSERT INTO time_pricing_overrides
                    (model_id, start_time, end_time, input_cost_per_million, output_cost_per_million,
                     cache_read_cost_per_million, cache_creation_cost_per_million, label, threshold, daily_slots)
                 SELECT ?, ?, ?, ?, ?, ?, ?, label, ?, ?
                 FROM time_pricing_overrides
                 WHERE model_id = ? AND start_time = ? AND end_time = ? AND threshold = 0
                 LIMIT 1",
                params![
                    model_id,
                    start_time,
                    end_time,
                    input_cost,
                    output_cost,
                    cache_read_cost,
                    cache_creation_cost,
                    threshold,
                    slots_json,
                    model_id,
                    start_time,
                    end_time,
                ],
            )
            .map_err(|e| format!("添加时间定价上下文档位失败: {}", e))?;
        Ok(self.db.last_insert_rowid())
    }

    pub fn update_time_override(
        &self,
        id: i64,
        start_time: i64,
        end_time: i64,
        input_cost: f64,
        output_cost: f64,
        cache_read_cost: f64,
        cache_creation_cost: f64,
        label: &str,
    ) -> Result<(), String> {
        self.update_time_override_with_slots(
            id, start_time, end_time, input_cost, output_cost, cache_read_cost, cache_creation_cost, label, None,
        )
    }

    pub fn update_time_override_with_slots(
        &self,
        id: i64,
        start_time: i64,
        end_time: i64,
        input_cost: f64,
        output_cost: f64,
        cache_read_cost: f64,
        cache_creation_cost: f64,
        label: &str,
        daily_slots: Option<&[DailySlot]>,
    ) -> Result<(), String> {
        if let Some(slots) = daily_slots {
            let slots_json = serialize_daily_slots(slots);
            self.db
                .execute(
                    "UPDATE time_pricing_overrides SET
                        start_time = ?, end_time = ?,
                        input_cost_per_million = ?, output_cost_per_million = ?,
                        cache_read_cost_per_million = ?, cache_creation_cost_per_million = ?,
                        label = ?, daily_slots = ?
                     WHERE id = ?",
                    params![
                        start_time,
                        end_time,
                        input_cost,
                        output_cost,
                        cache_read_cost,
                        cache_creation_cost,
                        label,
                        slots_json,
                        id
                    ],
                )
                .map_err(|e| format!("更新时间定价失败: {}", e))?;
        } else {
            self.db
                .execute(
                    "UPDATE time_pricing_overrides SET
                        start_time = ?, end_time = ?,
                        input_cost_per_million = ?, output_cost_per_million = ?,
                        cache_read_cost_per_million = ?, cache_creation_cost_per_million = ?,
                        label = ?
                     WHERE id = ?",
                    params![
                        start_time,
                        end_time,
                        input_cost,
                        output_cost,
                        cache_read_cost,
                        cache_creation_cost,
                        label,
                        id
                    ],
                )
                .map_err(|e| format!("更新时间定价失败: {}", e))?;
        }
        Ok(())
    }

    #[allow(dead_code)] // 按 model_id+时间范围批量更新，预留 API
    pub fn update_time_override_range(
        &self,
        model_id: &str,
        old_start: i64,
        old_end: i64,
        new_start: i64,
        new_end: i64,
        label: &str,
    ) -> Result<(), String> {
        self.db
            .execute(
                "UPDATE time_pricing_overrides SET
                    start_time = ?, end_time = ?, label = ?
                 WHERE model_id = ? AND start_time = ? AND end_time = ?",
                params![
                    new_start,
                    new_end,
                    label,
                    model_id,
                    old_start,
                    old_end,
                ],
            )
            .map_err(|e| format!("更新时间范围失败: {}", e))?;
        Ok(())
    }

    pub fn update_time_override_tier(
        &self,
        id: i64,
        input_cost: f64,
        output_cost: f64,
        cache_read_cost: f64,
        cache_creation_cost: f64,
    ) -> Result<(), String> {
        self.update_time_override_tier_with_slots(id, input_cost, output_cost, cache_read_cost, cache_creation_cost, None)
    }

    pub fn update_time_override_tier_with_slots(
        &self,
        id: i64,
        input_cost: f64,
        output_cost: f64,
        cache_read_cost: f64,
        cache_creation_cost: f64,
        daily_slots: Option<&[DailySlot]>,
    ) -> Result<(), String> {
        if let Some(slots) = daily_slots {
            let slots_json = serialize_daily_slots(slots);
            self.db
                .execute(
                    "UPDATE time_pricing_overrides SET
                        input_cost_per_million = ?, output_cost_per_million = ?,
                        cache_read_cost_per_million = ?, cache_creation_cost_per_million = ?,
                        daily_slots = ?
                     WHERE id = ?",
                    params![input_cost, output_cost, cache_read_cost, cache_creation_cost, slots_json, id],
                )
                .map_err(|e| format!("更新时间定价档位失败: {}", e))?;
        } else {
            self.db
                .execute(
                    "UPDATE time_pricing_overrides SET
                        input_cost_per_million = ?, output_cost_per_million = ?,
                        cache_read_cost_per_million = ?, cache_creation_cost_per_million = ?
                     WHERE id = ?",
                    params![input_cost, output_cost, cache_read_cost, cache_creation_cost, id],
                )
                .map_err(|e| format!("更新时间定价档位失败: {}", e))?;
        }
        Ok(())
    }

    pub fn delete_time_override(&self, id: i64) -> Result<(), String> {
        self.db
            .execute(
                "DELETE FROM time_pricing_overrides WHERE id = ?",
                params![id],
            )
            .map_err(|e| format!("删除时间定价失败: {}", e))?;
        Ok(())
    }

    #[allow(dead_code)] // 按 model_id+时间范围批量删除，预留 API（测试中使用）
    pub fn delete_time_override_group(
        &self,
        model_id: &str,
        start_time: i64,
        end_time: i64,
    ) -> Result<(), String> {
        self.db
            .execute(
                "DELETE FROM time_pricing_overrides WHERE model_id = ? AND start_time = ? AND end_time = ?",
                params![model_id, start_time, end_time],
            )
            .map_err(|e| format!("删除时间定价组失败: {}", e))?;
        Ok(())
    }

    // ========== sessions 表 ==========

    pub fn get_sessions(&self, session_ids: &[String]) -> Result<HashMap<String, (String, String, String)>, String> {
        if session_ids.is_empty() { return Ok(HashMap::new()); }
        let placeholders: Vec<String> = session_ids.iter().map(|_| "?".to_string()).collect();
        let sql = format!(
            "SELECT session_id, project_dir, title, source FROM sessions WHERE session_id IN ({})",
            placeholders.join(",")
        );
        let refs: Vec<&dyn rusqlite::types::ToSql> = session_ids
            .iter().map(|s| s as &dyn rusqlite::types::ToSql).collect();
        let mut stmt = self.db.prepare(&sql).map_err(|e| format!("查询 sessions 失败: {}", e))?;
        let rows = stmt.query_map(refs.as_slice(), |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
            ))
        }).map_err(|e| format!("查询 sessions 失败: {}", e))?;
        let mut result = HashMap::new();
        for row in rows {
            let (sid, project_dir, title, source) = row.map_err(|e| format!("读取 sessions 行失败: {}", e))?;
            result.insert(sid, (project_dir, title, source));
        }
        Ok(result)
    }

    /// 批量读取 sessions 表的完整结构化元数据（v19）
    pub fn get_session_metas(&self, session_ids: &[String]) -> Result<HashMap<String, SessionMetaRow>, String> {
        if session_ids.is_empty() {
            return Ok(HashMap::new());
        }
        // 分批避免 SQLite SQLITE_MAX_VARIABLE_NUMBER（默认 999）超限
        let mut result = HashMap::with_capacity(session_ids.len());
        for chunk in session_ids.chunks(500) {
            let placeholders: Vec<String> = chunk.iter().map(|_| "?".to_string()).collect();
            let sql = format!(
                "SELECT session_id, db_type, client_type, project_dir, project_kind, title,
                        parent_session_id, agent_name, updated_at
                 FROM sessions
                 WHERE session_id IN ({})",
                placeholders.join(",")
            );
            let refs: Vec<&dyn rusqlite::types::ToSql> = chunk
                .iter()
                .map(|s| s as &dyn rusqlite::types::ToSql)
                .collect();
            let mut stmt = self
                .db
                .prepare(&sql)
                .map_err(|e| format!("查询 sessions 元数据失败: {}", e))?;
            let rows = stmt
                .query_map(refs.as_slice(), |row| {
                    Ok(SessionMetaRow {
                        session_id: row.get(0)?,
                        db_type: row.get(1)?,
                        client_type: row.get(2)?,
                        project_dir: row.get(3)?,
                        project_kind: row.get(4)?,
                        title: row.get(5)?,
                        parent_session_id: row.get(6)?,
                        agent_name: row.get(7)?,
                        updated_at: row.get(8)?,
                    })
                })
                .map_err(|e| format!("查询 sessions 元数据失败: {}", e))?;
            for row in rows {
                let meta = row.map_err(|e| format!("读取 sessions 元数据行失败: {}", e))?;
                result.insert(meta.session_id.clone(), meta);
            }
        }
        Ok(result)
    }

    /// 写入/合并单条会话元数据：空串不覆盖已有有效字段；新非空标题允许更新（覆盖旧标题，如 PI 标题重写）。
    pub fn upsert_session_meta(
        &self,
        session_id: &str,
        db_type: &str,
        client_type: &str,
        project_dir: &str,
        project_kind: &str,
        title: &str,
        overwrite_title: bool,
    ) -> Result<(), String> {
        Self::upsert_session_meta_on_conn(
            &self.db,
            session_id,
            db_type,
            client_type,
            project_dir,
            project_kind,
            title,
            overwrite_title,
        )
    }

    /// 事务内写入/合并会话元数据（供各扫描器增量入库与解析回写统一使用）。
    ///
    /// - 空串绝不覆盖已有非空字段（例如 DSH 插件模式无 cwd/title，不会抹掉会话扫描模式曾写入的目录与标题）
    /// - `overwrite_title = true` 时非空新标题覆盖旧标题（如 PI/OMP 生成 AI 标题、Proma 重命名）
    /// - `overwrite_title = false` 时仅填充空标题
    pub fn upsert_session_meta_on_conn(
        conn: &rusqlite::Connection,
        session_id: &str,
        db_type: &str,
        client_type: &str,
        project_dir: &str,
        project_kind: &str,
        title: &str,
        overwrite_title: bool,
    ) -> Result<(), String> {
        Self::upsert_session_meta_with_parent_on_conn(
            conn,
            session_id,
            db_type,
            client_type,
            project_dir,
            project_kind,
            title,
            "",
            "",
            overwrite_title,
        )
    }

    /// 事务内写入/合并完整会话元数据（含父子归属 `parent_session_id` 与子代理角色 `agent_name`）。
    ///
    /// - 空串绝不覆盖已有非空字段
    /// - `overwrite_title = true` 时非空新标题覆盖旧标题
    #[allow(clippy::too_many_arguments)]
    pub fn upsert_session_meta_with_parent_on_conn(
        conn: &rusqlite::Connection,
        session_id: &str,
        db_type: &str,
        client_type: &str,
        project_dir: &str,
        project_kind: &str,
        title: &str,
        parent_session_id: &str,
        agent_name: &str,
        overwrite_title: bool,
    ) -> Result<(), String> {
        if session_id.is_empty() {
            return Ok(());
        }
        let normalized_kind = if project_dir.is_empty() { "none" } else { project_kind };
        let title_update = if overwrite_title {
            "CASE WHEN excluded.title <> '' THEN excluded.title ELSE sessions.title END"
        } else {
            "CASE WHEN sessions.title = '' AND excluded.title <> '' THEN excluded.title ELSE sessions.title END"
        };
        let sql = format!(
            "INSERT INTO sessions (
                session_id, project_dir, title, source, db_type, client_type,
                project_kind, parent_session_id, agent_name, updated_at
             )
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, strftime('%s','now'))
             ON CONFLICT(session_id) DO UPDATE SET
               project_dir = CASE WHEN sessions.project_dir = '' AND excluded.project_dir <> '' THEN excluded.project_dir ELSE sessions.project_dir END,
               project_kind = CASE
                   WHEN sessions.project_dir <> '' AND sessions.project_kind <> 'none' THEN sessions.project_kind
                   WHEN excluded.project_dir <> '' THEN excluded.project_kind
                   ELSE sessions.project_kind
               END,
               title = {title_update},
               source = CASE WHEN sessions.source = '' AND excluded.source <> '' THEN excluded.source ELSE sessions.source END,
               db_type = CASE WHEN excluded.db_type <> '' THEN excluded.db_type ELSE sessions.db_type END,
               client_type = CASE WHEN excluded.client_type <> '' THEN excluded.client_type ELSE sessions.client_type END,
               parent_session_id = CASE WHEN excluded.parent_session_id <> '' THEN excluded.parent_session_id ELSE sessions.parent_session_id END,
               agent_name = CASE WHEN excluded.agent_name <> '' THEN excluded.agent_name ELSE sessions.agent_name END,
               updated_at = strftime('%s','now')",
        );
        conn.execute(
            &sql,
            params![
                session_id,
                project_dir,
                title,
                client_type,
                db_type,
                client_type,
                normalized_kind,
                parent_session_id,
                agent_name,
            ],
        )
        .map_err(|e| format!("保存 session 元数据失败: {}", e))?;
        Ok(())
    }

    /// 找出指定源下在 `session_request_logs` 中存在、但在 `sessions` 表缺少标题或目录的 session_id 集合
    pub fn find_sessions_missing_title(&self, source: &str) -> Result<std::collections::HashSet<String>, String> {
        let mut stmt = self
            .db
            .prepare(
                "SELECT DISTINCT l.session_id
                 FROM session_request_logs l
                 LEFT JOIN sessions s ON l.session_id = s.session_id
                 WHERE l.source = ?1
                   AND l.session_id <> ''
                   AND (s.session_id IS NULL OR s.title = '')",
            )
            .map_err(|e| format!("查询缺失标题会话失败: {}", e))?;
        let rows = stmt
            .query_map(params![source], |row| row.get::<_, String>(0))
            .map_err(|e| format!("查询缺失标题会话失败: {}", e))?;
        let mut set = std::collections::HashSet::new();
        for r in rows {
            if let Ok(sid) = r {
                set.insert(sid);
            }
        }
        Ok(set)
    }

    pub fn save_session(&self, session_id: &str, project_dir: &str, title: &str, source: &str) -> Result<(), String> {
        self.db.execute(
            "INSERT OR REPLACE INTO sessions (session_id, project_dir, title, source, updated_at) VALUES (?, ?, ?, ?, strftime('%s','now'))",
            params![session_id, project_dir, title, source],
        ).map_err(|e| format!("保存 session 失败: {}", e))?;
        Ok(())
    }

    /// 事务内写入会话项目归属（保留向后兼容入口，内部转发到统一元数据 UPSERT）。
    pub fn save_session_project_on_conn(
        conn: &rusqlite::Connection,
        session_id: &str,
        project_dir: &str,
        source: &str,
    ) -> Result<(), String> {
        let (db_type, client_type, project_kind) = match source {
            "DSH" | "dsh" => ("DSH", "dsh", "local_path"),
            "Proma" | "proma" => ("Proma", "proma", "workspace"),
            "Kimi" | "kimi" => ("Kimi", "kimi", "local_path"),
            "PI" | "pi" => ("PI", "pi", "local_path"),
            other => (other, other, "local_path"),
        };
        Self::upsert_session_meta_on_conn(
            conn,
            session_id,
            db_type,
            client_type,
            project_dir,
            project_kind,
            "",
            false,
        )
    }

    // ========== 云端定价缓存 ==========

    /// 将云端定价数据写入缓存（事务替换）
    pub fn save_cloud_pricing(&self, data: &crate::models::CloudPricingData) -> Result<(), String> {
        crate::services::cloud_pricing::validate_cloud_pricing(data)?;
        let tx = self.db.unchecked_transaction().map_err(|e| format!("开启事务失败: {}", e))?;

        tx.execute_batch("DELETE FROM cloud_pricing_cache")
            .map_err(|e| format!("清空云端定价缓存失败: {}", e))?;
        tx.execute_batch("DELETE FROM cloud_time_rules")
            .map_err(|e| format!("清空云端时间规则缓存失败: {}", e))?;

        for model in &data.models {
            let aliases_str = model.aliases.join(",");
            let patterns_json = serde_json::to_string(&model.alias_patterns).map_err(|e| e.to_string())?;
            let root_slots = serialize_daily_slots(&model.daily_slots);
            tx.execute(
                "INSERT INTO cloud_pricing_cache
                    (model_id, display_name, input_cost_per_million, output_cost_per_million,
                     cache_read_cost_per_million, cache_creation_cost_per_million, threshold, aliases, alias_patterns, no_cache_support, family, daily_slots)
                 VALUES (?, ?, ?, ?, ?, ?, 0, ?, ?, ?, ?, ?)",
                params![
                    model.model_id,
                    model.model_id,
                    model.input_cost_per_million,
                    model.output_cost_per_million,
                    model.cache_read_cost_per_million,
                    model.cache_creation_cost_per_million,
                    aliases_str,
                    patterns_json,
                    model.no_cache_support,
                    model.family,
                    root_slots,
                ],
            ).map_err(|e| format!("写入云端定价缓存失败: {}", e))?;

            for tier in &model.context_tiers {
                let tier_slots = serialize_daily_slots(&tier.daily_slots);
                tx.execute(
                    "INSERT INTO cloud_pricing_cache
                        (model_id, display_name, input_cost_per_million, output_cost_per_million,
                         cache_read_cost_per_million, cache_creation_cost_per_million, threshold, daily_slots)
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
                    params![
                        model.model_id,
                        model.model_id,
                        tier.input_cost_per_million,
                        tier.output_cost_per_million,
                        tier.cache_read_cost_per_million,
                        tier.cache_creation_cost_per_million,
                        tier.threshold,
                        tier_slots,
                    ],
                ).map_err(|e| format!("写入云端定价档位缓存失败: {}", e))?;
            }

            for rule in &model.time_rules {
                let rule_slots = serialize_daily_slots(&rule.daily_slots);
                tx.execute(
                    "INSERT INTO cloud_time_rules
                        (model_id, start_time, end_time,
                         input_cost_per_million, output_cost_per_million,
                         cache_read_cost_per_million, cache_creation_cost_per_million,
                         label, threshold, daily_slots)
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?, 0, ?)",
                    params![
                        model.model_id,
                        rule.start_time,
                        rule.end_time,
                        rule.input_cost_per_million,
                        rule.output_cost_per_million,
                        rule.cache_read_cost_per_million,
                        rule.cache_creation_cost_per_million,
                        rule.label,
                        rule_slots,
                    ],
                ).map_err(|e| format!("写入云端时间规则缓存失败: {}", e))?;

                for tier in &rule.context_tiers {
                    let tier_slots = serialize_daily_slots(&tier.daily_slots);
                    tx.execute(
                        "INSERT INTO cloud_time_rules
                            (model_id, start_time, end_time,
                             input_cost_per_million, output_cost_per_million,
                             cache_read_cost_per_million, cache_creation_cost_per_million,
                             label, threshold, daily_slots)
                         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                        params![
                            model.model_id,
                            rule.start_time,
                            rule.end_time,
                            tier.input_cost_per_million,
                            tier.output_cost_per_million,
                            tier.cache_read_cost_per_million,
                            tier.cache_creation_cost_per_million,
                            rule.label,
                            tier.threshold,
                            tier_slots,
                        ],
                    ).map_err(|e| format!("写入云端时间规则档位缓存失败: {}", e))?;
                }
            }
        }

        tx.execute(
            "INSERT OR REPLACE INTO settings (key, value, updated_at) VALUES ('cloud_pricing_version', ?, strftime('%s','now'))",
            params![data.version.to_string()],
        ).map_err(|e| format!("写入云端定价版本失败: {}", e))?;

        tx.execute(
            "INSERT OR REPLACE INTO settings (key, value, updated_at) VALUES ('cloud_pricing_updated_at', ?, strftime('%s','now'))",
            params![data.updated_at.to_string()],
        ).map_err(|e| format!("写入云端定价更新时间失败: {}", e))?;

        let families_json = serde_json::to_string(&data.families)
            .map_err(|e| format!("序列化 families 失败: {}", e))?;
        tx.execute(
            "INSERT OR REPLACE INTO settings (key, value, updated_at) VALUES ('cloud_pricing_families', ?, strftime('%s','now'))",
            params![families_json],
        ).map_err(|e| format!("写入云端定价 families 失败: {}", e))?;

        tx.execute(
            "INSERT OR REPLACE INTO settings (key, value) VALUES ('cloud_pricing_cache_format', '2')", []
        ).map_err(|e| format!("写入定价缓存格式失败: {}", e))?;
        tx.commit().map_err(|e| format!("提交云端定价缓存失败: {}", e))?;
        Ok(())
    }

    pub fn load_cloud_alias_patterns(&self) -> Result<HashMap<String, Vec<String>>, String> {
        let mut stmt = self.db.prepare(
            "SELECT model_id, alias_patterns FROM cloud_pricing_cache WHERE threshold = 0"
        ).map_err(|e| format!("查询云端别名正则失败: {}", e))?;
        let rows = stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
            .map_err(|e| e.to_string())?;
        let mut result = HashMap::new();
        for row in rows {
            let (model_id, json) = row.map_err(|e| e.to_string())?;
            let patterns = serde_json::from_str(&json)
                .map_err(|e| format!("模型 {} 的缓存别名正则损坏: {}", model_id, e))?;
            result.insert(model_id, patterns);
        }
        Ok(result)
    }

    /// 从缓存读取云端定价（返回基础行 + 按模型分组的上下文档位 + 按 model_id 分组的云端时间规则 + 云端别名 + 模型家族）
    pub fn load_cloud_pricing(&self) -> Result<(Vec<ModelPricing>, HashMap<String, Vec<ContextTier>>, HashMap<String, Vec<crate::models::CloudPricingTimeRule>>, HashMap<String, Vec<String>>, Vec<String>, HashMap<String, String>), String> {
        // 读取基础行 (threshold = 0)
        let mut stmt = self.db
            .prepare(
                "SELECT model_id,
                        input_cost_per_million, output_cost_per_million,
                        cache_read_cost_per_million, cache_creation_cost_per_million,
                        aliases, no_cache_support, family, daily_slots
                 FROM cloud_pricing_cache WHERE threshold = 0 ORDER BY model_id"
            )
            .map_err(|e| format!("查询云端定价缓存失败: {}", e))?;

        let base_rows = stmt.query_map([], |row| {
            Ok((
                ModelPricing {
                    model_id: row.get("model_id")?,
                    input_cost_per_million: row.get("input_cost_per_million")?,
                    output_cost_per_million: row.get("output_cost_per_million")?,
                    cache_read_cost_per_million: row.get("cache_read_cost_per_million")?,
                    cache_creation_cost_per_million: row.get("cache_creation_cost_per_million")?,
                    daily_slots: parse_daily_slots(row.get::<_, Option<String>>("daily_slots")?),
                },
                row.get::<_, String>("aliases")?,
                row.get::<_, bool>("no_cache_support")?,
                row.get::<_, String>("family")?,
            ))
        }).map_err(|e| format!("查询云端定价缓存失败: {}", e))?;

        let mut base = Vec::new();
        let mut cloud_aliases: HashMap<String, Vec<String>> = HashMap::new();
        let mut no_cache_models: Vec<String> = Vec::new();
        let mut model_families: HashMap<String, String> = HashMap::new();
        for row in base_rows {
            let (pricing, aliases_str, no_cache, family) = row.map_err(|e| format!("读取云端定价缓存失败: {}", e))?;
            let aliases: Vec<String> = if aliases_str.is_empty() {
                Vec::new()
            } else {
                aliases_str.split(',').map(|s| s.to_string()).collect()
            };
            cloud_aliases.insert(pricing.model_id.clone(), aliases);
            if no_cache { no_cache_models.push(pricing.model_id.clone()); }
            if !family.is_empty() {
                model_families.insert(pricing.model_id.clone(), family);
            }
            base.push(pricing);
        }

        // 读取档位行 (threshold > 0)
        let mut tier_stmt = self.db
            .prepare(
                "SELECT model_id, threshold,
                        input_cost_per_million, output_cost_per_million,
                        cache_read_cost_per_million, cache_creation_cost_per_million, daily_slots
                 FROM cloud_pricing_cache WHERE threshold > 0 ORDER BY model_id, threshold"
            )
            .map_err(|e| format!("查询云端定价档位缓存失败: {}", e))?;

        let tier_rows = tier_stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>("model_id")?,
                ContextTier {
                    id: None,
                    threshold: row.get("threshold")?,
                    input_cost_per_million: row.get("input_cost_per_million")?,
                    output_cost_per_million: row.get("output_cost_per_million")?,
                    cache_read_cost_per_million: row.get("cache_read_cost_per_million")?,
                    cache_creation_cost_per_million: row.get("cache_creation_cost_per_million")?,
                    daily_slots: parse_daily_slots(row.get::<_, Option<String>>("daily_slots")?),
                },
            ))
        }).map_err(|e| format!("查询云端定价档位缓存失败: {}", e))?;

        let mut tiers: HashMap<String, Vec<ContextTier>> = HashMap::new();
        for row in tier_rows {
            let (model_id, tier) = row.map_err(|e| format!("读取云端定价档位缓存失败: {}", e))?;
            tiers.entry(model_id).or_default().push(tier);
        }

        // 读取云端时间规则
        let cloud_time_rules = self.load_cloud_time_rules()?;

        Ok((base, tiers, cloud_time_rules, cloud_aliases, no_cache_models, model_families))
    }

    /// 从 settings 读取云端 families 有序列表
    pub fn load_cloud_families(&self) -> Result<Vec<crate::models::PricingFamily>, String> {
        match self.get_setting("cloud_pricing_families") {
            Some(json) if !json.is_empty() => {
                serde_json::from_str(&json).map_err(|e| format!("解析 cloud_pricing_families 失败: {}", e))
            }
            _ => Ok(Vec::new()),
        }
    }

    /// 从缓存读取云端时间规则（按 model_id 分组）
    fn load_cloud_time_rules(&self) -> Result<HashMap<String, Vec<crate::models::CloudPricingTimeRule>>, String> {
        let mut stmt = self.db
            .prepare(
                "SELECT model_id, start_time, end_time,
                        input_cost_per_million, output_cost_per_million,
                        cache_read_cost_per_million, cache_creation_cost_per_million,
                        label, threshold, daily_slots
                 FROM cloud_time_rules ORDER BY model_id, start_time, threshold"
            )
            .map_err(|e| format!("查询云端时间规则缓存失败: {}", e))?;

        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>("model_id")?,
                row.get::<_, i64>("start_time")?,
                row.get::<_, i64>("end_time")?,
                row.get::<_, f64>("input_cost_per_million")?,
                row.get::<_, f64>("output_cost_per_million")?,
                row.get::<_, f64>("cache_read_cost_per_million")?,
                row.get::<_, f64>("cache_creation_cost_per_million")?,
                row.get::<_, Option<String>>("label")?.unwrap_or_default(),
                row.get::<_, i64>("threshold")?,
                row.get::<_, Option<String>>("daily_slots")?,
            ))
        }).map_err(|e| format!("查询云端时间规则缓存失败: {}", e))?;

        // 先按 (model_id, start_time, end_time) 分组合并上下文档位
        let mut group_map: HashMap<(String, i64, i64), crate::models::CloudPricingTimeRule> = HashMap::new();
        for row in rows {
            let (model_id, start_time, end_time, inp, out, cr, cc, label, threshold, daily_raw) =
                row.map_err(|e| format!("读取云端时间规则缓存失败: {}", e))?;
            let slots = parse_daily_slots(daily_raw);
            let key = (model_id.clone(), start_time, end_time);
            let entry = group_map.entry(key).or_insert_with(|| crate::models::CloudPricingTimeRule {
                model_id: model_id.clone(),
                label: label.clone(),
                start_time,
                end_time,
                input_cost_per_million: inp,
                output_cost_per_million: out,
                cache_read_cost_per_million: cr,
                cache_creation_cost_per_million: cc,
                context_tiers: Vec::new(),
                daily_slots: if threshold == 0 { slots.clone() } else { Vec::new() },
            });
            if threshold == 0 {
                entry.label = label;
                entry.daily_slots = slots;
                entry.input_cost_per_million = inp;
                entry.output_cost_per_million = out;
                entry.cache_read_cost_per_million = cr;
                entry.cache_creation_cost_per_million = cc;
            } else if threshold > 0 {
                entry.context_tiers.push(ContextTier {
                    id: None,
                    threshold,
                    input_cost_per_million: inp,
                    output_cost_per_million: out,
                    cache_read_cost_per_million: cr,
                    cache_creation_cost_per_million: cc,
                    daily_slots: slots,
                });
            }
        }

        // 再按 model_id 分组
        let mut result: HashMap<String, Vec<crate::models::CloudPricingTimeRule>> = HashMap::new();
        for rule in group_map.into_values() {
            let model_id = rule.model_id.clone();
            result.entry(model_id).or_default().push(rule);
        }
        // 每个模型内按 start_time 排序
        for rules in result.values_mut() {
            rules.sort_by_key(|r| r.start_time);
        }
        Ok(result)
    }

    // ========== 用户自定义别名 ==========

    pub fn get_user_aliases(&self) -> Result<HashMap<String, Vec<String>>, String> {
        let mut stmt = self.db
            .prepare("SELECT model_id, alias FROM model_aliases ORDER BY model_id, alias")
            .map_err(|e| format!("查询用户别名失败: {}", e))?;

        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
            ))
        }).map_err(|e| format!("查询用户别名失败: {}", e))?;

        let mut result: HashMap<String, Vec<String>> = HashMap::new();
        for row in rows {
            let (model_id, alias) = row.map_err(|e| format!("读取用户别名失败: {}", e))?;
            result.entry(model_id).or_default().push(alias);
        }
        Ok(result)
    }

    pub fn add_user_alias(&self, model_id: &str, alias: &str) -> Result<(), String> {
        self.db.execute(
            "INSERT OR IGNORE INTO model_aliases (model_id, alias) VALUES (?, ?)",
            params![model_id, alias],
        ).map_err(|e| format!("添加用户别名失败: {}", e))?;
        Ok(())
    }

    pub fn remove_user_alias(&self, model_id: &str, alias: &str) -> Result<(), String> {
        self.db.execute(
            "DELETE FROM model_aliases WHERE model_id = ? AND alias = ?",
            params![model_id, alias],
        ).map_err(|e| format!("删除用户别名失败: {}", e))?;
        Ok(())
    }
}

#[cfg(test)]
impl AppDbService {
    pub fn new_in_memory() -> Result<Self, String> {
        let conn = Connection::open_in_memory()
            .map_err(|e| format!("打开内存数据库失败: {}", e))?;
        let mut svc = Self { db: conn };
        svc.init_schema_in_memory()?;
        Ok(svc)
    }

    /// Isolated on-disk fixture, using the test schema and never the user's DB/migrations.
    pub(crate) fn new_test_file(path: &Path) -> Result<Self, String> {
        let conn = Connection::open(path).map_err(|e| e.to_string())?;
        conn.pragma_update(None, "journal_mode", "WAL").map_err(|e| e.to_string())?;
        let mut svc = Self { db: conn };
        svc.init_schema_in_memory()?;
        Ok(svc)
    }

    fn init_schema_in_memory(&mut self) -> Result<(), String> {
        self.db.execute_batch(
            "CREATE TABLE IF NOT EXISTS settings (
                key TEXT PRIMARY KEY,
                value TEXT NOT NULL,
                updated_at INTEGER DEFAULT (strftime('%s','now'))
            );
            CREATE TABLE IF NOT EXISTS pricing_overrides (
                model_id TEXT NOT NULL,
                threshold INTEGER NOT NULL DEFAULT 0,
                input_cost_per_million REAL NOT NULL,
                output_cost_per_million REAL NOT NULL,
                cache_read_cost_per_million REAL NOT NULL,
                cache_creation_cost_per_million REAL NOT NULL,
                updated_at INTEGER DEFAULT (strftime('%s','now')),
                user_aliases TEXT NOT NULL DEFAULT '',
                daily_slots TEXT NOT NULL DEFAULT '[]',
                PRIMARY KEY (model_id, threshold)
            );
            CREATE TABLE IF NOT EXISTS time_pricing_overrides (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                model_id TEXT NOT NULL,
                start_time INTEGER NOT NULL,
                end_time INTEGER NOT NULL,
                input_cost_per_million REAL NOT NULL,
                output_cost_per_million REAL NOT NULL,
                cache_read_cost_per_million REAL NOT NULL,
                cache_creation_cost_per_million REAL NOT NULL,
                label TEXT DEFAULT '',
                threshold INTEGER NOT NULL DEFAULT 0,
                daily_slots TEXT NOT NULL DEFAULT '[]'
            );
            CREATE TABLE IF NOT EXISTS cloud_pricing_cache (
                model_id TEXT NOT NULL,
                display_name TEXT NOT NULL,
                input_cost_per_million REAL NOT NULL,
                output_cost_per_million REAL NOT NULL,
                cache_read_cost_per_million REAL NOT NULL,
                cache_creation_cost_per_million REAL NOT NULL,
                threshold INTEGER NOT NULL DEFAULT 0,
                aliases TEXT NOT NULL DEFAULT '',
                alias_patterns TEXT NOT NULL DEFAULT '[]',
                no_cache_support INTEGER NOT NULL DEFAULT 0,
                family TEXT NOT NULL DEFAULT '',
                daily_slots TEXT NOT NULL DEFAULT '[]',
                PRIMARY KEY (model_id, threshold)
            );
            CREATE TABLE IF NOT EXISTS cloud_time_rules (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                model_id TEXT NOT NULL,
                start_time INTEGER NOT NULL,
                end_time INTEGER NOT NULL,
                input_cost_per_million REAL NOT NULL,
                output_cost_per_million REAL NOT NULL,
                cache_read_cost_per_million REAL NOT NULL,
                cache_creation_cost_per_million REAL NOT NULL,
                label TEXT DEFAULT '',
                threshold INTEGER NOT NULL DEFAULT 0,
                daily_slots TEXT NOT NULL DEFAULT '[]'
            );
            CREATE TABLE IF NOT EXISTS model_aliases (
                model_id TEXT NOT NULL,
                alias TEXT NOT NULL,
                PRIMARY KEY (model_id, alias)
            );
            CREATE TABLE IF NOT EXISTS sessions (
                session_id TEXT PRIMARY KEY,
                project_dir TEXT NOT NULL DEFAULT '',
                title TEXT NOT NULL DEFAULT '',
                source TEXT NOT NULL DEFAULT '',
                db_type TEXT NOT NULL DEFAULT '',
                client_type TEXT NOT NULL DEFAULT '',
                project_kind TEXT NOT NULL DEFAULT 'none',
                parent_session_id TEXT NOT NULL DEFAULT '',
                agent_name TEXT NOT NULL DEFAULT '',
                updated_at INTEGER NOT NULL DEFAULT 0
            );
            CREATE INDEX IF NOT EXISTS idx_sessions_parent ON sessions(parent_session_id);
            CREATE TABLE IF NOT EXISTS session_request_logs (
                request_id TEXT PRIMARY KEY,
                source TEXT NOT NULL DEFAULT '',
                session_id TEXT NOT NULL DEFAULT '',
                model TEXT NOT NULL DEFAULT '',
                provider_id TEXT NOT NULL DEFAULT '',
                input_tokens INTEGER NOT NULL DEFAULT 0,
                output_tokens INTEGER NOT NULL DEFAULT 0,
                cache_read INTEGER NOT NULL DEFAULT 0,
                cache_creation INTEGER NOT NULL DEFAULT 0,
                created_at INTEGER NOT NULL,
                latency INTEGER NOT NULL DEFAULT 0,
                first_token_latency INTEGER NOT NULL DEFAULT 0
            );
            CREATE INDEX IF NOT EXISTS idx_srl_source_created ON session_request_logs(source, created_at);
            CREATE INDEX IF NOT EXISTS idx_srl_source  ON session_request_logs(source);
            CREATE INDEX IF NOT EXISTS idx_srl_created ON session_request_logs(created_at);
            CREATE INDEX IF NOT EXISTS idx_srl_model   ON session_request_logs(model);
            CREATE INDEX IF NOT EXISTS idx_srl_session ON session_request_logs(session_id);
            CREATE TABLE IF NOT EXISTS session_log_sync (
                file_path TEXT PRIMARY KEY,
                source TEXT NOT NULL DEFAULT '',
                last_modified INTEGER NOT NULL,
                last_line_offset INTEGER NOT NULL DEFAULT 0,
                last_synced_at INTEGER NOT NULL
            );"
        ).map_err(|e| format!("初始化内存表失败: {}", e))?;
        self.db.execute_batch(
            "CREATE TABLE IF NOT EXISTS antigravity_model_map (
                placeholder TEXT PRIMARY KEY,
                model_id TEXT NOT NULL,
                updated_at INTEGER NOT NULL DEFAULT (strftime('%s','now'))
            );"
        ).map_err(|e| format!("初始化 antigravity_model_map 失败: {}", e))?;
        self.set_setting("schema_version", "15")?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cyclic_custom_alias_owners_cannot_overwrite_persisted_prices() {
        let db = create_db();
        db.save_override("custom-a", 1.0, 2.0, 0.1, 3.0).unwrap();
        db.save_override("custom-b", 4.0, 5.0, 0.4, 6.0).unwrap();
        let mut resolver = ModelResolver::default();
        resolver.add_alias("custom-a", "custom-b");
        resolver.add_alias("custom-b", "custom-a");
        assert!(db.normalize_pricing_model_ids(&resolver, &HashMap::new()).is_err());
        let prices = db.get_all_overrides().unwrap();
        assert_eq!(prices.len(), 2);
        assert_eq!(prices[0].model_id, "custom-a");
        assert_eq!(prices[0].input_cost_per_million, 1.0);
        assert_eq!(prices[1].model_id, "custom-b");
        assert_eq!(prices[1].input_cost_per_million, 4.0);
    }

    #[test]
    fn v17_preserves_old_prices_and_aliases_and_is_idempotent() {
        let mut db = create_db();
        db.conn().execute_batch(
            "ALTER TABLE cloud_pricing_cache DROP COLUMN alias_patterns;
             INSERT INTO cloud_pricing_cache (model_id, display_name, input_cost_per_million,
                output_cost_per_million, cache_read_cost_per_million, cache_creation_cost_per_million, aliases)
             VALUES ('old', 'old', 1, 2, 0.1, 3, 'old-alias');"
        ).unwrap();
        db.migrate_v17().unwrap();
        db.migrate_v17().unwrap();
        let (prices, _, _, aliases, _, _) = db.load_cloud_pricing().unwrap();
        assert_eq!(prices[0].input_cost_per_million, 1.0);
        assert_eq!(aliases["old"], vec!["old-alias"]);
        assert!(db.load_cloud_alias_patterns().unwrap()["old"].is_empty());
        assert_eq!(db.get_schema_version(), 17);
        assert!(db.get_setting("cloud_pricing_cache_format").is_none());
    }

    fn create_db() -> AppDbService {
        AppDbService::new_in_memory().unwrap()
    }

    #[test]
    fn test_settings_crud() {
        let db = create_db();
        assert!(db.get_setting("nonexistent").is_none());
        db.set_setting("key1", "value1").unwrap();
        assert_eq!(db.get_setting("key1").unwrap(), "value1");
        db.set_setting("key1", "value2").unwrap();
        assert_eq!(db.get_setting("key1").unwrap(), "value2");
    }

    #[test]
    fn test_schema_version() {
        let db = create_db();
        assert_eq!(db.get_setting("schema_version").unwrap(), "15");
    }

    #[test]
    fn test_migrate_v12_normalizes_request_id_prefix() {
        let mut db = create_db();
        // 模拟存量库：旧小写前缀的 request_id / source / provider_id
        db.conn()
            .execute(
                "INSERT INTO session_request_logs
                    (request_id, source, session_id, model, provider_id,
                     input_tokens, output_tokens, cache_read, cache_creation, created_at)
                 VALUES
                    ('dsh:m1', 'dsh', 's1', 'm', 'dsh', 1, 0, 0, 0, 100),
                    ('minimax:mm1', 'minimax', 's2', 'm', 'minimax', 2, 0, 0, 0, 200),
                    ('other:x', 'other', '', 'm', 'x', 3, 0, 0, 0, 300)",
                [],
            )
            .unwrap();

        // 执行 v12 迁移
        db.migrate_v12().unwrap();

        let count = |conn: &rusqlite::Connection, sql: &str| -> i64 {
            conn.query_row(sql, [], |row| row.get(0)).unwrap()
        };
        let conn = db.conn();
        // request_id 前缀规范化，且不产生重复行
        assert_eq!(count(conn, "SELECT COUNT(*) FROM session_request_logs"), 3);
        assert_eq!(count(conn, "SELECT COUNT(*) FROM session_request_logs WHERE request_id = 'DSH:m1'"), 1);
        assert_eq!(count(conn, "SELECT COUNT(*) FROM session_request_logs WHERE request_id = 'MiniMax:mm1'"), 1);
        assert_eq!(count(conn, "SELECT COUNT(*) FROM session_request_logs WHERE request_id GLOB 'dsh:*'"), 0);
        assert_eq!(count(conn, "SELECT COUNT(*) FROM session_request_logs WHERE request_id GLOB 'minimax:*'"), 0);
        // source/provider_id 同步规范化；非 DSH/MiniMax 记录不受影响
        assert_eq!(count(conn, "SELECT COUNT(*) FROM session_request_logs WHERE request_id = 'DSH:m1' AND source = 'DSH' AND provider_id = 'DSH'"), 1);
        assert_eq!(count(conn, "SELECT COUNT(*) FROM session_request_logs WHERE request_id = 'MiniMax:mm1' AND source = 'MiniMax' AND provider_id = 'MiniMax'"), 1);
        assert_eq!(count(conn, "SELECT COUNT(*) FROM session_request_logs WHERE request_id = 'other:x' AND source = 'other'"), 1);
    }

    #[test]
    fn test_migrate_v15_resets_minimax_records() {
        let mut db = create_db();
        db.conn()
            .execute(
                "INSERT INTO session_request_logs
                    (request_id, source, session_id, model, provider_id,
                     input_tokens, output_tokens, cache_read, cache_creation, created_at)
                 VALUES
                    ('MiniMax:m1', 'MiniMax', 's1', 'm', 'MiniMax', 1, 0, 0, 0, 100),
                    ('DSH:d1', 'DSH', 's2', 'm', 'DSH', 2, 0, 0, 0, 200)",
                [],
            )
            .unwrap();
        db.conn()
            .execute(
                "INSERT INTO session_log_sync (file_path, source, last_modified, last_synced_at)
                 VALUES ('/path/to/minimax', 'MiniMax', 123, 456), ('/path/to/dsh', 'DSH', 789, 101)",
                [],
            )
            .unwrap();

        db.migrate_v15().unwrap();

        let count = |conn: &rusqlite::Connection, sql: &str| -> i64 {
            conn.query_row(sql, [], |row| row.get(0)).unwrap()
        };
        let conn = db.conn();
        assert_eq!(count(conn, "SELECT COUNT(*) FROM session_request_logs WHERE source = 'MiniMax'"), 0);
        assert_eq!(count(conn, "SELECT COUNT(*) FROM session_log_sync WHERE source = 'MiniMax'"), 0);
        // 其他数据源不受影响
        assert_eq!(count(conn, "SELECT COUNT(*) FROM session_request_logs WHERE source = 'DSH'"), 1);
        assert_eq!(count(conn, "SELECT COUNT(*) FROM session_log_sync WHERE source = 'DSH'"), 1);
        assert_eq!(db.get_schema_version(), 15);
    }

    #[test]
    fn test_migrate_v16_cleans_zero_latency_minimax_records() {
        // 模拟 v15 之后污染的 MiniMax 数据：累计 context_usage 被误当 token 消耗
        // 这些记录 latency=0 应当被 v16 清掉；同时清掉游标以触发重新扫描。
        let mut db = create_db();
        db.conn()
            .execute(
                "INSERT INTO session_request_logs
                    (request_id, source, session_id, model, provider_id,
                     input_tokens, output_tokens, cache_read, cache_creation, created_at, latency, first_token_latency)
                 VALUES
                    ('MiniMax:real',   'MiniMax', 's1', 'm', 'MiniMax', 100, 50, 0, 0, 100, 8500, 3200),
                    ('MiniMax:fake1',  'MiniMax', 's1', 'm', 'MiniMax', 18718, 289, 0, 0, 110, 0, 2587),
                    ('MiniMax:fake2',  'MiniMax', 's1', 'm', 'MiniMax', 15385, 454, 0, 0, 120, 0, 3511),
                    ('DSH:d1',         'DSH',     's2', 'm', 'DSH',     2, 0, 0, 0, 200, 5000, 800)",
                [],
            )
            .unwrap();
        db.conn()
            .execute(
                "INSERT INTO session_log_sync (file_path, source, last_modified, last_synced_at)
                 VALUES ('/path/to/minimax', 'MiniMax', 123, 456), ('/path/to/dsh', 'DSH', 789, 101)",
                [],
            )
            .unwrap();

        db.migrate_v16().unwrap();

        let count = |conn: &rusqlite::Connection, sql: &str| -> i64 {
            conn.query_row(sql, [], |row| row.get(0)).unwrap()
        };
        let conn = db.conn();
        // 仅清掉 latency=0 的 MiniMax 脏数据，真实记录保留
        assert_eq!(count(conn, "SELECT COUNT(*) FROM session_request_logs WHERE source = 'MiniMax'"), 1);
        assert_eq!(count(conn, "SELECT COUNT(*) FROM session_request_logs WHERE request_id = 'MiniMax:real'"), 1);
        assert_eq!(count(conn, "SELECT COUNT(*) FROM session_request_logs WHERE request_id = 'MiniMax:fake1'"), 0);
        // 游标被清，触发新过滤条件下的重扫
        assert_eq!(count(conn, "SELECT COUNT(*) FROM session_log_sync WHERE source = 'MiniMax'"), 0);
        // 其他数据源不受影响
        assert_eq!(count(conn, "SELECT COUNT(*) FROM session_request_logs WHERE source = 'DSH'"), 1);
        assert_eq!(count(conn, "SELECT COUNT(*) FROM session_log_sync WHERE source = 'DSH'"), 1);
        assert_eq!(db.get_schema_version(), 16);
    }

    #[test]
    fn test_save_and_get_override() {
        let db = create_db();
        db.save_override("model-a", 10.0, 20.0, 1.0, 5.0).unwrap();
        let overrides = db.get_all_overrides().unwrap();
        assert_eq!(overrides.len(), 1);
        assert_eq!(overrides[0].model_id, "model-a");
        assert!((overrides[0].input_cost_per_million - 10.0).abs() < 0.001);
    }

    #[test]
    fn test_save_override_tier() {
        let db = create_db();
        db.save_override("model-a", 10.0, 20.0, 1.0, 5.0).unwrap();
        db.save_override_tier("model-a", 5000, 15.0, 30.0, 1.5, 7.5).unwrap();
        let overrides = db.get_all_overrides().unwrap();
        assert_eq!(overrides.len(), 1);
        assert_eq!(overrides[0].context_tiers.len(), 1);
        assert_eq!(overrides[0].context_tiers[0].threshold, 5000);
    }

    #[test]
    fn test_delete_override() {
        let db = create_db();
        db.save_override("model-a", 10.0, 20.0, 1.0, 5.0).unwrap();
        db.delete_override("model-a").unwrap();
        assert!(db.get_all_overrides().unwrap().is_empty());
    }

    #[test]
    fn test_time_override_crud() {
        let db = create_db();
        let id = db.add_time_override("model-a", 100, 200, 10.0, 20.0, 1.0, 5.0, "test").unwrap();
        assert!(id > 0);
        let rules = db.get_all_time_overrides().unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].model_id, "model-a");
        assert_eq!(rules[0].label, "test");

        db.update_time_override(id, 100, 300, 15.0, 25.0, 1.5, 6.0, "updated").unwrap();
        let rules = db.get_all_time_overrides().unwrap();
        assert_eq!(rules[0].label, "updated");
        assert_eq!(rules[0].end_time, 300);
    }

    #[test]
    fn test_time_override_tier() {
        let db = create_db();
        db.add_time_override("model-a", 100, 200, 10.0, 20.0, 1.0, 5.0, "test").unwrap();
        db.add_time_override_tier("model-a", 100, 200, 5000, 15.0, 30.0, 1.5, 7.5).unwrap();
        let rules = db.get_all_time_overrides().unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].context_tiers.len(), 1);
        assert_eq!(rules[0].context_tiers[0].threshold, 5000);
    }

    #[test]
    fn test_delete_time_override_group() {
        let db = create_db();
        db.add_time_override("model-a", 100, 200, 10.0, 20.0, 1.0, 5.0, "test").unwrap();
        db.delete_time_override_group("model-a", 100, 200).unwrap();
        assert!(db.get_all_time_overrides().unwrap().is_empty());
    }

    #[test]
    fn test_cloud_pricing_roundtrip() {
        let db = create_db();
        let data = crate::models::CloudPricingData {
            version: 3,
            updated_at: 1700000000,
            currency: "RMB".to_string(),
            families: vec![
                crate::models::PricingFamily {
                    id: "gpt".to_string(),
                    label: "GPT".to_string(),
                },
            ],
            models: vec![
                crate::models::CloudPricingModel {
                    model_id: "model-a".to_string(),
                    input_cost_per_million: 10.0,
                    output_cost_per_million: 20.0,
                    cache_read_cost_per_million: 1.0,
                    cache_creation_cost_per_million: 5.0,
                    context_tiers: vec![crate::models::ContextTier {
                        id: None,
                        threshold: 5000,
                        input_cost_per_million: 15.0,
                        output_cost_per_million: 30.0,
                        cache_read_cost_per_million: 1.5,
                        cache_creation_cost_per_million: 7.5,
                        daily_slots: vec![],
                    }],
                    time_rules: vec![crate::models::CloudPricingTimeRule {
                        model_id: "model-a".to_string(),
                        label: "折扣".to_string(),
                        start_time: 100,
                        end_time: 200,
                        input_cost_per_million: 5.0,
                        output_cost_per_million: 10.0,
                        cache_read_cost_per_million: 0.5,
                        cache_creation_cost_per_million: 2.5,
                        context_tiers: vec![],
                        daily_slots: vec![],
                    }],
                    aliases: vec!["model-a-alias".to_string()],
                    alias_patterns: vec![],
                    no_cache_support: false,
                    family: "gpt".to_string(),
                    daily_slots: vec![],
                },
            ],
        };
        db.save_cloud_pricing(&data).unwrap();
        let (base, tiers, cloud_time_rules, _cloud_aliases, _no_cache_models, model_families) = db.load_cloud_pricing().unwrap();
        assert_eq!(base.len(), 1);
        assert_eq!(base[0].model_id, "model-a");
        assert!(tiers.contains_key("model-a"));
        assert_eq!(tiers["model-a"].len(), 1);
        assert_eq!(tiers["model-a"][0].threshold, 5000);
        assert!(cloud_time_rules.contains_key("model-a"));
        assert_eq!(cloud_time_rules["model-a"].len(), 1);
        assert_eq!(cloud_time_rules["model-a"][0].label, "折扣");
        assert_eq!(model_families.get("model-a").map(|s| s.as_str()), Some("gpt"));
        let families = db.load_cloud_families().unwrap();
        assert_eq!(families.len(), 1);
        assert_eq!(families[0].id, "gpt");
    }

    #[test]
    fn test_cloud_pricing_version() {
        let db = create_db();
        let data = crate::models::CloudPricingData {
            version: 5,
            updated_at: 1700000000,
            currency: "RMB".to_string(),
            families: vec![],
            models: vec![],
        };
        db.save_cloud_pricing(&data).unwrap();
        assert_eq!(db.get_setting("cloud_pricing_version").unwrap(), "5");
    }

    #[test]
    fn test_migrate_v18_creates_model_map_and_resets_antigravity_cursor() {
        let mut db = create_db();
        db.conn()
            .execute_batch("DROP TABLE IF EXISTS antigravity_model_map;")
            .unwrap();
        db.conn()
            .execute(
                "INSERT INTO session_log_sync (file_path, source, last_modified, last_synced_at)
                 VALUES ('/ag/s1', 'Antigravity', 123, 456), ('/dsh/s2', 'DSH', 789, 101)",
                [],
            )
            .unwrap();

        db.migrate_v18().unwrap();

        let ag_sync: i64 = db
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM session_log_sync WHERE source = 'Antigravity'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let dsh_sync: i64 = db
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM session_log_sync WHERE source = 'DSH'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(ag_sync, 0);
        assert_eq!(dsh_sync, 1);
        assert_eq!(db.get_schema_version(), 18);
        assert!(db.load_antigravity_model_map().unwrap().is_empty());
    }

    #[test]
    fn test_antigravity_model_map_seed_overwrite_and_backfill() {
        let db = create_db();
        // 预先写入两条历史记录：一条是尚未映射的占位符，另一条已是真实模型名（不应被改）
        AppDbService::insert_session_log_on_conn(
            db.conn(),
            "Antigravity",
            "Antigravity:cp-unknown",
            "s1",
            "MODEL_PLACEHOLDER_M999",
            "Antigravity",
            1000,
            200,
            5000,
            0,
            100,
            500,
            0,
        )
        .unwrap();
        AppDbService::insert_session_log_on_conn(
            db.conn(),
            "Antigravity",
            "Antigravity:chat-existing",
            "s1",
            "gemini-3.8-flash",
            "Antigravity",
            100,
            20,
            0,
            0,
            100,
            500,
            100,
        )
        .unwrap();

        // 运行期观察到 M318 最新名为 gemini-3.8-flash-n
        AppDbService::upsert_antigravity_model_map_on_conn(
            db.conn(),
            &[("MODEL_PLACEHOLDER_M318", "gemini-3.8-flash-n")],
            true,
        )
        .unwrap();

        // 合并内置种子不应覆盖已有运行期观测值
        db.sync_antigravity_seed_model_map().unwrap();
        let map = db.load_antigravity_model_map().unwrap();
        assert_eq!(map.get("MODEL_PLACEHOLDER_M318").map(String::as_str), Some("gemini-3.8-flash-n"));
        assert_eq!(map.get("MODEL_PLACEHOLDER_M525").map(String::as_str), Some("gemini-4-hydrogen"));

        // 后续新增 M999 映射并回刷：仅 cp-unknown 应变成新模型 ID
        AppDbService::upsert_antigravity_model_map_on_conn(
            db.conn(),
            &[("MODEL_PLACEHOLDER_M999", "gemini-4-future")],
            true,
        )
        .unwrap();
        let updated = AppDbService::backfill_antigravity_model_ids_on_conn(db.conn()).unwrap();
        assert_eq!(updated, 1);

        let cp_model: String = db
            .conn()
            .query_row(
                "SELECT model FROM session_request_logs WHERE request_id = 'Antigravity:cp-unknown'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let chat_model: String = db
            .conn()
            .query_row(
                "SELECT model FROM session_request_logs WHERE request_id = 'Antigravity:chat-existing'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(cp_model, "gemini-4-future");
        assert_eq!(chat_model, "gemini-3.8-flash");
    }

    #[test]
    fn test_migrate_v19_backfills_sessions_and_drops_legacy_tables() {
        let conn = Connection::open_in_memory().unwrap();
        // 模拟 v18 老库表结构（sessions 仅 4 列，且存在旧表 session_titles / tasks / task_sessions）
        conn.execute_batch(
            "CREATE TABLE settings (key TEXT PRIMARY KEY, value TEXT NOT NULL, updated_at INTEGER);
             CREATE TABLE session_titles (session_id TEXT PRIMARY KEY, title TEXT NOT NULL, source TEXT);
             CREATE TABLE tasks (id INTEGER PRIMARY KEY AUTOINCREMENT, title TEXT NOT NULL);
             CREATE TABLE task_sessions (task_id INTEGER NOT NULL, session_id TEXT NOT NULL);
             CREATE TABLE sessions (
                 session_id TEXT PRIMARY KEY,
                 project_dir TEXT NOT NULL DEFAULT '',
                 title TEXT NOT NULL DEFAULT '',
                 source TEXT NOT NULL DEFAULT ''
             );
             INSERT INTO settings (key, value) VALUES ('schema_version', '18');
             INSERT INTO sessions (session_id, project_dir, title, source) VALUES
                 ('s-claude', '/repo/a', '修复登录', 'claudecode'),
                 ('s-proma', '工作区A', '', 'Proma'),
                 ('s-dsh', '/repo/b', '', 'DSH'),
                 ('s-nf', '', '', 'not_found');",
        )
        .unwrap();

        let mut db = AppDbService { db: conn };
        db.migrate_v19().unwrap();
        assert_eq!(db.get_schema_version(), 19);
        db.migrate_v20().unwrap();
        assert_eq!(db.get_schema_version(), 20);

        // 旧表应全部删除
        for tbl in ["session_titles", "tasks", "task_sessions"] {
            let exists: i64 = db
                .conn()
                .query_row(
                    "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1",
                    [tbl],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(exists, 0, "旧表 {} 应被删除", tbl);
        }

        let metas = db
            .get_session_metas(&[
                "s-claude".into(),
                "s-proma".into(),
                "s-dsh".into(),
                "s-nf".into(),
            ])
            .unwrap();
        assert!(!metas.contains_key("s-nf"), "not_found 占位行应被清除");
        let claude = metas.get("s-claude").unwrap();
        assert_eq!(claude.db_type, "CCS");
        assert_eq!(claude.client_type, "claude");
        assert_eq!(claude.project_kind, "local_path");

        let proma = metas.get("s-proma").unwrap();
        assert_eq!(proma.db_type, "Proma");
        assert_eq!(proma.client_type, "proma");
        assert_eq!(proma.project_kind, "workspace");

        let dsh = metas.get("s-dsh").unwrap();
        assert_eq!(dsh.db_type, "DSH");
        assert_eq!(dsh.client_type, "dsh");
        assert_eq!(dsh.project_kind, "local_path");
    }

    #[test]
    fn test_upsert_session_meta_preserves_existing_fields() {
        let db = create_db();
        // 先写入完整 DSH 会话元数据（会话扫描模式）
        db.upsert_session_meta("s1", "DSH", "dsh", "/repo/dsh", "local_path", "初始标题", false)
            .unwrap();
        // 插件模式传空 cwd / 空标题时不得抹掉已有目录和标题
        db.upsert_session_meta("s1", "DSH", "dsh", "", "none", "", false)
            .unwrap();
        let meta = db.get_session_metas(&["s1".into()]).unwrap();
        let m = meta.get("s1").unwrap();
        assert_eq!(m.project_dir, "/repo/dsh");
        assert_eq!(m.project_kind, "local_path");
        assert_eq!(m.title, "初始标题");

        // overwrite_title = true 允许用新标题覆盖旧标题（如 PI/Proma 重命名）
        db.upsert_session_meta("s1", "DSH", "dsh", "", "none", "更新后的标题", true)
            .unwrap();
        let meta2 = db.get_session_metas(&["s1".into()]).unwrap();
        assert_eq!(meta2.get("s1").unwrap().title, "更新后的标题");
        assert_eq!(meta2.get("s1").unwrap().project_dir, "/repo/dsh");
    }
}
