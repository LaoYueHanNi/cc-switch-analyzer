use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;

use crate::models::SessionMetaRow;
use crate::services::app_db::AppDbService;
use crate::services::data_source::{DbType, SourceEntry};

// ========== Claude JSONL 文件解析 ==========

pub fn claude_projects_dir() -> PathBuf {
    dirs::home_dir()
        .expect("无法获取 HOME 目录")
        .join(".claude")
        .join("projects")
}

/// 返回 jsonl 路径
fn find_jsonl(session_id: &str) -> Option<PathBuf> {
    let dir = claude_projects_dir();
    if !dir.exists() {
        return None;
    }
    let target = format!("{}.jsonl", session_id);
    for entry in fs::read_dir(&dir).ok()? {
        let entry = entry.ok()?;
        if entry.path().is_dir() {
            let candidate = entry.path().join(&target);
            if candidate.exists() {
                return Some(candidate);
            }
        }
    }
    None
}

/// 一次遍历 JSONL 提取：cwd、ai-title、第一条 user message
/// 三个字段找到后提前终止，避免重复打开文件
fn extract_session_metadata(path: &PathBuf) -> (Option<String>, Option<String>, Option<String>) {
    use std::io::BufRead;
    let file = match fs::File::open(path) {
        Ok(f) => f,
        Err(_) => return (None, None, None),
    };
    let reader = std::io::BufReader::new(file);
    let mut cwd: Option<String> = None;
    let mut ai_title: Option<String> = None;
    let mut user_message: Option<String> = None;

    for line in reader.lines() {
        let line = match line {
            Ok(l) => l,
            Err(_) => continue,
        };
        if cwd.is_some() && ai_title.is_some() && user_message.is_some() {
            break;
        }
        let obj: serde_json::Value = match serde_json::from_str(&line) {
            Ok(v) => v,
            Err(_) => continue,
        };

        if cwd.is_none() {
            if let Some(v) = obj.get("cwd").and_then(|v| v.as_str()) {
                let v = v.trim().to_string();
                if !v.is_empty() {
                    cwd = Some(v);
                }
            }
        }

        let typ = obj.get("type").and_then(|v| v.as_str());
        if ai_title.is_none() && typ == Some("ai-title") {
            if let Some(v) = obj.get("aiTitle").and_then(|v| v.as_str()) {
                let v = v.trim().to_string();
                if !v.is_empty() {
                    ai_title = Some(v);
                }
            }
        }

        if user_message.is_none() && typ == Some("user") {
            if let Some(msg) = obj.get("message").and_then(|m| m.get("content")) {
                if let Some(text) = extract_text(msg) {
                    user_message = Some(clean_title(&text));
                }
            }
        }
    }
    (cwd, ai_title, user_message)
}

fn extract_text(content: &serde_json::Value) -> Option<String> {
    match content {
        serde_json::Value::String(s) if !s.trim().is_empty() => Some(s.clone()),
        serde_json::Value::Array(arr) => {
            let text: String = arr
                .iter()
                .filter_map(|b| {
                    if b.get("type").and_then(|v| v.as_str()) == Some("text") {
                        b.get("text").and_then(|v| v.as_str()).map(String::from)
                    } else {
                        None
                    }
                })
                .collect::<Vec<_>>()
                .join(" ");
            if text.trim().is_empty() {
                None
            } else {
                Some(text)
            }
        }
        _ => None,
    }
}

pub fn clean_title(text: &str) -> String {
    text.trim()
        .trim_start_matches('/')
        .split('\n')
        .next()
        .unwrap_or("")
        .trim()
        .to_string()
}

/// 返回 (标题, cwd 工作目录)
/// 优先从 ai-title 记录获取，fallback 到第一条 user message
pub fn generate_title(session_id: &str) -> Option<(String, String)> {
    let path = find_jsonl(session_id)?;
    let (cwd, ai_title, user_message) = extract_session_metadata(&path);
    let title = ai_title.or(user_message).filter(|t| !t.is_empty())?;
    Some((title, cwd.unwrap_or_default()))
}

