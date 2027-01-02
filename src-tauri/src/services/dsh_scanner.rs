//! DSH(DeepSeek Harness)本地会话用量扫描入库
//!
//! 支持两种数据来源(settings 表 `dsh_use_plugin` 切换,缺省会话扫描):
//! - **会话扫描**:扫描 `~/.dsh/sessions/<编码项目目录>/session-<uuid>/session.jsonl.zstd`,
//!   zstd 解压后提取 `assistant/message` 事件的 usage。
//! - **插件数据**:扫描插件 dsh-token-usage 写入的 `~/.dsh/token-usage/usage-*.jsonl`
//!   (见 [`crate::services::dsh_plugin_scanner`])。
//!
//! 两种来源解析出的行统一为 [`ParsedRow`],经 [`scan_file_incremental`] 增量写入
//! 应用自有库 `pricing.db::session_request_logs`(通用表,source='dsh',
//! request_id = "dsh:" + 消息 id,两种来源请求级去重)。
//!
//! 增量机制参考 cc-switch 的 session_usage.rs:
//! - session_log_sync 表记录 (file_path, source) → (mtime 纳秒, 行 offset)
//! - 文件 mtime 未变则跳过整文件
//! - mtime 变了则全量解压(zstd 无法流式 seek),只处理 last_offset 之后的新行,
//!   INSERT OR IGNORE 主键去重,推进 offset
//!
//! 数据格式见 DSH_INTEGRATION_HANDOFF.md §1(已验证):
//! - assistant/message 的 data.usage(inputTokens/outputTokens/cacheReadTokens/cacheWriteTokens)
//! - data.message.source.model(缺失 fallback data.message.model → "unknown")
//! - data.message.id(去重 key)
//! - time 毫秒 → /1000 转秒
//! - assistant/chunk 的 usage 是快照,忽略(避免重复计数)

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde_json::Value;

use crate::services::app_db::AppDbService;

/// DSH 数据源标识(也用作 provider_id 与 session_request_logs.source)
pub const DSH_SOURCE: &str = "DSH";

/// 数据来源模式设置 key(settings 表):"1" 使用插件数据,其余走会话扫描
pub const SETTING_DSH_USE_PLUGIN: &str = "dsh_use_plugin";

/// 插件数据目录自定义设置 key(settings 表):非空时覆盖默认解析
/// (插件新版支持自定义数据目录,用户在此显式指定其路径)
pub const SETTING_DSH_PLUGIN_DATA_DIR: &str = "dsh_plugin_data_dir";

/// 一条已解析的用量行(会话事件解析 / 插件记录解析的统一结构)
#[derive(Debug, Clone)]
pub struct ParsedRow {
    /// 原始请求标识(会话事件:message.id;插件记录:requestId)
    pub request_id: String,
    pub session_id: Option<String>,
    pub model: String,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read: i64,
    pub cache_creation: i64,
    pub created_at: i64,
    /// 项目归属(如 DSH session 事件的 cwd);空串表示无
    pub project: String,
    /// 会话标题(如 DSH 首条用户消息);空串表示无
    pub title: String,
    /// 延迟(毫秒);无则 0
    pub latency: i64,
    /// 首字时间(毫秒);无则 0
    pub first_token_latency: i64,
}

/// 扫描结果(序列化给前端)
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DshScanResult {
    pub files_scanned: u32,
    pub imported: u32,
    pub skipped: u32,
    pub errors: u32,
    pub total_records: i64,
}

/// 读取 DSH 日志文件(会话/插件 JSONL 共用)并解压为文本。
///
/// 兼容 zstd 压缩(magic bytes `28 b5 2f fd`)与明文 JSONL 两种格式。
/// 解压/解码失败返回 Err(由调用方捕获后跳过该文件)。
fn read_log_file(path: &Path) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("读取文件失败: {}", e))?;
    let is_zstd = bytes.len() >= 4 && bytes[0..4] == [0x28, 0xb5, 0x2f, 0xfd];
    if is_zstd {
        let decoded = zstd::decode_all(bytes.as_slice())
            .map_err(|e| format!("zstd 解压失败: {}", e))?;
        String::from_utf8(decoded).map_err(|e| format!("UTF-8 解码失败: {}", e))
    } else {
        String::from_utf8(bytes).map_err(|e| format!("UTF-8 解码失败: {}", e))
    }
}

/// 会话事件流的跨行时序状态。
///
/// DSH 会话事件按序追加:`step/start` → 若干 `assistant/chunk` → `assistant/message`。
/// 耗时取 `assistant/message` 到达时间、首字取首个 `assistant/chunk` 到达时间,
/// 二者均以该 step 的 `step/start` 时间为起点(与 CCS/ZCode 的"单次请求"口径一致)。
#[derive(Debug, Default)]
struct DshParseState {
    /// 当前会话 id(`session` 事件携带)
    session_id: Option<String>,
    /// 当前会话 cwd(`session` 事件携带)
    cwd: Option<String>,
    /// 当前会话标题（`session/title` last-wins 覆盖，否则回退 `session.data.title` 或首条用户消息）
    title: Option<String>,
    /// 是否已见过显式 `session/title`（用于保证兜底用户消息不会覆盖正式标题）
    has_explicit_title: bool,
    /// 父会话 id（仅 `origin` 为 `subagent`/`side` 时记录，普通 fork 保持空）
    parent_session_id: Option<String>,
    /// 子代理展示名（来自 `subagent/descriptor`）
    agent_name: Option<String>,
    /// 本父会话 `subagent/catalog` 声明的直接子代理列表：(child_id, agent_name)
    child_catalog: Vec<(String, String)>,
    /// 当前 step 的 turn 编号
    step_turn: i64,
    /// 当前 step 的 step 编号
    step_index: i64,
    /// 当前 step 的 `step/start` 事件时间(毫秒);0 表示未知
    step_start_ms: i64,
    /// 当前 step 首个 `assistant/chunk` 到达时间(毫秒);0 表示未见
    first_chunk_ms: i64,
}

fn format_dsh_agent_name(name: Option<&str>, label: Option<&str>, origin: Option<&str>) -> String {
    let n = name.map(str::trim).filter(|s| !s.is_empty());
    let l = label.map(str::trim).filter(|s| !s.is_empty());
    match (n, l) {
        (Some(name), Some(label)) if name != label => format!("{} · {}", name, label),
        (Some(name), _) => name.to_string(),
        (None, Some(label)) => label.to_string(),
        (None, None) => {
            if origin == Some("side") {
                "side".to_string()
            } else {
                "subagent".to_string()
            }
        }
    }
}

