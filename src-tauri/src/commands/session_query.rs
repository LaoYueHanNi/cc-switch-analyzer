//! 会话分析模块查询命令（v19 重构版）
//!
//! 设计原则：
//! - 复盘分析为主、终端恢复为辅；纳入 9 个真实会话源，彻底排除 Cursor 与纯网关源（AIProxy / Magpie）
//! - 始终先在全量已启用数据源上执行 `fetch_deduped_records` 跨源优先级去重，再按能力过滤
//! - CCS 按 `RawRecord.client_hint`（`proxy_request_logs.app_type`）拆分为真实子客户端
//! - 统一返回轻量摘要（支持分页）与按需展开单条详情（懒加载），一二级口径严格一致
//! - 终端恢复严格按显式白名单判定，不再把未知源回落到 Claude

use std::collections::{HashMap, HashSet};
use std::path::Path;
use tauri::State;

use crate::AppState;
use crate::models::*;
use crate::services::data_source::{ProjectKind, SourceCapabilities};
use crate::services::pipeline::{aggregate_session_breakdown, aggregate_session_model_tokens, fetch_deduped_records};
use crate::services::precompute::{compute_session_costs, compute_session_model_costs};
use crate::services::pricing_engine::PricingEngine;
use crate::services::session_title::{canonical_client_type, resolve_sessions_metadata, SessionResolveHint};

const DEFAULT_PAGE_SIZE: usize = 50;
const MAX_PAGE_SIZE: usize = 200;

/// 显式支持终端恢复的客户端白名单（单一来源）。
pub fn can_resume_client(client_type: &str) -> bool {
    matches!(client_type, "claude" | "opencode" | "codex" | "grokbuild")
}

/// 规范化本地磁盘路径用于跨源分组聚合（同一项目无论斜杠方向、尾部斜杠或大小写差异均合入同卡）。
/// 返回 `(comparison_key, cleaned_display_path)`。
pub fn normalize_local_path(raw: &str) -> (String, String) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return (String::new(), String::new());
    }
    // 去掉多余尾部斜杠，保留 POSIX 根 `/` 与 Windows 盘符根如 `C:\` / `C:/`
    let mut cleaned = trimmed.to_string();
    while cleaned.len() > 1 && (cleaned.ends_with('/') || cleaned.ends_with('\\')) {
        if cleaned.len() == 3 && cleaned.as_bytes()[1] == b':' {
            break;
        }
        cleaned.pop();
    }
    let key = cleaned.replace('\\', "/").to_ascii_lowercase();
    (key, cleaned)
}

fn path_display_name(path: &str) -> String {
    // 兼容在 macOS 上读取 Windows 路径，或反之
    let normalized = path.replace('\\', "/");
    let trimmed = normalized.trim_end_matches('/');
    if trimmed.is_empty() {
        return path.to_string();
    }
    if let Some((_, last)) = trimmed.rsplit_once('/') {
        if !last.is_empty() {
            return last.to_string();
        }
    }
    Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_string)
        .unwrap_or_else(|| path.to_string())
}

fn to_filter_params(q: &SessionQueryParams) -> FilterParams {
    FilterParams {
        from_epoch: q.from_epoch,
        to_epoch: q.to_epoch,
        tz_offset: q.tz_offset,
        provider_id: None,
        model_id: None,
        ccs_filter_session_apps: q.ccs_filter_session_apps.clone(),
    }
}

/// 数据源自身声明的能力映射（db_type -> SourceCapabilities）
type SourceCapabilitiesMap = HashMap<String, SourceCapabilities>;

/// 决定单条会话所属的分组信息：
/// 返回 `(group_key, group_kind, display_name, project_dir, subtitle, can_open_terminal, effective_project_kind)`
fn classify_session_group(
    db_type: &str,
    source_cap: SourceCapabilities,
    raw_project_dir: &str,
    meta_project_kind: &str,
) -> (String, String, String, String, String, bool, String) {
    let source_project_kind = source_cap.project_kind;
    let effective_kind = if !raw_project_dir.is_empty() {
        match meta_project_kind {
            "local_path" => ProjectKind::LocalPath,
            "workspace" => ProjectKind::Workspace,
            _ => match source_project_kind {
                ProjectKind::Workspace => ProjectKind::Workspace,
                ProjectKind::LocalPath => ProjectKind::LocalPath,
                ProjectKind::None => ProjectKind::None,
            },
        }
    } else {
        ProjectKind::None
    };

    match effective_kind {
        ProjectKind::LocalPath => {
            let (norm_key, cleaned) = normalize_local_path(raw_project_dir);
            let display = path_display_name(&cleaned);
            (
                format!("local:{}", norm_key),
                "local_path".to_string(),
                display,
                cleaned.clone(),
                cleaned,
                true,
                "local_path".to_string(),
            )
        }
        ProjectKind::Workspace => {
            let ws_name = raw_project_dir.trim().to_string();
            (
                format!("workspace:{}:{}", db_type, ws_name.to_ascii_lowercase()),
                "workspace".to_string(),
                ws_name.clone(),
                ws_name,
                format!("{} 工作区", db_type),
                false,
                "workspace".to_string(),
            )
        }
        ProjectKind::None => {
            // 无目录数据源或显式声明 fallback_group_by_source 的源按源独立成应用分组卡，
            // 避免混入「未归属项目」黑洞。
            if source_project_kind == ProjectKind::None || source_cap.fallback_group_by_source {
                let subtitle = if source_project_kind == ProjectKind::None {
                    "按应用分组".to_string()
                } else {
                    "无项目目录会话".to_string()
                };
                (
                    format!("source:{}", db_type),
                    "source".to_string(),
                    db_type.to_string(),
                    String::new(),
                    subtitle,
                    false,
                    "none".to_string(),
                )
            } else {
                (
                    "unassigned".to_string(),
                    "unassigned".to_string(),
                    "未归属项目".to_string(),
                    String::new(),
                    "缺少本地路径或工作区元数据".to_string(),
                    false,
                    "none".to_string(),
                )
            }
        }
    }
}