/// 将数据源名 + 源内 client_hint 规范化为统一的客户端标识。
pub fn canonical_client_type(db_type: &str, client_hint: &str) -> String {
    let hint = client_hint.trim().to_ascii_lowercase();
    if db_type == "CCS" {
        return match hint.as_str() {
            "claude" | "claudecode" | "claude_code" | "claude-code" => "claude".to_string(),
            "codex" => "codex".to_string(),
            "grokbuild" | "grok" | "grok-build" => "grokbuild".to_string(),
            "opencode" => "opencode".to_string(),
            "gemini" | "gemini-cli" | "geminicli" => "gemini".to_string(),
            "mcode" => "mcode".to_string(),
            "hermes" => "hermes".to_string(),
            "" => String::new(),
            other => other.to_string(),
        };
    }

    match db_type {
        "OpenCode" => "opencode".to_string(),
        "Kimi" => "kimi".to_string(),
        "PI" => "pi".to_string(),
        "DSH" => "dsh".to_string(),
        "Proma" => "proma".to_string(),
        "Antigravity" => "antigravity".to_string(),
        "ZCode" => "zcode".to_string(),
        "MiniMax" => "minimax".to_string(),
        other => other.to_ascii_lowercase(),
    }
}

/// 待解析会话的身份上下文（来自中心去重管道记录）
pub struct SessionResolveHint {
    pub db_type: String,
    pub client_hint: String,
}