/// 解析一行 DSH 会话事件。
///
/// - `session` 事件:记录 session id、cwd 与 subagent/side 的 parentSession 到 `state`,返回 None
/// - `session/title` 事件:last-wins 更新 `state.title`,返回 None
/// - `subagent/catalog` / `subagent/descriptor` 事件:记录子代理归属与名称到 `state`,返回 None
/// - `step/start` 事件:记录该 step 起点时间并重置首字游标,返回 None
/// - `assistant/chunk` 事件:记录当前 step 首个 chunk 的到达时间(即首字),返回 None
/// - `assistant/message` 事件:提取 usage + model,并按 `state` 推算耗时与首字,返回 Some(ParsedRow)
/// - 其他事件:返回 None
///
/// 解析失败(非 JSON 等)返回 None,容忍不完整行。
fn parse_dsh_line(line: &str, state: &mut DshParseState) -> Option<ParsedRow> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    let v: Value = serde_json::from_str(line).ok()?;
    let event_type = v.get("type").and_then(|t| t.as_str()).unwrap_or("");
    let time_ms = v.get("time").and_then(|t| t.as_i64()).unwrap_or(0);

    if event_type == "session" {
        if let Some(data) = v.get("data") {
            if let Some(id) = data.get("id").and_then(|i| i.as_str()) {
                state.session_id = Some(id.to_string());
            }
            // 项目归属:session 事件携带的 cwd(实勘确认存在)
            if let Some(cwd) = data.get("cwd").and_then(|c| c.as_str()) {
                state.cwd = Some(cwd.to_string());
            }
            // 仅当 origin 为 subagent / side 时记录父会话，普通 fork 保持独立根会话
            let origin = data.get("origin").and_then(|o| o.as_str());
            if matches!(origin, Some("subagent") | Some("side")) {
                if let Some(parent) = data
                    .get("parentSession")
                    .and_then(|p| p.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    state.parent_session_id = Some(parent.to_string());
                }
                if state.agent_name.is_none() && origin == Some("side") {
                    state.agent_name = Some("side".to_string());
                }
            }
            if !state.has_explicit_title {
                if let Some(t) = data.get("title").and_then(|x| x.as_str()) {
                    let cleaned = clean_dsh_title(t);
                    if !cleaned.is_empty() {
                        state.title = Some(cleaned);
                    }
                }
            }
        }
        return None;
    }

    // DSH 官方标题事件：重命名、自动标题与兜底标题均追加为 session/title，最后一条生效
    if event_type == "session/title" {
        if let Some(t) = v.get("data").and_then(|d| d.get("title")).and_then(|x| x.as_str()) {
            let cleaned = clean_dsh_title(t);
            if !cleaned.is_empty() {
                state.title = Some(cleaned);
                state.has_explicit_title = true;
            }
        }
        return None;
    }

    // 父会话记录的直接子代理目录：childId / name / label / mode
    if event_type == "subagent/catalog" {
        if let Some(data) = v.get("data") {
            if let Some(child_id) = data
                .get("childId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                let name = data.get("name").and_then(Value::as_str);
                let label = data.get("label").and_then(Value::as_str);
                let display = format_dsh_agent_name(name, label, Some("subagent"));
                state.child_catalog.push((child_id.to_string(), display));
            }
        }
        return None;
    }

    // 子会话自身的 descriptor（填充 label，不覆盖父 catalog 的 name）
    if event_type == "subagent/descriptor" {
        if let Some(data) = v.get("data") {
            let label = data.get("label").and_then(Value::as_str);
            if let Some(l) = label.map(str::trim).filter(|s| !s.is_empty()) {
                state.agent_name = Some(l.to_string());
            }
        }
        return None;
    }

    // 兜底：若整文件没有 session/title，捕获首条用户消息作为标题
    if !state.has_explicit_title
        && state.title.is_none()
        && matches!(event_type, "user/message" | "user" | "turn/start")
    {
        if let Some(text) = extract_dsh_user_text(&v) {
            let cleaned = clean_dsh_title(&text);
            if !cleaned.is_empty() {
                state.title = Some(cleaned);
            }
        }
    }

    if event_type == "step/start" {
        let data = v.get("data")?;
        state.step_turn = data.get("turn").and_then(|x| x.as_i64()).unwrap_or(0);
        state.step_index = data.get("step").and_then(|x| x.as_i64()).unwrap_or(0);
        state.step_start_ms = time_ms;
        state.first_chunk_ms = 0;
        return None;
    }

    if event_type == "assistant/chunk" {
        if state.first_chunk_ms == 0 && time_ms > 0 {
            if let Some(data) = v.get("data") {
                let turn = data.get("turn").and_then(|x| x.as_i64()).unwrap_or(0);
                let step = data.get("step").and_then(|x| x.as_i64()).unwrap_or(0);
                if turn == state.step_turn && step == state.step_index {
                    state.first_chunk_ms = time_ms;
                }
            }
        }
        return None;
    }

    if event_type != "assistant/message" {
        return None;
    }

    let data = v.get("data")?;
    let message = data.get("message")?;
    let usage = data.get("usage")?;

    let request_id = message.get("id").and_then(|i| i.as_str())?.to_string();

    // 时序推算:仅当事件确属当前 step 且起点已知时计算,否则安全回退 0
    // (增量扫描首行可能落在 step 中间,此时 step/start 不在本批可见范围内)
    let in_step = data.get("turn").and_then(|x| x.as_i64()).unwrap_or(0) == state.step_turn
        && data.get("step").and_then(|x| x.as_i64()).unwrap_or(0) == state.step_index;
    let (latency, first_token_latency) =
        if in_step && state.step_start_ms > 0 && time_ms > state.step_start_ms {
            let ttft = if state.first_chunk_ms > state.step_start_ms {
                state.first_chunk_ms - state.step_start_ms
            } else {
                0
            };
            (time_ms - state.step_start_ms, ttft)
        } else {
            (0, 0)
        };

    // model: message.source.model → message.model → "unknown"
    let model = message
        .get("source")
        .and_then(|s| s.get("model"))
        .and_then(|m| m.as_str())
        .or_else(|| message.get("model").and_then(|m| m.as_str()))
        .unwrap_or("unknown")
        .to_string();

    let num = |key: &str| -> i64 {
        usage
            .get(key)
            .and_then(|x| x.as_u64())
            .map(|n| n as i64)
            .unwrap_or(0)
    };
    let input_tokens = num("inputTokens");
    let output_tokens = num("outputTokens");
    let cache_read = num("cacheReadTokens");
    let cache_creation = num("cacheWriteTokens");

    // time 毫秒 → 秒
    let created_at = (time_ms / 1000) as i64;

    Some(ParsedRow {
        request_id,
        session_id: state.session_id.clone(),
        model,
        input_tokens,
        output_tokens,
        cache_read,
        cache_creation,
        created_at,
        project: state.cwd.clone().unwrap_or_default(),
        title: state.title.clone().unwrap_or_default(),
        latency,
        first_token_latency,
    })
}

/// 返回文件 mtime 的纳秒时间戳(照搬 cc-switch metadata_modified_nanos)
pub(crate) fn metadata_modified_nanos(metadata: &std::fs::Metadata) -> i64 {
    metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

fn is_dsh_session_file(path: &Path) -> bool {
    let name = match path.file_name().and_then(|n| n.to_str()) {
        Some(n) => n,
        None => return false,
    };
    name.ends_with(".zstd") || name.ends_with(".jsonl")
}

fn walk_dir_recursive(dir: &Path, out: &mut Vec<PathBuf>) {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk_dir_recursive(&path, out);
        } else if is_dsh_session_file(&path) {
            out.push(path);
        }
    }
}

/// 收集 `~/.dsh/sessions/` 下所有 .zstd/.jsonl 会话文件(排序保证增量稳定)
fn walk_dsh_session_files(dsh_dir: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let sessions_dir = dsh_dir.join("sessions");
    if sessions_dir.is_dir() {
        walk_dir_recursive(&sessions_dir, &mut files);
    }
    files.sort();
    files
}

/// 返回 DSH sessions 目录下最新会话文件的元数据(供 refresh 的 mtime 检测)
pub fn latest_session_file_mtime(dsh_dir: &Path) -> Option<std::fs::Metadata> {
    walk_dsh_session_files(dsh_dir)
        .into_iter()
        .filter_map(|p| std::fs::metadata(&p).ok())
        .max_by_key(|m| metadata_modified_nanos(m))
}