/// 从会话元数据构建「子会话 → 顶层根父会话」映射（支持多层嵌套，带防环保护）。
pub(crate) fn build_parent_session_mapping(
    metas: &HashMap<String, SessionMetaRow>,
) -> HashMap<String, String> {
    const MAX_DEPTH: usize = 16;
    let mut fwd = HashMap::new();
    for (sid, meta) in metas {
        if meta.parent_session_id.is_empty() || meta.parent_session_id == *sid {
            continue;
        }
        let mut curr = meta.parent_session_id.as_str();
        let mut visited: HashSet<&str> = HashSet::new();
        visited.insert(sid.as_str());
        for _ in 0..MAX_DEPTH {
            if !visited.insert(curr) {
                break;
            }
            match metas.get(curr) {
                Some(pm) if !pm.parent_session_id.is_empty() && pm.parent_session_id != curr => {
                    curr = pm.parent_session_id.as_str();
                }
                _ => break,
            }
        }
        if curr != sid.as_str() {
            fwd.insert(sid.clone(), curr.to_string());
        }
    }
    fwd
}

/// 合并 Codex 会话映射与通用父子代理映射为统一的 `orig_sid -> canonical_root_sid` 映射表。
fn combine_session_mappings(
    codex_fwd: &HashMap<String, String>,
    parent_fwd: &HashMap<String, String>,
) -> HashMap<String, String> {
    let mut combined = codex_fwd.clone();
    for (child, root) in parent_fwd {
        combined.insert(child.clone(), root.clone());
    }
    combined
}

/// 从已去重的全量记录中构建会话摘要列表与分组卡片（纯逻辑，便于单测）。
pub(crate) fn build_session_dataset(
    session_records: &[RawRecord],
    source_caps: &SourceCapabilitiesMap,
    codex_fwd: &HashMap<String, String>,
    metas: &HashMap<String, SessionMetaRow>,
    pricing: &PricingEngine,
    tz_offset: i64,
) -> Vec<(SessionSummaryItem, String, String, String, bool)> {
    let parent_fwd = build_parent_session_mapping(metas);
    let merge_fwd = combine_session_mappings(codex_fwd, &parent_fwd);

    // 1. 原始 session_id 聚合统计与费用
    let raw_breakdowns = aggregate_session_breakdown(session_records);
    if raw_breakdowns.is_empty() {
        return Vec::new();
    }

    let req_tokens: Vec<SessionRequestToken> = session_records
        .iter()
        .filter(|r| !r.session_id.is_empty())
        .map(|r| SessionRequestToken {
            session_id: r.session_id.clone(),
            model: r.model.clone(),
            provider_id: r.provider_id.clone(),
            created_at: r.created_at,
            input_tokens: r.input_tokens,
            output_tokens: r.output_tokens,
            cache_read: r.cache_read,
            cache_creation: r.cache_creation,
        })
        .collect();
    let raw_costs = compute_session_costs(&req_tokens, pricing, tz_offset);

    // 记录每个原始 session_id 的 (db_type, client_hint, is_codex)
    let mut raw_identity: HashMap<String, (String, String, bool)> = HashMap::new();
    for r in session_records {
        if r.session_id.is_empty() {
            continue;
        }
        raw_identity
            .entry(r.session_id.clone())
            .and_modify(|(db, hint, is_c)| {
                if db.is_empty() && !r.db_type.is_empty() {
                    *db = r.db_type.clone();
                }
                if hint.is_empty() && !r.client_hint.is_empty() {
                    *hint = r.client_hint.clone();
                }
                if r.is_codex {
                    *is_c = true;
                }
            })
            .or_insert_with(|| (r.db_type.clone(), r.client_hint.clone(), r.is_codex));
    }

    // 2. 按合并后的 canonical session_id（Codex 合并 + 父子代理归并，其余保持原 session_id）汇总
    struct Acc {
        db_type: String,
        client_type: String,
        title: String,
        project_dir: String,
        project_kind: String,
        requests: i64,
        total_tokens: i64,
        total_cost: f64,
        first_at: i64,
        last_at: i64,
        /// 归并到该父会话下的去重子代理 session_id 集合
        subagent_ids: HashSet<String>,
    }

    let mut merged: HashMap<String, Acc> = HashMap::new();
    for sb in &raw_breakdowns {
        let is_codex_merged = codex_fwd.contains_key(&sb.session_id);
        let is_parent_merged = parent_fwd.contains_key(&sb.session_id);
        let merged_sid = merge_fwd
            .get(&sb.session_id)
            .cloned()
            .unwrap_or_else(|| sb.session_id.clone());

        let (db_type, client_hint, is_codex_rec) = raw_identity
            .get(&sb.session_id)
            .cloned()
            .unwrap_or_default();

        // 父子归并时优先采用根父会话自身的元数据（避免子代理临时 worktree 路径或空标题污染父会话）；
        // 非父子归并（含 Codex）维持原始 sid → merged_sid 的顺序。
        let root_meta = metas.get(&merged_sid);
        let own_meta = metas.get(&sb.session_id);
        let primary_meta = if is_parent_merged {
            root_meta.or(own_meta)
        } else {
            own_meta.or(root_meta)
        };

        let mut client_type = if is_codex_merged || is_codex_rec {
            "codex".to_string()
        } else {
            canonical_client_type(&db_type, &client_hint)
        };
        if client_type.is_empty() {
            if let Some(m) = primary_meta {
                if !m.client_type.is_empty() {
                    client_type = m.client_type.clone();
                }
            }
        }
        if client_type.is_empty() {
            client_type = if db_type == "CCS" {
                "ccs".to_string()
            } else {
                db_type.to_ascii_lowercase()
            };
        }

        // 标题与项目目录：父会话优先，仅在父会话无值时回退自身
        let title = root_meta
            .filter(|m| !m.title.is_empty())
            .or_else(|| own_meta.filter(|m| !m.title.is_empty()))
            .map(|m| m.title.clone())
            .unwrap_or_default();
        let (project_dir, project_kind) = if is_parent_merged {
            // 子代理的 workspace_uris 可能是临时 worktree，优先用根父会话的工作区目录；
            // 仅当根父会话本身未找到记录时才回退子代理。
            if let Some(rm) = root_meta {
                (rm.project_dir.clone(), rm.project_kind.clone())
            } else {
                own_meta
                    .map(|m| (m.project_dir.clone(), m.project_kind.clone()))
                    .unwrap_or_default()
            }
        } else {
            own_meta
                .filter(|m| !m.project_dir.is_empty())
                .or_else(|| root_meta.filter(|m| !m.project_dir.is_empty()))
                .map(|m| (m.project_dir.clone(), m.project_kind.clone()))
                .unwrap_or_default()
        };

        let tokens = sb.input_tokens + sb.output_tokens + sb.cache_read + sb.cache_creation;
        let cost = raw_costs.get(&sb.session_id).copied().unwrap_or(0.0);

        merged
            .entry(merged_sid.clone())
            .and_modify(|acc| {
                acc.requests += sb.requests;
                acc.total_tokens += tokens;
                acc.total_cost += cost;
                acc.first_at = acc.first_at.min(sb.first_at);
                acc.last_at = acc.last_at.max(sb.last_at);
                if acc.title.is_empty() && !title.is_empty() {
                    acc.title = title.clone();
                }
                if acc.project_dir.is_empty() && !project_dir.is_empty() {
                    acc.project_dir = project_dir.clone();
                    acc.project_kind = project_kind.clone();
                }
                if acc.client_type == "ccs" && client_type != "ccs" {
                    acc.client_type = client_type.clone();
                }
                if is_parent_merged && sb.session_id != merged_sid {
                    acc.subagent_ids.insert(sb.session_id.clone());
                }
            })
            .or_insert_with(|| {
                let mut subagent_ids = HashSet::new();
                if is_parent_merged && sb.session_id != merged_sid {
                    subagent_ids.insert(sb.session_id.clone());
                }
                Acc {
                    db_type,
                    client_type,
                    title,
                    project_dir,
                    project_kind,
                    requests: sb.requests,
                    total_tokens: tokens,
                    total_cost: cost,
                    first_at: sb.first_at,
                    last_at: sb.last_at,
                    subagent_ids,
                }
            });
    }

    // 3. 分类产出每条会话摘要及其分组描述符
    merged
        .into_iter()
        .map(|(sid, acc)| {
            let source_cap = source_caps
                .get(&acc.db_type)
                .copied()
                .unwrap_or_default();
            let (
                group_key,
                group_kind,
                group_name,
                cleaned_dir,
                group_subtitle,
                can_open_terminal,
                effective_project_kind,
            ) = classify_session_group(
                &acc.db_type,
                source_cap,
                &acc.project_dir,
                &acc.project_kind,
            );
            let duration_sec = if acc.last_at > acc.first_at {
                acc.last_at - acc.first_at
            } else {
                0
            };
            let item = SessionSummaryItem {
                session_id: sid,
                db_type: acc.db_type,
                client_type: acc.client_type.clone(),
                title: acc.title,
                project_dir: cleaned_dir,
                project_kind: effective_project_kind,
                group_key,
                group_name,
                request_count: acc.requests,
                total_tokens: acc.total_tokens,
                total_cost: acc.total_cost,
                start_time: acc.first_at,
                end_time: acc.last_at,
                duration_sec,
                can_resume: can_resume_client(&acc.client_type),
                subagent_count: acc.subagent_ids.len() as i64,
            };
            (item, group_kind, group_subtitle, acc.client_type, can_open_terminal)
        })
        .collect()
}