/// 按 `(db_type, client_hint)` 精准补齐会话元数据并持久化到 `sessions` 表。
///
/// - 扫描型源（Kimi / PI / DSH / Proma / Antigravity / ZCode / MiniMax）的元数据已在扫描阶段入库，
///   此处仅直接读取 `sessions` 表，不再跨源扫盘。
/// - `OpenCode` 缺失项仅查询 OpenCode 数据源库。
/// - `CCS` 缺失项按 `client_hint` 精准分发到对应客户端解析器（`claude` / `codex` / `grokbuild`）；
///   仅在旧版 CCS 库缺失 `app_type`（`client_hint` 为空）时才退回 Grok → Codex → Claude 顺序兜底。
pub fn resolve_sessions_metadata(
    hints: &HashMap<String, SessionResolveHint>,
    app_db: &AppDbService,
    data_sources: &[SourceEntry],
) -> Result<HashMap<String, SessionMetaRow>, String> {
    let all_ids: Vec<String> = hints.keys().cloned().collect();
    if all_ids.is_empty() {
        return Ok(HashMap::new());
    }

    let mut metas = app_db.get_session_metas(&all_ids)?;

    // 收集需要外部解析的 session_id，按目标解析器分组
    let mut opencode_ids: Vec<String> = Vec::new();
    let mut claude_ids: Vec<String> = Vec::new();
    let mut codex_ids: Vec<String> = Vec::new();
    let mut grok_ids: Vec<String> = Vec::new();
    let mut ccs_unknown_ids: Vec<String> = Vec::new();

    for (sid, hint) in hints {
        let existing = metas.get(sid);
        let has_complete = existing
            .map(|m| !m.title.is_empty() && !m.project_dir.is_empty())
            .unwrap_or(false);
        if has_complete {
            continue;
        }

        match hint.db_type.as_str() {
            "OpenCode" => opencode_ids.push(sid.clone()),
            "CCS" => match canonical_client_type("CCS", &hint.client_hint).as_str() {
                "claude" => claude_ids.push(sid.clone()),
                "codex" => codex_ids.push(sid.clone()),
                "grokbuild" => grok_ids.push(sid.clone()),
                "" => ccs_unknown_ids.push(sid.clone()),
                _ => {
                    // 其他 CCS 子客户端（gemini / mcode / hermes 等）暂无本地元数据解析器
                }
            },
            _ => {
                // 扫描型源由各自 scanner 写入 sessions 表，不走查询期扫盘
            }
        }
    }

    let mut newly_resolved: HashMap<String, (String, String, String, String, String)> = HashMap::new();
    // value = (db_type, client_type, project_dir, project_kind, title)

    // 1. OpenCode 源库查询
    if !opencode_ids.is_empty() {
        for entry in data_sources.iter() {
            if entry.db_type != DbType::OpenCode {
                continue;
            }
            if let Some(Ok(titles)) = entry.source.get_session_titles_from_provider(&opencode_ids) {
                for (id, (title, project)) in titles {
                    let kind = if project.is_empty() { "none" } else { "local_path" };
                    newly_resolved.insert(
                        id,
                        (
                            "OpenCode".to_string(),
                            "opencode".to_string(),
                            project,
                            kind.to_string(),
                            title,
                        ),
                    );
                }
            }
        }
    }

    // 2. Grok Build（精准目录匹配）
    let mut grok_targets = grok_ids;
    grok_targets.extend(ccs_unknown_ids.iter().cloned());
    if !grok_targets.is_empty() {
        for (id, (title, project)) in crate::services::grok_sessions::resolve_grok_titles(&grok_targets) {
            let kind = if project.is_empty() { "none" } else { "local_path" };
            newly_resolved.insert(
                id,
                (
                    "CCS".to_string(),
                    "grokbuild".to_string(),
                    project,
                    kind.to_string(),
                    title,
                ),
            );
        }
    }

    // 3. Codex JSONL（精准 + CCS 时间戳匹配）
    let mut codex_targets = codex_ids;
    for id in &ccs_unknown_ids {
        if !newly_resolved.contains_key(id) {
            codex_targets.push(id.clone());
        }
    }
    if !codex_targets.is_empty() {
        let codex_resolved = crate::services::codex_sessions::resolve_codex_titles(
            &codex_targets,
            |ids| {
                let mut map: HashMap<String, Vec<i64>> = HashMap::new();
                for entry in data_sources.iter() {
                    if !matches!(entry.db_type, DbType::ExternalDb) {
                        continue;
                    }
                    if let Ok(timestamps) = entry.source.get_session_timestamps(ids) {
                        for (sid, times) in timestamps {
                            map.entry(sid).or_default().extend(times);
                        }
                    }
                }
                map
            },
        );
        for (id, (title, project)) in codex_resolved {
            let kind = if project.is_empty() { "none" } else { "local_path" };
            newly_resolved.insert(
                id,
                (
                    "CCS".to_string(),
                    "codex".to_string(),
                    project,
                    kind.to_string(),
                    title,
                ),
            );
        }
    }

    // 4. Claude JSONL
    let mut claude_targets = claude_ids;
    for id in &ccs_unknown_ids {
        if !newly_resolved.contains_key(id) {
            claude_targets.push(id.clone());
        }
    }
    for id in &claude_targets {
        if let Some((title, project)) = generate_title(id) {
            let kind = if project.is_empty() { "none" } else { "local_path" };
            newly_resolved.insert(
                id.clone(),
                (
                    "CCS".to_string(),
                    "claude".to_string(),
                    project,
                    kind.to_string(),
                    title,
                ),
            );
        }
    }

    // 5. 写回 sessions 表并合并返回
    for (sid, (db_type, client_type, project_dir, project_kind, title)) in newly_resolved {
        let _ = app_db.upsert_session_meta(
            &sid,
            &db_type,
            &client_type,
            &project_dir,
            &project_kind,
            &title,
            false,
        );
        let entry = metas.entry(sid.clone()).or_insert_with(|| SessionMetaRow {
            session_id: sid,
            ..Default::default()
        });
        if !db_type.is_empty() {
            entry.db_type = db_type;
        }
        if !client_type.is_empty() {
            entry.client_type = client_type;
        }
        if entry.project_dir.is_empty() && !project_dir.is_empty() {
            entry.project_dir = project_dir;
            entry.project_kind = project_kind;
        }
        if entry.title.is_empty() && !title.is_empty() {
            entry.title = title;
        }
    }

    Ok(metas)
}