/// 对单个 JSONL 日志文件执行增量扫描(会话事件 / 插件记录共用)。
///
/// 文件 mtime 未变 → 整文件跳过返回 (0,0)。
/// 否则全量读取并逐行调用 parse(parse 返回 None 的行跳过);仅 last_offset
/// 之后的新行入库,旧行只用于重建状态型解析器的跨行上下文。
/// 事务内 INSERT OR IGNORE + 推进 offset。
pub fn scan_file_incremental(
    app_db: &AppDbService,
    source: &str,
    file_path: &Path,
    mut parse: impl FnMut(&str) -> Option<ParsedRow>,
) -> Result<(u32, u32), String> {
    let file_path_str = file_path.to_string_lossy().to_string();
    let metadata = std::fs::metadata(file_path)
        .map_err(|e| format!("读取文件元数据失败: {}", e))?;
    let file_modified = metadata_modified_nanos(&metadata);

    let (last_modified, last_offset) = app_db
        .get_session_log_sync_state(source, &file_path_str)
        .unwrap_or((0, 0));

    if file_modified <= last_modified {
        return Ok((0, 0));
    }

    let text = read_log_file(file_path)?;

    let conn = app_db.conn();
    let tx = conn
        .unchecked_transaction()
        .map_err(|e| format!("开启事务失败: {}", e))?;

    let mut imported = 0u32;
    let mut skipped = 0u32;
    let mut line_offset = 0i64;

    for line in text.lines() {
        line_offset += 1;
        // 状态型解析器(DSH 会话事件)必须看到全部行才能重建跨行时序(step/start
        // → assistant/chunk → assistant/message),故旧行仍调用 parse 但不入库。
        let is_new = line_offset > last_offset;
        if let Some(msg) = parse(line) {
            if !is_new {
                continue;
            }
            // 任一计费维度 > 0 即导入(照搬 cc-switch has_billable_token)
            let has_billable = msg.input_tokens > 0
                || msg.output_tokens > 0
                || msg.cache_read > 0
                || msg.cache_creation > 0;
            if !has_billable {
                continue;
            }
            let request_id = format!("{}:{}", source, msg.request_id);
            match AppDbService::insert_session_log_on_conn(
                &tx,
                source,
                &request_id,
                msg.session_id.as_deref().unwrap_or(""),
                &msg.model,
                source,
                msg.input_tokens,
                msg.output_tokens,
                msg.cache_read,
                msg.cache_creation,
                msg.created_at,
                msg.latency,
                msg.first_token_latency,
            ) {
                Ok(true) => imported += 1,
                Ok(false) => skipped += 1,
                Err(e) => {
                    log::warn!("[DSH-SYNC] 插入失败 ({}): {}", msg.request_id, e);
                    skipped += 1;
                }
            }
            // 会话元数据入库（项目归属或标题非空时写入，空串不覆盖已有值）
            if !msg.project.is_empty() || !msg.title.is_empty() {
                if let Some(sid) = msg.session_id.as_deref() {
                    if !sid.is_empty() {
                        let (db_type, client_type, project_kind) = match source {
                            "DSH" | "dsh" => ("DSH", "dsh", "local_path"),
                            "Proma" | "proma" => ("Proma", "proma", "workspace"),
                            "Kimi" | "kimi" => ("Kimi", "kimi", "local_path"),
                            "PI" | "pi" => ("PI", "pi", "local_path"),
                            other => (other, other, "local_path"),
                        };
                        let _ = AppDbService::upsert_session_meta_on_conn(
                            &tx,
                            sid,
                            db_type,
                            client_type,
                            &msg.project,
                            project_kind,
                            &msg.title,
                            false,
                        );
                    }
                }
            }
        }
    }

    AppDbService::update_session_log_sync_on_conn(
        &tx,
        source,
        &file_path_str,
        file_modified,
        line_offset,
    )?;
    tx.commit().map_err(|e| format!("提交事务失败: {}", e))?;

    Ok((imported, skipped))
}

/// 对指定目录执行会话文件扫描(可测入口,不依赖 ~/.dsh 固定路径)。
pub fn scan_dsh_in(app_db: &AppDbService, dsh_dir: &Path) -> Result<DshScanResult, String> {
    if !dsh_dir.is_dir() {
        let total = app_db.get_session_log_count(DSH_SOURCE).unwrap_or(0);
        return Ok(DshScanResult {
            files_scanned: 0,
            imported: 0,
            skipped: 0,
            errors: 0,
            total_records: total,
        });
    }
    let files = walk_dsh_session_files(dsh_dir);
    let mut imported = 0u32;
    let mut skipped = 0u32;
    let mut errors = 0u32;
    for f in &files {
        // 每个文件独立重建时序状态:文件按追加序写入,step/start 必先于其 message
        let mut state = DshParseState::default();
        match scan_file_incremental(app_db, DSH_SOURCE, f, |line| {
            parse_dsh_line(line, &mut state)
        }) {
            Ok((imp, skp)) => {
                imported += imp;
                skipped += skp;
                persist_dsh_parse_state_meta(app_db, &state);
            }
            Err(e) => {
                log::warn!("[DSH-SYNC] 文件处理失败 {}: {}", f.display(), e);
                errors += 1;
            }
        }
    }
    // 轻量存量元数据回填：若有历史 DSH 会话已入账但缺标题/cwd/父子归属，扫描文件补齐（不重扫用量行）
    if let Ok(missing) = app_db.find_sessions_missing_title(DSH_SOURCE) {
        if !missing.is_empty() {
            backfill_dsh_session_metadata(app_db, &files, Some(&missing));
        }
    }

    let total = app_db.get_session_log_count(DSH_SOURCE).unwrap_or(0);
    Ok(DshScanResult {
        files_scanned: files.len() as u32,
        imported,
        skipped,
        errors,
        total_records: total,
    })
}

fn clean_dsh_title(raw: &str) -> String {
    let first_line = raw
        .trim()
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("");
    let cleaned = first_line.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = cleaned.chars().take(80).collect();
    if cleaned.chars().count() > 80 {
        out.push('…');
    }
    out
}

fn extract_dsh_user_text(v: &Value) -> Option<String> {
    let data = v.get("data").unwrap_or(v);
    // 兼容 data.content / data.text / data.prompt / data.message.content（字符串或内容块数组）
    for key in ["content", "text", "prompt"] {
        if let Some(val) = data.get(key) {
            if let Some(s) = extract_content_text(val) {
                return Some(s);
            }
        }
    }
    if let Some(msg) = data.get("message") {
        if let Some(val) = msg.get("content") {
            if let Some(s) = extract_content_text(val) {
                return Some(s);
            }
        }
    }
    None
}

fn extract_content_text(val: &Value) -> Option<String> {
    match val {
        Value::String(s) if !s.trim().is_empty() => Some(s.clone()),
        Value::Array(arr) => {
            let joined: String = arr
                .iter()
                .filter_map(|item| {
                    item.get("text")
                        .and_then(Value::as_str)
                        .or_else(|| item.as_str())
                })
                .collect::<Vec<_>>()
                .join(" ");
            if joined.trim().is_empty() { None } else { Some(joined) }
        }
        _ => None,
    }
}