fn matches_filters(
    item: &SessionSummaryItem,
    client_filter: &Option<HashSet<String>>,
    search_lower: &Option<String>,
) -> bool {
    if let Some(ref set) = client_filter {
        if !set.contains(&item.client_type) {
            return false;
        }
    }
    if let Some(ref q) = search_lower {
        let hit = item.title.to_ascii_lowercase().contains(q)
            || item.group_name.to_ascii_lowercase().contains(q)
            || item.project_dir.to_ascii_lowercase().contains(q)
            || item.session_id.to_ascii_lowercase().contains(q)
            || item.client_type.to_ascii_lowercase().contains(q)
            || item.db_type.to_ascii_lowercase().contains(q);
        if !hit {
            return false;
        }
    }
    true
}

fn normalize_client_filter(raw: &Option<Vec<String>>) -> Option<HashSet<String>> {
    let list = raw.as_ref()?;
    let set: HashSet<String> = list
        .iter()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    if set.is_empty() { None } else { Some(set) }
}

fn normalize_search(raw: &Option<String>) -> Option<String> {
    let s = raw.as_deref()?.trim();
    if s.is_empty() {
        None
    } else {
        Some(s.to_ascii_lowercase())
    }
}

fn sort_groups(groups: &mut [SessionGroupCard], sort_by: Option<&str>) {
    match sort_by.unwrap_or("last_active") {
        "cost" => groups.sort_by(|a, b| {
            b.total_cost
                .partial_cmp(&a.total_cost)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.last_at.cmp(&a.last_at))
        }),
        "tokens" => groups.sort_by(|a, b| {
            b.total_tokens
                .cmp(&a.total_tokens)
                .then_with(|| b.last_at.cmp(&a.last_at))
        }),
        "requests" => groups.sort_by(|a, b| {
            b.total_requests
                .cmp(&a.total_requests)
                .then_with(|| b.last_at.cmp(&a.last_at))
        }),
        _ => groups.sort_by(|a, b| {
            b.last_at
                .cmp(&a.last_at)
                .then_with(|| {
                    b.total_cost
                        .partial_cmp(&a.total_cost)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
        }),
    }
}

fn sort_sessions(items: &mut [SessionSummaryItem], sort_by: Option<&str>) {
    match sort_by.unwrap_or("last_active") {
        "cost" => items.sort_by(|a, b| {
            b.total_cost
                .partial_cmp(&a.total_cost)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.end_time.cmp(&a.end_time))
        }),
        "tokens" => items.sort_by(|a, b| {
            b.total_tokens
                .cmp(&a.total_tokens)
                .then_with(|| b.end_time.cmp(&a.end_time))
        }),
        "requests" => items.sort_by(|a, b| {
            b.request_count
                .cmp(&a.request_count)
                .then_with(|| b.end_time.cmp(&a.end_time))
        }),
        _ => items.sort_by(|a, b| {
            b.end_time
                .cmp(&a.end_time)
                .then_with(|| {
                    b.total_cost
                        .partial_cmp(&a.total_cost)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
        }),
    }
}

/// 组装分组响应（纯逻辑，供命令与单测共用）
pub(crate) fn assemble_groups_response(
    dataset: Vec<(SessionSummaryItem, String, String, String, bool)>,
    params: &SessionQueryParams,
) -> SessionGroupsResponse {
    // 1. 收集当前时间窗内全部可用客户端（不受 client_types 自身筛选影响）
    let mut client_set: HashSet<String> = HashSet::new();
    for (item, _, _, _, _) in &dataset {
        if !item.client_type.is_empty() {
            client_set.insert(item.client_type.clone());
        }
    }
    let mut available_clients: Vec<String> = client_set.into_iter().collect();
    available_clients.sort();

    // 2. 过滤并按 group_key 聚合
    let client_filter = normalize_client_filter(&params.client_types);
    let search_lower = normalize_search(&params.search);

    struct GroupAcc {
        group_kind: String,
        display_name: String,
        project_dir: String,
        subtitle: String,
        clients: HashSet<String>,
        session_count: i64,
        total_cost: f64,
        total_tokens: i64,
        total_requests: i64,
        first_at: i64,
        last_at: i64,
        can_open_terminal: bool,
    }

    let mut groups_map: HashMap<String, GroupAcc> = HashMap::new();
    let mut summary = SessionOverviewStats::default();

    for (item, group_kind, subtitle, _, can_open_terminal) in dataset {
        if !matches_filters(&item, &client_filter, &search_lower) {
            continue;
        }
        summary.session_count += 1;
        summary.total_cost += item.total_cost;
        summary.total_tokens += item.total_tokens;
        summary.total_requests += item.request_count;

        groups_map
            .entry(item.group_key.clone())
            .and_modify(|g| {
                g.session_count += 1;
                g.total_cost += item.total_cost;
                g.total_tokens += item.total_tokens;
                g.total_requests += item.request_count;
                if item.start_time > 0 && (g.first_at == 0 || item.start_time < g.first_at) {
                    g.first_at = item.start_time;
                }
                g.last_at = g.last_at.max(item.end_time);
                if !item.client_type.is_empty() {
                    g.clients.insert(item.client_type.clone());
                }
            })
            .or_insert_with(|| {
                let mut clients = HashSet::new();
                if !item.client_type.is_empty() {
                    clients.insert(item.client_type.clone());
                }
                GroupAcc {
                    group_kind,
                    display_name: item.group_name,
                    project_dir: item.project_dir,
                    subtitle,
                    clients,
                    session_count: 1,
                    total_cost: item.total_cost,
                    total_tokens: item.total_tokens,
                    total_requests: item.request_count,
                    first_at: item.start_time,
                    last_at: item.end_time,
                    can_open_terminal,
                }
            });
    }

    let mut groups: Vec<SessionGroupCard> = groups_map
        .into_iter()
        .map(|(group_key, acc)| {
            let mut client_types: Vec<String> = acc.clients.into_iter().collect();
            client_types.sort();
            SessionGroupCard {
                group_key,
                group_kind: acc.group_kind,
                display_name: acc.display_name,
                project_dir: acc.project_dir,
                subtitle: acc.subtitle,
                client_types,
                session_count: acc.session_count,
                total_cost: acc.total_cost,
                total_tokens: acc.total_tokens,
                total_requests: acc.total_requests,
                first_at: acc.first_at,
                last_at: acc.last_at,
                can_open_terminal: acc.can_open_terminal,
            }
        })
        .collect();

    sort_groups(&mut groups, params.sort_by.as_deref());
    summary.group_count = groups.len() as i64;

    SessionGroupsResponse {
        summary,
        available_clients,
        groups,
    }
}

/// 组装分页会话列表响应（扁平会话流与分组二级列表共用，纯逻辑）
pub(crate) fn assemble_list_response(
    dataset: Vec<(SessionSummaryItem, String, String, String, bool)>,
    params: &SessionListParams,
) -> SessionListResponse {
    let target_group = params
        .group_key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut client_set: HashSet<String> = HashSet::new();
    for (item, _, _, _, _) in &dataset {
        if let Some(gk) = target_group {
            if item.group_key != gk {
                continue;
            }
        }
        if !item.client_type.is_empty() {
            client_set.insert(item.client_type.clone());
        }
    }
    let mut available_clients: Vec<String> = client_set.into_iter().collect();
    available_clients.sort();

    let client_filter = normalize_client_filter(&params.query.client_types);
    let search_lower = normalize_search(&params.query.search);

    let mut filtered: Vec<SessionSummaryItem> = Vec::new();
    let mut group_keys: HashSet<String> = HashSet::new();
    let mut summary = SessionOverviewStats::default();

    for (item, _, _, _, _) in dataset {
        if let Some(gk) = target_group {
            if item.group_key != gk {
                continue;
            }
        }
        if !matches_filters(&item, &client_filter, &search_lower) {
            continue;
        }
        summary.session_count += 1;
        summary.total_cost += item.total_cost;
        summary.total_tokens += item.total_tokens;
        summary.total_requests += item.request_count;
        group_keys.insert(item.group_key.clone());
        filtered.push(item);
    }
    summary.group_count = group_keys.len() as i64;

    sort_sessions(&mut filtered, params.query.sort_by.as_deref());

    let total = filtered.len();
    let page_size = params
        .page_size
        .unwrap_or(DEFAULT_PAGE_SIZE)
        .clamp(1, MAX_PAGE_SIZE);
    let page = params.page.unwrap_or(1).max(1);
    let start = (page - 1).saturating_mul(page_size);
    let items = if start < total {
        filtered.into_iter().skip(start).take(page_size).collect()
    } else {
        Vec::new()
    };

    SessionListResponse {
        summary,
        available_clients,
        total,
        page,
        page_size,
        items,
    }
}

/// 组装单条会话展开详情（按需懒加载，含父子代理明细拆解，纯逻辑）
pub(crate) fn assemble_single_session_detail(
    session_records: &[RawRecord],
    session_id: &str,
    codex_fwd: &HashMap<String, String>,
    metas: &HashMap<String, SessionMetaRow>,
    pricing: &PricingEngine,
    tz_offset: i64,
) -> SessionExpandedDetail {
    let parent_fwd = build_parent_session_mapping(metas);
    let merge_fwd = combine_session_mappings(codex_fwd, &parent_fwd);

    // 展开 Codex 合并 ID + 父子代理 ID 为原始 session_id 集合
    let mut matching_ids: HashSet<String> = HashSet::new();
    matching_ids.insert(session_id.to_string());
    for (orig, target) in &merge_fwd {
        if target == session_id {
            matching_ids.insert(orig.clone());
        }
    }

    let matched: Vec<RawRecord> = session_records
        .iter()
        .filter(|r| matching_ids.contains(&r.session_id))
        .cloned()
        .collect();

    if matched.is_empty() {
        return SessionExpandedDetail {
            session_id: session_id.to_string(),
            max_context_width: 0,
            cache_hit_rate: 0.0,
            timestamps: Vec::new(),
            model_breakdown: Vec::new(),
            subagents: Vec::new(),
        };
    }

    // 1. 统计归并到该父会话下的各个子代理独立消耗（仅针对 parent_fwd 映射进来的子代理）
    let child_records: Vec<RawRecord> = matched
        .iter()
        .filter(|r| {
            r.session_id != session_id
                && parent_fwd.get(&r.session_id).map(String::as_str) == Some(session_id)
        })
        .cloned()
        .collect();

    let mut subagents: Vec<SubagentSummary> = if child_records.is_empty() {
        Vec::new()
    } else {
        let child_bds = aggregate_session_breakdown(&child_records);
        let child_req_tokens: Vec<SessionRequestToken> = child_records
            .iter()
            .map(|r| SessionRequestToken {
                session_id: r.session_id.clone(),
                model: r.model.clone(),
                provider_id: r.provider_id.clone(),
                created_at: r.created_at,
                input_tokens: r.input_tokens,
                output_tokens: r.output_tokens,
                cache_read: r.cache_read,
                cache_creation: r.cache_creation,
            })
            .collect();
        let child_costs = compute_session_costs(&child_req_tokens, pricing, tz_offset);
        child_bds
            .into_iter()
            .map(|sb| {
                let agent_name = metas
                    .get(&sb.session_id)
                    .map(|m| m.agent_name.clone())
                    .filter(|n| !n.is_empty())
                    .unwrap_or_else(|| "subagent".to_string());
                SubagentSummary {
                    session_id: sb.session_id.clone(),
                    agent_name,
                    request_count: sb.requests,
                    total_tokens: sb.input_tokens + sb.output_tokens + sb.cache_read + sb.cache_creation,
                    total_cost: child_costs.get(&sb.session_id).copied().unwrap_or(0.0),
                    start_time: sb.first_at,
                    end_time: sb.last_at,
                }
            })
            .collect()
    };
    subagents.sort_by(|a, b| {
        a.start_time
            .cmp(&b.start_time)
            .then_with(|| a.session_id.cmp(&b.session_id))
    });

    // 2. 合并聚合父会话与全部子代理的整体上下文、缓存命中率、时间密度与模型费用
    let mut max_ctx = 0i64;
    let mut total_input = 0i64;
    let mut total_cache_read = 0i64;
    let mut total_cache_creation = 0i64;
    let mut timestamps: Vec<i64> = Vec::with_capacity(matched.len());

    let normalized_records: Vec<RawRecord> = matched
        .into_iter()
        .map(|mut r| {
            let ctx = r.input_tokens + r.cache_read;
            if ctx > max_ctx {
                max_ctx = ctx;
            }
            total_input += r.input_tokens;
            total_cache_read += r.cache_read;
            total_cache_creation += r.cache_creation;
            timestamps.push(r.created_at);
            r.session_id = session_id.to_string();
            r
        })
        .collect();
    timestamps.sort_unstable();

    let denom = total_input + total_cache_read + total_cache_creation;
    let cache_hit_rate = if denom > 0 {
        total_cache_read as f64 / denom as f64
    } else {
        0.0
    };

    let req_tokens: Vec<SessionRequestToken> = normalized_records
        .iter()
        .map(|r| SessionRequestToken {
            session_id: r.session_id.clone(),
            model: r.model.clone(),
            provider_id: r.provider_id.clone(),
            created_at: r.created_at,
            input_tokens: r.input_tokens,
            output_tokens: r.output_tokens,
            cache_read: r.cache_read,
            cache_creation: r.cache_creation,
        })
        .collect();
    let model_tokens = aggregate_session_model_tokens(&normalized_records);
    let model_costs = compute_session_model_costs(&req_tokens, &model_tokens, pricing, tz_offset);

    let mut model_breakdown: Vec<SessionModelCostEntry> = model_costs
        .get(session_id)
        .map(|mc| {
            mc.iter()
                .map(|(model, data)| {
                    let mut tier_vec: Vec<ContextTierCost> = data
                        .tier_costs
                        .iter()
                        .filter(|(_, c)| **c > 0.0)
                        .map(|(threshold, cost)| ContextTierCost {
                            threshold: *threshold,
                            cost: *cost,
                            tokens: data.tier_tokens.get(threshold).copied().unwrap_or(0),
                        })
                        .collect();
                    tier_vec.sort_by_key(|t| t.threshold);
                    SessionModelCostEntry {
                        session_id: session_id.to_string(),
                        model: model.clone(),
                        cost: data.cost,
                        input_tokens: data.input_tokens,
                        output_tokens: data.output_tokens,
                        cache_read_tokens: data.cache_read,
                        cache_creation_tokens: data.cache_creation,
                        input_cost: data.breakdown[0],
                        output_cost: data.breakdown[1],
                        cache_read_cost: data.breakdown[2],
                        cache_creation_cost: data.breakdown[3],
                        context_tier_costs: tier_vec,
                    }
                })
                .collect()
        })
        .unwrap_or_default();

    model_breakdown.sort_by(|a, b| {
        b.cost
            .partial_cmp(&a.cost)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.model.cmp(&b.model))
    });

    SessionExpandedDetail {
        session_id: session_id.to_string(),
        max_context_width: max_ctx,
        cache_hit_rate,
        timestamps,
        model_breakdown,
        subagents,
    }
}

/// 沿 `parent_session_id` 迭代补齐祖先会话的元数据（确保时间窗内仅有子代理请求时也能拿到父会话标题与目录）。
fn hydrate_ancestor_metas(
    metas: &mut HashMap<String, SessionMetaRow>,
    app_db: &crate::services::app_db::AppDbService,
) {
    for _ in 0..8 {
        let missing_parents: Vec<String> = metas
            .values()
            .map(|m| m.parent_session_id.as_str())
            .filter(|pid| !pid.is_empty() && !metas.contains_key(*pid))
            .map(str::to_string)
            .collect::<HashSet<_>>()
            .into_iter()
            .collect();
        if missing_parents.is_empty() {
            break;
        }
        let Ok(fetched) = app_db.get_session_metas(&missing_parents) else {
            break;
        };
        if fetched.is_empty() {
            break;
        }
        for (k, v) in fetched {
            metas.insert(k, v);
        }
    }
}

/// 公共数据准备：全量去重 → 按能力筛选 9 个真实会话源 → Codex 合并 → 精准解析元数据
fn prepare_session_context(
    query: &SessionQueryParams,
    state: &State<AppState>,
) -> Result<
    (
        Vec<RawRecord>,
        SourceCapabilitiesMap,
        HashMap<String, String>,
        HashMap<String, SessionMetaRow>,
    ),
    String,
> {
    crate::commands::cursor::sync_and_reload_if_needed(state)?;
    let sources = state.data_sources.read().map_err(|e| e.to_string())?;
    if sources.is_empty() {
        return Err("未加载数据库".to_string());
    }

    let filter_params = to_filter_params(query);
    // 1. 先在全部已启用数据源上做跨源优先级去重（端侧吸收网关）
    let all_records = fetch_deduped_records(&sources, &filter_params)?;

    // 2. 收集允许进入会话分析的数据源集合及其声明能力
    let mut allowed_sources: HashSet<String> = HashSet::new();
    let mut source_caps: SourceCapabilitiesMap = HashMap::new();
    for entry in sources.iter() {
        if !entry.enabled {
            continue;
        }
        let cap = entry.source.capabilities();
        if cap.supports_sessions() {
            let label = entry.db_type.label().to_string();
            allowed_sources.insert(label.clone());
            source_caps.insert(label, cap);
        }
    }

    let session_records: Vec<RawRecord> = all_records
        .into_iter()
        .filter(|r| !r.session_id.is_empty() && allowed_sources.contains(&r.db_type))
        .collect();

    if session_records.is_empty() {
        return Ok((Vec::new(), source_caps, HashMap::new(), HashMap::new()));
    }

    // 3. Codex 会话合并映射（仅作用于 CCS 中的 Codex 记录）
    let codex_fwd = crate::services::codex_sessions::build_codex_session_mapping(&session_records);

    // 4. 构建精准解析提示表并补齐元数据
    let mut hints: HashMap<String, SessionResolveHint> = HashMap::new();
    for r in &session_records {
        hints
            .entry(r.session_id.clone())
            .and_modify(|h| {
                if h.client_hint.is_empty() && !r.client_hint.is_empty() {
                    h.client_hint = r.client_hint.clone();
                }
            })
            .or_insert_with(|| SessionResolveHint {
                db_type: r.db_type.clone(),
                client_hint: r.client_hint.clone(),
            });
    }
    // 合并后的真实 Codex session_id 也纳入查询，确保能命中已缓存的真实 ID 元数据
    for real_sid in codex_fwd.values() {
        hints.entry(real_sid.clone()).or_insert_with(|| SessionResolveHint {
            db_type: "CCS".to_string(),
            client_hint: "codex".to_string(),
        });
    }

    let metas = {
        let app_db = state.app_db.lock().map_err(|e| e.to_string())?;
        // 统一通过 DataSource 扩展钩子按需同步各源外部元数据（各自带 mtime/stamp 缓存，零硬编码）
        for entry in sources.iter() {
            if entry.enabled && entry.source.capabilities().supports_sessions() {
                entry.source.sync_session_metadata(&app_db);
            }
        }
        let mut resolved = resolve_sessions_metadata(&hints, &app_db, &sources)?;
        hydrate_ancestor_metas(&mut resolved, &app_db);
        resolved
    };

    Ok((session_records, source_caps, codex_fwd, metas))
}

/// 一级分组视图查询（本地项目 + 工作区 / 无目录应用分组 + 未归属）
#[tauri::command]
pub fn query_session_groups(
    params: SessionQueryParams,
    state: State<AppState>,
) -> Result<SessionGroupsResponse, String> {
    let (session_records, source_kinds, codex_fwd, metas) = prepare_session_context(&params, &state)?;
    if session_records.is_empty() {
        return Ok(SessionGroupsResponse {
            summary: SessionOverviewStats::default(),
            available_clients: Vec::new(),
            groups: Vec::new(),
        });
    }
    let pricing = state.pricing_engine.read().map_err(|e| e.to_string())?;
    let tz_offset = params.tz_offset.unwrap_or(0);
    let dataset = build_session_dataset(
        &session_records,
        &source_kinds,
        &codex_fwd,
        &metas,
        &pricing,
        tz_offset,
    );
    Ok(assemble_groups_response(dataset, &params))
}

/// 会话列表分页查询（扁平会话流与分组二级页共用）
#[tauri::command]
pub fn query_session_list(
    params: SessionListParams,
    state: State<AppState>,
) -> Result<SessionListResponse, String> {
    let (session_records, source_kinds, codex_fwd, metas) =
        prepare_session_context(&params.query, &state)?;
    if session_records.is_empty() {
        return Ok(SessionListResponse {
            summary: SessionOverviewStats::default(),
            available_clients: Vec::new(),
            total: 0,
            page: params.page.unwrap_or(1).max(1),
            page_size: params
                .page_size
                .unwrap_or(DEFAULT_PAGE_SIZE)
                .clamp(1, MAX_PAGE_SIZE),
            items: Vec::new(),
        });
    }
    let pricing = state.pricing_engine.read().map_err(|e| e.to_string())?;
    let tz_offset = params.query.tz_offset.unwrap_or(0);
    let dataset = build_session_dataset(
        &session_records,
        &source_kinds,
        &codex_fwd,
        &metas,
        &pricing,
        tz_offset,
    );
    Ok(assemble_list_response(dataset, &params))
}

/// 单会话展开详情查询（按需懒加载：上下文、缓存命中率、密度图、模型拆解）
#[tauri::command]
pub fn query_session_detail(
    params: SessionQueryParams,
    session_id: String,
    state: State<AppState>,
) -> Result<SessionExpandedDetail, String> {
    if session_id.trim().is_empty() {
        return Ok(SessionExpandedDetail {
            session_id,
            max_context_width: 0,
            cache_hit_rate: 0.0,
            timestamps: Vec::new(),
            model_breakdown: Vec::new(),
            subagents: Vec::new(),
        });
    }
    let (session_records, _source_kinds, codex_fwd, metas) =
        prepare_session_context(&params, &state)?;
    let pricing = state.pricing_engine.read().map_err(|e| e.to_string())?;
    let tz_offset = params.tz_offset.unwrap_or(0);

    Ok(assemble_single_session_detail(
        &session_records,
        &session_id,
        &codex_fwd,
        &metas,
        &pricing,
        tz_offset,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::services::app_db::AppDbService;
    use crate::services::cloud_pricing;

    fn test_pricing() -> PricingEngine {
        let table = cloud_pricing::parse_cloud_pricing(
            r#"{
                "version": 1, "updatedAt": 1, "currency": "RMB",
                "models": [
                    { "modelId": "claude-sonnet-4", "inputCostPerMillion": 10, "outputCostPerMillion": 20,
                      "cacheReadCostPerMillion": 1, "cacheCreationCostPerMillion": 12 }
                ]
            }"#,
        )
        .unwrap();
        let db = AppDbService::new_in_memory().unwrap();
        db.save_cloud_pricing(&table).unwrap();
        let mut engine = PricingEngine::new();
        engine.refresh(&db).unwrap();
        engine
    }

    fn make_record(
        session_id: &str,
        db_type: &str,
        client_hint: &str,
        created_at: i64,
        input: i64,
        output: i64,
        cache_read: i64,
    ) -> RawRecord {
        RawRecord {
            session_id: session_id.to_string(),
            model: "claude-sonnet-4".to_string(),
            provider_id: db_type.to_string(),
            request_id: format!("{}-{}-{}", db_type, session_id, created_at),
            db_type: db_type.to_string(),
            client_hint: client_hint.to_string(),
            created_at,
            input_tokens: input,
            output_tokens: output,
            cache_read,
            cache_creation: 0,
            latency: 100,
            is_codex: client_hint == "codex",
        }
    }

    fn cap(project_kind: ProjectKind, fallback_group_by_source: bool) -> SourceCapabilities {
        SourceCapabilities {
            session_granularity: crate::services::data_source::SessionGranularity::Real,
            project_kind,
            fallback_group_by_source,
            incremental_scan: true,
        }
    }

    fn default_source_caps() -> SourceCapabilitiesMap {
        let mut m = HashMap::new();
        m.insert("CCS".into(), cap(ProjectKind::LocalPath, false));
        m.insert("OpenCode".into(), cap(ProjectKind::LocalPath, false));
        m.insert("Kimi".into(), cap(ProjectKind::LocalPath, false));
        m.insert("PI".into(), cap(ProjectKind::LocalPath, false));
        m.insert("DSH".into(), cap(ProjectKind::LocalPath, true));
        m.insert("Proma".into(), cap(ProjectKind::Workspace, false));
        m.insert("Antigravity".into(), cap(ProjectKind::LocalPath, true));
        m.insert("ZCode".into(), cap(ProjectKind::None, true));
        m.insert("MiniMax".into(), cap(ProjectKind::None, true));
        m
    }

    #[test]
    fn groups_merge_cross_source_local_paths_and_separate_workspace_and_source_cards() {
        let pricing = test_pricing();
        let records = vec![
            make_record("s-claude", "CCS", "claude", 1000, 1000, 500, 200),
            make_record("s-kimi", "Kimi", "", 1100, 2000, 500, 0),
            make_record("s-proma", "Proma", "", 1200, 1000, 100, 0),
            make_record("s-ag", "Antigravity", "", 1300, 500, 500, 0),
            make_record("s-dsh-plugin", "DSH", "", 1400, 300, 100, 0),
            make_record("s-orphan", "CCS", "gemini", 1500, 400, 100, 0),
        ];

        let mut metas = HashMap::new();
        // 路径仅斜杠方向与大小写不同，应合并到同一本地项目卡片
        metas.insert(
            "s-claude".to_string(),
            SessionMetaRow {
                session_id: "s-claude".into(),
                db_type: "CCS".into(),
                client_type: "claude".into(),
                project_dir: "/Users/demo/App/".into(),
                project_kind: "local_path".into(),
                title: "重构登录".into(),
                updated_at: 1000,
                ..Default::default()
            },
        );
        metas.insert(
            "s-kimi".to_string(),
            SessionMetaRow {
                session_id: "s-kimi".into(),
                db_type: "Kimi".into(),
                client_type: "kimi".into(),
                project_dir: "\\users\\demo\\app".into(),
                project_kind: "local_path".into(),
                title: "Kimi 排查".into(),
                updated_at: 1100,
                ..Default::default()
            },
        );
        metas.insert(
            "s-proma".to_string(),
            SessionMetaRow {
                session_id: "s-proma".into(),
                db_type: "Proma".into(),
                client_type: "proma".into(),
                project_dir: "前端研发区".into(),
                project_kind: "workspace".into(),
                title: "样式优化".into(),
                updated_at: 1200,
                ..Default::default()
            },
        );

        let dataset = build_session_dataset(
            &records,
            &default_source_caps(),
            &HashMap::new(),
            &metas,
            &pricing,
            8,
        );
        let resp = assemble_groups_response(dataset, &SessionQueryParams::default());

        assert_eq!(resp.summary.session_count, 6);
        // 1 本地项目（Claude + Kimi 合并） + 1 Proma 工作区 + 1 Antigravity 应用组 + 1 DSH 无目录组 + 1 未归属（CCS gemini）
        assert_eq!(resp.groups.len(), 5);

        let local = resp.groups.iter().find(|g| g.group_kind == "local_path").unwrap();
        assert_eq!(local.session_count, 2);
        assert!(local.can_open_terminal);
        assert_eq!(local.client_types, vec!["claude".to_string(), "kimi".to_string()]);

        let ws = resp.groups.iter().find(|g| g.group_kind == "workspace").unwrap();
        assert_eq!(ws.display_name, "前端研发区");
        assert!(!ws.can_open_terminal, "Proma 逻辑工作区不得触发打开终端");

        assert!(resp.groups.iter().any(|g| g.group_key == "source:Antigravity" && !g.can_open_terminal));
        assert!(resp.groups.iter().any(|g| g.group_key == "source:DSH" && !g.can_open_terminal));
        assert!(resp.groups.iter().any(|g| g.group_key == "unassigned" && g.client_types == vec!["gemini"]));
    }

    #[test]
    fn resume_whitelist_only_enables_four_supported_clients_and_list_paginates() {
        let pricing = test_pricing();
        let records = vec![
            make_record("s1", "CCS", "claude", 100, 100, 10, 0),
            make_record("s2", "OpenCode", "", 200, 100, 10, 0),
            make_record("s3", "CCS", "codex", 300, 100, 10, 0),
            make_record("s4", "CCS", "grokbuild", 400, 100, 10, 0),
            make_record("s5", "Kimi", "", 500, 100, 10, 0),
            make_record("s6", "PI", "", 600, 100, 10, 0),
            make_record("s7", "Antigravity", "", 700, 100, 10, 0),
        ];

        let dataset = build_session_dataset(
            &records,
            &default_source_caps(),
            &HashMap::new(),
            &HashMap::new(),
            &pricing,
            8,
        );

        // 验证第一页每页 3 条，默认按 last_active 降序（s7, s6, s5）
        let list = assemble_list_response(
            dataset.clone(),
            &SessionListParams {
                query: SessionQueryParams::default(),
                group_key: None,
                page: Some(1),
                page_size: Some(3),
            },
        );
        assert_eq!(list.total, 7);
        assert_eq!(list.items.len(), 3);
        assert_eq!(list.items[0].session_id, "s7");
        assert!(!list.items[0].can_resume);
        assert_eq!(list.items[1].session_id, "s6");
        assert!(!list.items[1].can_resume, "PI 不得误标为可恢复");
        assert_eq!(list.items[2].session_id, "s5");
        assert!(!list.items[2].can_resume, "Kimi 不得误标为可恢复");

        // 第二页应包含 grokbuild / codex / opencode，均可恢复
        let page2 = assemble_list_response(
            dataset,
            &SessionListParams {
                query: SessionQueryParams::default(),
                group_key: None,
                page: Some(2),
                page_size: Some(3),
            },
        );
        assert_eq!(page2.items.len(), 3);
        assert!(page2.items.iter().all(|i| i.can_resume));
    }

    #[test]
    fn single_session_detail_computes_context_cache_and_codex_merge() {
        let pricing = test_pricing();
        let records = vec![
            make_record("raw-1", "CCS", "codex", 1000, 1000, 200, 3000),
            make_record("raw-2", "CCS", "codex", 1050, 2000, 400, 6000),
            make_record("other", "OpenCode", "", 1100, 500, 100, 0),
        ];
        let mut codex_fwd = HashMap::new();
        codex_fwd.insert("raw-1".to_string(), "codex-real-1".to_string());
        codex_fwd.insert("raw-2".to_string(), "codex-real-1".to_string());

        let detail = assemble_single_session_detail(
            &records,
            "codex-real-1",
            &codex_fwd,
            &HashMap::new(),
            &pricing,
            8,
        );
        assert_eq!(detail.max_context_width, 8000);
        assert_eq!(detail.timestamps, vec![1000, 1050]);
        // cache_read = 9000, denom = 3000 + 9000 = 12000 -> 0.75
        assert!((detail.cache_hit_rate - 0.75).abs() < 1e-9);
        assert_eq!(detail.model_breakdown.len(), 1);
        assert_eq!(detail.model_breakdown[0].input_tokens, 3000);
        assert_eq!(detail.model_breakdown[0].output_tokens, 600);
        assert!(detail.subagents.is_empty());
    }

    #[test]
    fn antigravity_subagents_merge_into_root_parent_with_parent_workspace_and_detail_breakdown() {
        let pricing = test_pricing();
        let records = vec![
            make_record("ag-root", "Antigravity", "", 1000, 1000, 200, 500),
            make_record("ag-child-research", "Antigravity", "", 1020, 400, 100, 200),
            make_record("ag-grandchild-browser", "Antigravity", "", 1050, 300, 50, 0),
        ];

        let source_caps = default_source_caps();

        let mut metas = HashMap::new();
        metas.insert(
            "ag-root".into(),
            SessionMetaRow {
                session_id: "ag-root".into(),
                db_type: "Antigravity".into(),
                client_type: "antigravity".into(),
                project_dir: "/Users/demo/cc-switch-analyzer".into(),
                project_kind: "local_path".into(),
                title: "重构会话模块".into(),
                parent_session_id: String::new(),
                agent_name: String::new(),
                updated_at: 1000,
            },
        );
        metas.insert(
            "ag-child-research".into(),
            SessionMetaRow {
                session_id: "ag-child-research".into(),
                db_type: "Antigravity".into(),
                client_type: "antigravity".into(),
                // 子代理带有临时 worktree 路径，不得覆盖父会话真实仓库路径
                project_dir: "/Users/demo/.gemini/antigravity/worktrees/tmp-1".into(),
                project_kind: "local_path".into(),
                title: String::new(),
                parent_session_id: "ag-root".into(),
                agent_name: "research".into(),
                updated_at: 1020,
            },
        );
        metas.insert(
            "ag-grandchild-browser".into(),
            SessionMetaRow {
                session_id: "ag-grandchild-browser".into(),
                db_type: "Antigravity".into(),
                client_type: "antigravity".into(),
                project_dir: String::new(),
                project_kind: "none".into(),
                title: String::new(),
                parent_session_id: "ag-child-research".into(),
                agent_name: "browser".into(),
                updated_at: 1050,
            },
        );

        let dataset = build_session_dataset(
            &records,
            &source_caps,
            &HashMap::new(),
            &metas,
            &pricing,
            8,
        );
        let list = assemble_list_response(dataset, &SessionListParams::default());
        assert_eq!(list.total, 1, "父会话与所有嵌套子代理应归并为一个会话");
        let item = &list.items[0];
        assert_eq!(item.session_id, "ag-root");
        assert_eq!(item.title, "重构会话模块");
        assert_eq!(item.project_dir, "/Users/demo/cc-switch-analyzer");
        assert_eq!(item.request_count, 3);
        assert_eq!(item.subagent_count, 2);

        let detail = assemble_single_session_detail(
            &records,
            "ag-root",
            &HashMap::new(),
            &metas,
            &pricing,
            8,
        );
        assert_eq!(detail.timestamps, vec![1000, 1020, 1050]);
        assert_eq!(detail.subagents.len(), 2);
        assert_eq!(detail.subagents[0].agent_name, "research");
        assert_eq!(detail.subagents[0].request_count, 1);
        assert_eq!(detail.subagents[1].agent_name, "browser");
        assert_eq!(detail.subagents[1].request_count, 1);
    }
}