/// 将单次解析出的 DSH 会话状态（含 session/title、cwd、subagent 父子关系与 child_catalog）持久化到 sessions 表
fn persist_dsh_parse_state_meta(app_db: &AppDbService, state: &DshParseState) {
    let Some(sid) = state.session_id.as_deref().filter(|s| !s.is_empty()) else {
        return;
    };
    let cwd = state.cwd.as_deref().unwrap_or("");
    let title = state.title.as_deref().unwrap_or("");
    let parent = state.parent_session_id.as_deref().unwrap_or("");
    let agent = state.agent_name.as_deref().unwrap_or("");
    let has_self = !cwd.is_empty() || !title.is_empty() || !parent.is_empty() || !agent.is_empty();
    if !has_self && state.child_catalog.is_empty() {
        return;
    }

    let conn = app_db.conn();
    let Ok(tx) = conn.unchecked_transaction() else {
        return;
    };
    if has_self {
        let kind = if cwd.is_empty() { "none" } else { "local_path" };
        let _ = AppDbService::upsert_session_meta_with_parent_on_conn(
            &tx,
            sid,
            DSH_SOURCE,
            "dsh",
            cwd,
            kind,
            title,
            parent,
            agent,
            state.has_explicit_title,
        );
    }
    for (child_id, child_agent) in &state.child_catalog {
        if child_id == sid {
            continue;
        }
        let _ = AppDbService::upsert_session_meta_with_parent_on_conn(
            &tx,
            child_id,
            DSH_SOURCE,
            "dsh",
            "",
            "none",
            "",
            sid,
            child_agent,
            false,
        );
    }
    let _ = tx.commit();
}

/// 对 DSH 会话文件执行元数据回填（补齐 `session/title`、cwd、subagent 父子关系与 catalog）。
/// `only_ids = Some(set)` 时仍会保留父会话中的 `subagent/catalog` 写入。
fn backfill_dsh_session_metadata(
    app_db: &AppDbService,
    files: &[PathBuf],
    only_ids: Option<&std::collections::HashSet<String>>,
) -> usize {
    let conn = app_db.conn();
    let Ok(tx) = conn.unchecked_transaction() else {
        return 0;
    };
    let mut updated = 0usize;
    for f in files {
        let Ok(text) = read_log_file(f) else {
            continue;
        };
        let mut state = DshParseState::default();
        for line in text.lines() {
            let trimmed = line.trim();
            if trimmed.is_empty() {
                continue;
            }
            // 快速跳过高频流式 chunk 与正文消息，避免对大文件反序列化无用行
            if trimmed.contains("\"assistant/chunk\"") || trimmed.contains("\"assistant/message\"") {
                continue;
            }
            let _ = parse_dsh_line(trimmed, &mut state);
        }
        let Some(sid) = state.session_id.as_deref().filter(|s| !s.is_empty()) else {
            continue;
        };
        let should_write_self = only_ids.map(|set| set.contains(sid)).unwrap_or(true);
        if should_write_self {
            let cwd = state.cwd.as_deref().unwrap_or("");
            let title = state.title.as_deref().unwrap_or("");
            let parent = state.parent_session_id.as_deref().unwrap_or("");
            let agent = state.agent_name.as_deref().unwrap_or("");
            if !cwd.is_empty() || !title.is_empty() || !parent.is_empty() || !agent.is_empty() {
                let kind = if cwd.is_empty() { "none" } else { "local_path" };
                let _ = AppDbService::upsert_session_meta_with_parent_on_conn(
                    &tx,
                    sid,
                    DSH_SOURCE,
                    "dsh",
                    cwd,
                    kind,
                    title,
                    parent,
                    agent,
                    state.has_explicit_title,
                );
                updated += 1;
            }
        }
        for (child_id, child_agent) in &state.child_catalog {
            if child_id == sid {
                continue;
            }
            let _ = AppDbService::upsert_session_meta_with_parent_on_conn(
                &tx,
                child_id,
                DSH_SOURCE,
                "dsh",
                "",
                "none",
                "",
                sid,
                child_agent,
                false,
            );
            updated += 1;
        }
    }
    if updated > 0 {
        let _ = tx.commit();
    }
    updated
}

// ========== 插件 sessions.json 与统一元数据同步 ==========

/// 记录各 `sessions.json` 上次同步时的 (mtime_nanos, len)，未变则跳过
static DSH_SESSIONS_JSON_STAMPS: Mutex<Option<HashMap<PathBuf, (i64, u64)>>> = Mutex::new(None);
/// 记录原生 `~/.dsh/sessions` 目录上次元数据回填的最新文件 mtime，未变则跳过
static DSH_NATIVE_META_STAMPS: Mutex<Option<HashMap<PathBuf, i64>>> = Mutex::new(None);

/// 读取 `dsh-token-usage` 插件维护的 `sessions.json`，同步标题、工作区 cwd 与子代理父子归属到 `pricing.db::sessions`。
///
/// 严格对齐 `dsh-token-usage::buildLineageIndex` 口径：
/// - 仅当 `origin` 为 `"subagent" | "side"` 或 `subagentMode == "external"` 且 `parentSession` 非空时写入 `parent_session_id`；
/// - 普通分支会话（fork，仅含 `parentSession` 但 `origin` 非 subagent/side）保持独立会话，不折叠进父会话。
pub(crate) fn sync_dsh_sessions_json(
    app_db: &AppDbService,
    json_path: &Path,
) -> Result<usize, String> {
    if !json_path.is_file() {
        return Ok(0);
    }
    let text = std::fs::read_to_string(json_path)
        .map_err(|e| format!("读取 DSH sessions.json 失败: {}", e))?;
    let root: Value = serde_json::from_str(&text)
        .map_err(|e| format!("解析 DSH sessions.json 失败: {}", e))?;
    let Some(map) = root.as_object() else {
        return Ok(0);
    };
    if map.is_empty() {
        return Ok(0);
    }

    let conn = app_db.conn();
    let tx = conn
        .unchecked_transaction()
        .map_err(|e| format!("开启 DSH sessions.json 同步事务失败: {}", e))?;

    let mut synced = 0usize;
    for (sid, entry) in map {
        let Some(obj) = entry.as_object() else {
            continue;
        };
        if sid.trim().is_empty() {
            continue;
        }
        let title = obj
            .get("title")
            .and_then(Value::as_str)
            .map(clean_dsh_title)
            .unwrap_or_default();
        let cwd = obj
            .get("cwd")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");
        let origin = obj.get("origin").and_then(Value::as_str);
        let subagent_mode = obj.get("subagentMode").and_then(Value::as_str);
        let raw_parent = obj
            .get("parentSession")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or("");

        // 严格仅归并子代理/旁路会话，普通分支（fork）保持独立
        let is_subagent_lineage = matches!(origin, Some("subagent") | Some("side"))
            || subagent_mode == Some("external");
        let parent_id = if is_subagent_lineage && !raw_parent.is_empty() && raw_parent != sid {
            raw_parent
        } else {
            ""
        };
        let agent_name = if !parent_id.is_empty() {
            let sname = obj.get("subagentName").and_then(Value::as_str);
            let slabel = obj.get("subagentLabel").and_then(Value::as_str);
            format_dsh_agent_name(sname, slabel, origin)
        } else {
            String::new()
        };

        if title.is_empty() && cwd.is_empty() && parent_id.is_empty() {
            continue;
        }
        let kind = if cwd.is_empty() { "none" } else { "local_path" };
        let _ = AppDbService::upsert_session_meta_with_parent_on_conn(
            &tx,
            sid,
            DSH_SOURCE,
            "dsh",
            cwd,
            kind,
            &title,
            parent_id,
            &agent_name,
            true,
        );
        synced += 1;
    }

    tx.commit()
        .map_err(|e| format!("提交 DSH sessions.json 同步事务失败: {}", e))?;
    Ok(synced)
}

/// 统一同步 DSH 会话元数据（供扫描与会话页查询共用，带 mtime 缓存避免重复 I/O）：
/// 1. 若插件目录下存在 `sessions.json`，优先同步（覆盖插件模式与混合模式，含原生标题、cwd 与子代理归属）；
/// 2. 若 `sessions.json` 缺失或仍有缺失元数据的 DSH 会话，兜底回填 `~/.dsh/sessions/` 原生会话日志。
pub fn sync_dsh_session_metadata(app_db: &AppDbService) -> usize {
    let mut synced = 0usize;
    let mut has_plugin_index = false;

    if let Ok(plugin_dir) = resolve_dsh_plugin_dir(app_db) {
        let json_path = plugin_dir.join("sessions.json");
        if json_path.is_file() {
            has_plugin_index = true;
            if let Ok(meta) = std::fs::metadata(&json_path) {
                let stamp = (metadata_modified_nanos(&meta), meta.len());
                let unchanged = DSH_SESSIONS_JSON_STAMPS
                    .lock()
                    .ok()
                    .and_then(|g| g.as_ref().and_then(|m| m.get(&json_path).copied()))
                    .map(|prev| prev == stamp && stamp.0 != 0)
                    .unwrap_or(false);
                if !unchanged {
                    match sync_dsh_sessions_json(app_db, &json_path) {
                        Ok(n) => {
                            synced += n;
                            if let Ok(mut g) = DSH_SESSIONS_JSON_STAMPS.lock() {
                                g.get_or_insert_with(HashMap::new).insert(json_path, stamp);
                            }
                        }
                        Err(e) => {
                            log::warn!("[DSH-SYNC] 同步 sessions.json 失败: {}", e);
                        }
                    }
                }
            }
        }
    }

    // 无插件 sessions.json，或还有缺失标题的 DSH 会话时，按目录最新 mtime 缓存补扫 ~/.dsh/sessions
    let need_native_fallback = !has_plugin_index
        || app_db
            .find_sessions_missing_title(DSH_SOURCE)
            .map(|s| !s.is_empty())
            .unwrap_or(false);
    if need_native_fallback {
        if let Ok(dsh_dir) = crate::utils::get_default_dsh_dir() {
            if let Some(latest) = latest_session_file_mtime(&dsh_dir) {
                let stamp = metadata_modified_nanos(&latest);
                let unchanged = DSH_NATIVE_META_STAMPS
                    .lock()
                    .ok()
                    .and_then(|g| g.as_ref().and_then(|m| m.get(&dsh_dir).copied()))
                    .map(|prev| prev == stamp && stamp != 0)
                    .unwrap_or(false);
                if !unchanged {
                    let files = walk_dsh_session_files(&dsh_dir);
                    let only_missing = if has_plugin_index {
                        app_db.find_sessions_missing_title(DSH_SOURCE).ok()
                    } else {
                        None
                    };
                    synced += backfill_dsh_session_metadata(app_db, &files, only_missing.as_ref());
                    if let Ok(mut g) = DSH_NATIVE_META_STAMPS.lock() {
                        g.get_or_insert_with(HashMap::new).insert(dsh_dir, stamp);
                    }
                }
            }
        }
    }

    synced
}

/// 扫描默认 DSH 目录(~/.dsh)并增量入库(会话扫描模式)。
pub fn scan_dsh(app_db: &AppDbService) -> Result<DshScanResult, String> {
    let dir = crate::utils::get_default_dsh_dir()?;
    scan_dsh_in(app_db, &dir)
}

// ========== 数据来源模式 ==========

/// 当前 DSH 数据来源是否为插件数据(settings 表 `dsh_use_plugin` = "1")。
pub fn dsh_use_plugin(app_db: &AppDbService) -> bool {
    app_db.get_setting(SETTING_DSH_USE_PLUGIN).as_deref() == Some("1")
}

/// 持久化 DSH 数据来源模式(开启插件数据 / 会话扫描)。
pub fn set_dsh_use_plugin(app_db: &AppDbService, use_plugin: bool) -> Result<(), String> {
    app_db.set_setting(SETTING_DSH_USE_PLUGIN, if use_plugin { "1" } else { "0" })
}

/// 按当前模式扫描 DSH 数据并增量入库(插件数据 / 会话扫描)。
pub fn scan_dsh_by_mode(app_db: &AppDbService) -> Result<DshScanResult, String> {
    let result = if dsh_use_plugin(app_db) {
        let dir = resolve_dsh_plugin_dir(app_db)?;
        crate::services::dsh_plugin_scanner::scan_plugin_in(app_db, &dir)
    } else {
        scan_dsh(app_db)
    };
    sync_dsh_session_metadata(app_db);
    result
}

/// 当前模式下 DSH 数据目录是否存在(用于数据源注册判断)。
pub fn dsh_source_dir_available(app_db: &AppDbService) -> bool {
    if dsh_use_plugin(app_db) {
        resolve_dsh_plugin_dir(app_db)
            .map(|d| d.is_dir())
            .unwrap_or(false)
    } else {
        crate::utils::get_default_dsh_dir()
            .map(|d| d.is_dir())
            .unwrap_or(false)
    }
}

/// 解析插件数据目录:settings 自定义目录非空时完全覆盖默认解析,
/// 否则回落 [`crate::utils::get_default_dsh_plugin_dir`]
/// (`$DSH_HOME/token-usage` 或 `~/.dsh/token-usage`)。
///
/// 自定义目录可能已不存在(如被删除),此时仍返回该路径,
/// 由调用方按 `plugin_installed` 等存在性状态呈现。
pub fn resolve_dsh_plugin_dir(app_db: &AppDbService) -> Result<PathBuf, String> {
    if let Some(custom) = app_db.get_setting(SETTING_DSH_PLUGIN_DATA_DIR) {
        let custom = custom.trim().to_string();
        if !custom.is_empty() {
            return Ok(PathBuf::from(custom));
        }
    }
    crate::utils::get_default_dsh_plugin_dir()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn assistant_msg(id: &str, model: &str, time_ms: u64, inp: u64, out: u64, cr: u64, cw: u64) -> String {
        serde_json::json!({
            "type": "assistant/message",
            "seq": 1,
            "time": time_ms,
            "data": {
                "turn": 1, "step": 1,
                "message": {
                    "role": "assistant",
                    "content": [],
                    "id": id,
                    "source": { "kind": "model", "provider": "opencode-go", "model": model }
                },
                "usage": {
                    "inputTokens": inp,
                    "outputTokens": out,
                    "cacheReadTokens": cr,
                    "cacheWriteTokens": cw
                }
            }
        })
        .to_string()
    }

    #[test]
    fn test_parse_assistant_message() {
        let line = assistant_msg("m1", "deepseek-v4-flash", 1786629109285, 14175, 220, 195072, 0);
        let mut state = DshParseState::default();
        let m = parse_dsh_line(&line, &mut state).expect("应解析出消息");
        assert_eq!(m.request_id, "m1");
        assert_eq!(m.model, "deepseek-v4-flash");
        assert_eq!(m.input_tokens, 14175);
        assert_eq!(m.output_tokens, 220);
        assert_eq!(m.cache_read, 195072);
        assert_eq!(m.cache_creation, 0);
        // 毫秒 → 秒
        assert_eq!(m.created_at, 1786629109285 / 1000);
        // 无 step/start 上下文时,时序安全回退 0
        assert_eq!(m.latency, 0);
        assert_eq!(m.first_token_latency, 0);
    }

    #[test]
    fn test_parse_model_fallback_to_message_model() {
        // 无 source.model,fallback 到 message.model
        let line = serde_json::json!({
            "type": "assistant/message",
            "time": 1000u64,
            "data": {
                "message": { "id": "m2", "model": "fallback-model" },
                "usage": { "inputTokens": 10, "outputTokens": 0, "cacheReadTokens": 0, "cacheWriteTokens": 0 }
            }
        })
        .to_string();
        let m = parse_dsh_line(&line, &mut DshParseState::default()).expect("应解析出消息");
        assert_eq!(m.model, "fallback-model");
    }

    #[test]
    fn test_parse_ignores_chunk() {
        let line = serde_json::json!({
            "type": "assistant/chunk",
            "time": 1000u64,
            "data": { "chunk": { "type": "usage", "usage": { "inputTokens": 999 } } }
        })
        .to_string();
        assert!(parse_dsh_line(&line, &mut DshParseState::default()).is_none());
    }

    #[test]
    fn test_parse_session_event_records_id() {
        let line = serde_json::json!({
            "type": "session",
            "time": 1000u64,
            "data": { "id": "sess-abc", "createdAt": 1000, "cwd": "/tmp" }
        })
        .to_string();
        let mut state = DshParseState::default();
        assert!(parse_dsh_line(&line, &mut state).is_none());
        assert_eq!(state.session_id.as_deref(), Some("sess-abc"));
        // session 事件的 cwd 应被记录（项目归属）
        assert_eq!(state.cwd.as_deref(), Some("/tmp"));

        // 后续 assistant/message 应带上该 session_id 与 cwd
        let msg = assistant_msg("m3", "m", 1000, 1, 0, 0, 0);
        let m = parse_dsh_line(&msg, &mut state).expect("应解析出消息");
        assert_eq!(m.session_id.as_deref(), Some("sess-abc"));
        assert_eq!(m.project, "/tmp");
    }

    #[test]
    fn test_parse_invalid_json_returns_none() {
        assert!(parse_dsh_line("not json", &mut DshParseState::default()).is_none());
        assert!(parse_dsh_line("", &mut DshParseState::default()).is_none());
        assert!(parse_dsh_line("   ", &mut DshParseState::default()).is_none());
    }

    /// 时序推算:step/start → 首个 assistant/chunk(首字) → assistant/message(耗时)
    #[test]
    fn test_parse_derives_latency_and_ttft_from_step_timeline() {
        let mut state = DshParseState::default();
        let start = serde_json::json!({
            "type": "step/start", "seq": 1, "time": 1_000_000u64,
            "data": { "turn": 1, "step": 1 }
        })
        .to_string();
        assert!(parse_dsh_line(&start, &mut state).is_none());
        let chunk = serde_json::json!({
            "type": "assistant/chunk", "seq": 2, "time": 1_003_964u64,
            "data": { "turn": 1, "step": 1, "chunk": { "type": "block-start", "index": 0 } }
        })
        .to_string();
        assert!(parse_dsh_line(&chunk, &mut state).is_none());
        let msg = serde_json::json!({
            "type": "assistant/message", "seq": 3, "time": 1_009_744u64,
            "data": {
                "turn": 1, "step": 1,
                "message": { "id": "m-ttft" },
                "usage": { "inputTokens": 10, "outputTokens": 100 }
            }
        })
        .to_string();
        let m = parse_dsh_line(&msg, &mut state).expect("应解析出消息");
        assert_eq!(m.latency, 9_744);
        assert_eq!(m.first_token_latency, 3_964);
    }

    /// 后续 chunk 不得覆盖首字;进入新 step 必须重置首字游标
    #[test]
    fn test_parse_keeps_first_chunk_and_resets_per_step() {
        let mut state = DshParseState::default();
        let step = |t: u64, turn: i64, s: i64| {
            serde_json::json!({ "type": "step/start", "time": t, "data": { "turn": turn, "step": s } })
                .to_string()
        };
        let chunk = |t: u64, turn: i64, s: i64| {
            serde_json::json!({ "type": "assistant/chunk", "time": t, "data": { "turn": turn, "step": s } })
                .to_string()
        };
        let msg = |t: u64, turn: i64, s: i64, id: &str| {
            serde_json::json!({
                "type": "assistant/message", "time": t,
                "data": { "turn": turn, "step": s, "message": { "id": id },
                          "usage": { "inputTokens": 1, "outputTokens": 1 } }
            })
            .to_string()
        };

        parse_dsh_line(&step(1000, 1, 1), &mut state);
        parse_dsh_line(&chunk(1200, 1, 1), &mut state);
        parse_dsh_line(&chunk(1500, 1, 1), &mut state); // 后者不得覆盖首字
        let m1 = parse_dsh_line(&msg(3000, 1, 1, "a"), &mut state).unwrap();
        assert_eq!(m1.first_token_latency, 200);
        assert_eq!(m1.latency, 2000);

        // 进入下一个 step:首字游标重置,不得沿用上一个 step 的 chunk 时间
        parse_dsh_line(&step(5000, 1, 2), &mut state);
        parse_dsh_line(&chunk(5100, 1, 2), &mut state);
        let m2 = parse_dsh_line(&msg(6000, 1, 2, "b"), &mut state).unwrap();
        assert_eq!(m2.first_token_latency, 100);
        assert_eq!(m2.latency, 1000);
    }

    /// 增量扫描首行落在 step 中间(turn/step 配不上)时安全回退 0
    #[test]
    fn test_parse_falls_back_when_step_context_missing() {
        let mut state = DshParseState::default();
        let msg = serde_json::json!({
            "type": "assistant/message", "time": 9_000_000u64,
            "data": { "turn": 7, "step": 3, "message": { "id": "m-orphan" },
                      "usage": { "inputTokens": 5, "outputTokens": 5 } }
        })
        .to_string();
        let m = parse_dsh_line(&msg, &mut state).expect("应解析出消息");
        assert_eq!(m.latency, 0);
        assert_eq!(m.first_token_latency, 0);
    }

    /// 无 chunk(如工具直答)时首字为 0,但耗时仍应算出
    #[test]
    fn test_parse_latency_without_chunk() {
        let mut state = DshParseState::default();
        let start = serde_json::json!({
            "type": "step/start", "time": 1000u64, "data": { "turn": 2, "step": 5 }
        })
        .to_string();
        parse_dsh_line(&start, &mut state);
        let msg = serde_json::json!({
            "type": "assistant/message", "time": 4000u64,
            "data": { "turn": 2, "step": 5, "message": { "id": "m-nochunk" },
                      "usage": { "inputTokens": 1, "outputTokens": 1 } }
        })
        .to_string();
        let m = parse_dsh_line(&msg, &mut state).expect("应解析出消息");
        assert_eq!(m.latency, 3000);
        assert_eq!(m.first_token_latency, 0);
    }

    #[test]
    fn test_read_log_file_zstd_and_plain() {
        let dir = tempfile::tempdir().unwrap();
        let original = "line1\nline2\n";
        // zstd 压缩
        let zst_path = dir.path().join("session.jsonl.zstd");
        let compressed = zstd::encode_all(original.as_bytes(), 3).unwrap();
        std::fs::write(&zst_path, &compressed).unwrap();
        assert_eq!(read_log_file(&zst_path).unwrap(), original);
        // 明文
        let plain_path = dir.path().join("session.jsonl");
        std::fs::write(&plain_path, original).unwrap();
        assert_eq!(read_log_file(&plain_path).unwrap(), original);
    }

    #[test]
    fn test_walk_dsh_session_files() {
        let dir = tempfile::tempdir().unwrap();
        let sessions = dir.path().join("sessions").join("--proj--").join("session-x");
        std::fs::create_dir_all(&sessions).unwrap();
        std::fs::write(sessions.join("session.jsonl.zstd"), b"x").unwrap();
        std::fs::write(sessions.join("notes.txt"), b"x").unwrap();
        let files = walk_dsh_session_files(dir.path());
        assert_eq!(files.len(), 1);
        assert!(files[0].to_string_lossy().ends_with("session.jsonl.zstd"));
    }

    /// 把文件 mtime 设到未来,确保 > 已记录的旧 mtime 以触发重扫
    fn set_mtime_future(path: &Path) {
        use std::time::{Duration, SystemTime};
        let future = SystemTime::now() + Duration::from_secs(120);
        if let Ok(f) = std::fs::File::open(path) {
            let _ = f.set_modified(future);
        }
    }

    #[test]
    fn test_scan_dsh_incremental() {
        let db = AppDbService::new_in_memory().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let sessions = dir.path().join("sessions").join("--p--").join("session-1");
        std::fs::create_dir_all(&sessions).unwrap();
        let zst = sessions.join("session.jsonl.zstd");

        let content = format!(
            "{}\n{}\n",
            serde_json::json!({ "type": "session", "time": 1000u64, "data": { "id": "s1" } }),
            assistant_msg("a1", "deepseek-v4-flash", 2_000_000, 100, 10, 50, 0)
        );
        let compressed = zstd::encode_all(content.as_bytes(), 3).unwrap();
        std::fs::write(&zst, &compressed).unwrap();

        // 第一次扫描:导入 1 条
        let r1 = scan_dsh_in(&db, dir.path()).unwrap();
        assert_eq!(r1.imported, 1);
        assert_eq!(r1.total_records, 1);

        // 第二次扫描:mtime 未变,跳过
        let r2 = scan_dsh_in(&db, dir.path()).unwrap();
        assert_eq!(r2.imported, 0);
        assert_eq!(r2.total_records, 1);

        // 追加一行 + 触碰 mtime → 再扫导入新行,总数 2,不重复
        let content2 = format!(
            "{}\n{}\n",
            content,
            assistant_msg("a2", "deepseek-v4-flash", 3_000_000, 200, 20, 0, 0)
        );
        let compressed2 = zstd::encode_all(content2.as_bytes(), 3).unwrap();
        std::fs::write(&zst, &compressed2).unwrap();
        // 强制更新 mtime(确保 > 旧值)
        set_mtime_future(&zst);

        let r3 = scan_dsh_in(&db, dir.path()).unwrap();
        assert_eq!(r3.imported, 1);
        assert_eq!(r3.total_records, 2);
    }

    #[test]
    fn test_mode_setting_roundtrip() {
        let db = AppDbService::new_in_memory().unwrap();
        assert!(!dsh_use_plugin(&db), "缺省应为会话扫描模式");
        set_dsh_use_plugin(&db, true).unwrap();
        assert!(dsh_use_plugin(&db));
        set_dsh_use_plugin(&db, false).unwrap();
        assert!(!dsh_use_plugin(&db));
    }

    #[test]
    fn test_resolve_plugin_dir_custom_overrides_default() {
        let db = AppDbService::new_in_memory().unwrap();
        let default = crate::utils::get_default_dsh_plugin_dir().unwrap();

        // 未设置 → 默认解析
        assert_eq!(resolve_dsh_plugin_dir(&db).unwrap(), default);

        // 非空自定义目录 → 完全覆盖默认(即使目录不存在也直接用)
        let custom = if cfg!(windows) { r"C:\my-usage" } else { "/tmp/my-usage" };
        db.set_setting(SETTING_DSH_PLUGIN_DATA_DIR, custom).unwrap();
        assert_eq!(resolve_dsh_plugin_dir(&db).unwrap(), PathBuf::from(custom));

        // 空白串视为未设置 → 回落默认
        db.set_setting(SETTING_DSH_PLUGIN_DATA_DIR, "  ").unwrap();
        assert_eq!(resolve_dsh_plugin_dir(&db).unwrap(), default);
    }

    /// 设置自定义目录后,插件模式扫描按自定义目录执行;清空后回落默认目录(无数据可扫)
    #[test]
    fn test_scan_by_mode_uses_custom_plugin_dir() {
        let db = AppDbService::new_in_memory().unwrap();
        set_dsh_use_plugin(&db, true).unwrap();

        // 自定义目录:一条插件记录
        let custom_dir = tempfile::tempdir().unwrap();
        std::fs::write(
            custom_dir.path().join("usage-2026-08-20.jsonl"),
            format!(
                "{}\n",
                serde_json::json!({
                    "requestId": "c1", "time": 2_000_000u64, "sessionId": "s1",
                    "model": "m", "usage": {"inputTokens": 10, "outputTokens": 5}
                })
            ),
        )
        .unwrap();
        db.set_setting(SETTING_DSH_PLUGIN_DATA_DIR, custom_dir.path().to_str().unwrap())
            .unwrap();

        assert!(dsh_source_dir_available(&db));
        let r = scan_dsh_by_mode(&db).unwrap();
        assert_eq!(r.files_scanned, 1);
        assert_eq!(r.imported, 1);

        // 清空自定义 → 回落默认目录;自定义目录已入库的记录保留
        // (默认目录是否存在因机器而异,不断言 imported == 0)
        db.set_setting(SETTING_DSH_PLUGIN_DATA_DIR, "").unwrap();
        assert_eq!(
            resolve_dsh_plugin_dir(&db).unwrap(),
            crate::utils::get_default_dsh_plugin_dir().unwrap()
        );
        let r2 = scan_dsh_by_mode(&db).unwrap();
        assert!(r2.total_records >= 1);
    }

    /// 真实数据验证(扫描 ~/.dsh 到内存库,只读不改源文件)
    #[test]
    #[ignore]
    fn test_scan_real_dsh() {
        let dir = match crate::utils::get_default_dsh_dir() {
            Ok(d) if d.is_dir() => d,
            _ => {
                eprintln!("跳过:~/.dsh 不存在");
                return;
            }
        };
        let db = AppDbService::new_in_memory().unwrap();
        let result = scan_dsh_in(&db, &dir).unwrap();
        println!("[REAL-DSH] {:?}", result);
        assert!(result.files_scanned > 0, "应扫描到会话文件");
        assert!(result.total_records > 0, "应导入记录");
        // 验证模型字段有值
        let has_model: bool = db
            .conn()
            .query_row(
                "SELECT COUNT(*) > 0 FROM session_request_logs WHERE source='DSH' AND model <> ''",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(has_model, "应至少有一条带 model 的记录");
        // 打印模型分布
        let mut stmt = db
            .conn()
            .prepare("SELECT model, COUNT(*), SUM(input_tokens), SUM(output_tokens) FROM session_request_logs WHERE source='DSH' GROUP BY model ORDER BY 2 DESC")
            .unwrap();
        let rows = stmt.query_map([], |r| {
            Ok(format!(
                "  model={} requests={} input={} output={}",
                r.get::<_, String>(0)?,
                r.get::<_, i64>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?
            ))
        }).unwrap();
        println!("[REAL-DSH] 模型分布:");
        for r in rows {
            println!("{}", r.unwrap());
        }
        // 时序接入验证:step/start + assistant/chunk + assistant/message 配对推算
        let (with_latency, with_ttft, total): (i64, i64, i64) = db
            .conn()
            .query_row(
                "SELECT COALESCE(SUM(latency > 0), 0),
                        COALESCE(SUM(first_token_latency > 0), 0),
                        COUNT(*)
                   FROM session_request_logs WHERE source='DSH'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .unwrap();
        println!(
            "[REAL-DSH] 时序覆盖: 耗时 {}/{} 首字 {}/{}",
            with_latency, total, with_ttft, total
        );
        assert!(with_latency > 0, "应至少有一条算出耗时");
        assert!(with_ttft > 0, "应至少有一条算出首字");
        // 首字不得大于耗时(时序倒挂即解析错位)
        let inverted: i64 = db
            .conn()
            .query_row(
                "SELECT COUNT(*) FROM session_request_logs
                  WHERE source='DSH' AND first_token_latency > latency AND latency > 0",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(inverted, 0, "首字大于耗时的记录数应为 0");
    }

    #[test]
    fn test_dsh_scanner_extracts_title_and_backfills_missing() {
        let db = AppDbService::new_in_memory().unwrap();
        let temp = tempfile::tempdir().unwrap();
        let sessions_dir = temp.path().join("sessions").join("2027-01");
        std::fs::create_dir_all(&sessions_dir).unwrap();
        let file = sessions_dir.join("session.jsonl");
        let lines = [
            serde_json::json!({"type": "session", "time": 1000, "data": {"id": "dsh-sess-1", "cwd": "/repo/dsh-app"}}).to_string(),
            serde_json::json!({"type": "user/message", "time": 1100, "data": {"content": "排查构建缓存失效原因\n附带第二行"}}).to_string(),
            serde_json::json!({"type": "assistant/message", "time": 2000, "data": {"message": {"id": "m1", "model": "claude-sonnet-4"}, "usage": {"inputTokens": 100, "outputTokens": 50, "cacheReadTokens": 0, "cacheWriteTokens": 0}}}).to_string(),
        ].join("\n");
        std::fs::write(&file, format!("{}\n", lines)).unwrap();

        let res = scan_dsh_in(&db, temp.path()).unwrap();
        assert_eq!(res.imported, 1);

        let metas = db.get_session_metas(&["dsh-sess-1".into()]).unwrap();
        let m = metas.get("dsh-sess-1").expect("应写入 DSH 会话元数据");
        assert_eq!(m.db_type, "DSH");
        assert_eq!(m.client_type, "dsh");
        assert_eq!(m.project_dir, "/repo/dsh-app");
        assert_eq!(m.project_kind, "local_path");
        assert_eq!(m.title, "排查构建缓存失效原因");

        // 模拟历史库仅入账用量、无标题记录：清空 title 后再扫（mtime 未变），应由存量回填补齐
        db.conn()
            .execute("UPDATE sessions SET title = '' WHERE session_id = 'dsh-sess-1'", [])
            .unwrap();
        let res2 = scan_dsh_in(&db, temp.path()).unwrap();
        assert_eq!(res2.imported, 0);
        let metas2 = db.get_session_metas(&["dsh-sess-1".into()]).unwrap();
        assert_eq!(metas2.get("dsh-sess-1").unwrap().title, "排查构建缓存失效原因");
    }

    #[test]
    fn test_sync_dsh_sessions_json_distinguishes_subagent_from_ordinary_fork() {
        let db = AppDbService::new_in_memory().unwrap();
        let temp = tempfile::tempdir().unwrap();
        let json_path = temp.path().join("sessions.json");
        std::fs::write(
            &json_path,
            serde_json::json!({
                "session-root": {
                    "title": "大型项目测额度用量",
                    "cwd": "/Users/demo/deepseek-harness"
                },
                "sub-1": {
                    "cwd": "/Users/demo/deepseek-harness",
                    "parentSession": "session-root",
                    "origin": "subagent",
                    "subagentName": "arch-audit",
                    "subagentLabel": "架构分层审计",
                    "subagentMode": "continuable"
                },
                "side-1": {
                    "cwd": "/Users/demo/deepseek-harness",
                    "parentSession": "session-root",
                    "origin": "side"
                },
                "fork-1": {
                    "title": "独立分支对话",
                    "cwd": "/Users/demo/deepseek-harness",
                    "parentSession": "session-root"
                }
            })
            .to_string(),
        )
        .unwrap();

        let synced = sync_dsh_sessions_json(&db, &json_path).unwrap();
        assert_eq!(synced, 4);

        let metas = db
            .get_session_metas(&[
                "session-root".into(),
                "sub-1".into(),
                "side-1".into(),
                "fork-1".into(),
            ])
            .unwrap();

        let root = metas.get("session-root").unwrap();
        assert_eq!(root.title, "大型项目测额度用量");
        assert_eq!(root.project_dir, "/Users/demo/deepseek-harness");
        assert_eq!(root.project_kind, "local_path");
        assert!(root.parent_session_id.is_empty());

        let sub1 = metas.get("sub-1").unwrap();
        assert_eq!(sub1.parent_session_id, "session-root");
        assert_eq!(sub1.agent_name, "arch-audit · 架构分层审计");

        let side1 = metas.get("side-1").unwrap();
        assert_eq!(side1.parent_session_id, "session-root");
        assert_eq!(side1.agent_name, "side");

        let fork1 = metas.get("fork-1").unwrap();
        assert_eq!(fork1.title, "独立分支对话");
        assert!(fork1.parent_session_id.is_empty(), "普通 fork 不得折叠进父会话");
    }

    #[test]
    fn test_dsh_native_session_events_capture_session_title_and_subagent_catalog() {
        let db = AppDbService::new_in_memory().unwrap();
        let temp = tempfile::tempdir().unwrap();
        let sessions_dir = temp.path().join("sessions").join("proj");
        std::fs::create_dir_all(&sessions_dir).unwrap();
        let file = sessions_dir.join("session.jsonl");
        let lines = [
            serde_json::json!({"type": "session", "time": 1000, "data": {"id": "dsh-parent", "cwd": "/repo/dsh"}}).to_string(),
            serde_json::json!({"type": "session/title", "time": 1050, "data": {"title": "旧标题"}}).to_string(),
            serde_json::json!({"type": "session/title", "time": 1080, "data": {"title": "最终自动标题"}}).to_string(),
            serde_json::json!({"type": "subagent/catalog", "time": 1100, "data": {"childId": "dsh-child-a", "name": "review-pricing", "label": "审查计价改动", "mode": "continuable"}}).to_string(),
            serde_json::json!({"type": "assistant/message", "time": 2000, "data": {"message": {"id": "m-p1", "model": "deepseek-v4"}, "usage": {"inputTokens": 100, "outputTokens": 20, "cacheReadTokens": 0, "cacheWriteTokens": 0}}}).to_string(),
        ].join("\n");
        std::fs::write(&file, format!("{}\n", lines)).unwrap();

        let res = scan_dsh_in(&db, temp.path()).unwrap();
        assert_eq!(res.imported, 1);

        let metas = db
            .get_session_metas(&["dsh-parent".into(), "dsh-child-a".into()])
            .unwrap();
        let p = metas.get("dsh-parent").unwrap();
        assert_eq!(p.title, "最终自动标题", "session/title 应按 last-wins 覆盖");
        assert_eq!(p.project_dir, "/repo/dsh");

        let c = metas.get("dsh-child-a").unwrap();
        assert_eq!(c.parent_session_id, "dsh-parent");
        assert_eq!(c.agent_name, "review-pricing · 审查计价改动");
    }
}
