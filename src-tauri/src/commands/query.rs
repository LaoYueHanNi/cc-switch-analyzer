use std::collections::HashMap;
use tauri::State;

use crate::AppState;
use crate::models::*;
use crate::models::CompareBucket;
use crate::services::data_source::*;
use crate::services::precompute::*;
use crate::services::dedup::*;
use crate::services::pipeline::*;
use crate::utils::SESSION_TOP_N;

macro_rules! require_sources {
    ($sources:expr) => {
        if $sources.is_empty() {
            return Err("未加载数据库".to_string());
        }
    };
}

/// 并行线程 join，将 panic 转为日志而非进程崩溃。
fn join_scoped<T>(handle: std::thread::ScopedJoinHandle<'_, Option<T>>) -> Option<T> {
    match handle.join() {
        Ok(v) => v,
        Err(_) => {
            log::error!("[QUERY] 并行查询线程 panic");
            None
        }
    }
}

/// 并行查询辅助函数。调用者需预先 clone 参数。
/// `query` 接收 `&(entry, &cloned_params)` 元组，对每个数据源执行查询。
fn parallel_query<P, R, F>(
    sources: &[SourceEntry],
    params: P,
    label: &str,
    query: F,
) -> Vec<R>
where
    P: Clone + Sync + 'static,
    R: Send + 'static,
    F: for<'a> Fn(&'a SourceEntry, &'a P) -> Result<R, String> + Sync + Clone + Send,
{
    // 为每个 source 预 clone params，确保引用在 scope 内有效
    let params_cloned: Vec<_> = sources.iter().map(|_| params.clone()).collect();
    std::thread::scope(|s| {
        let handles: Vec<_> = sources.iter().zip(params_cloned.iter()).map(|(entry, p)| {
            let l = label.to_string();
            let q = query.clone();
            s.spawn(move || {
                q(entry, p).map_err(|e| {
                    log::warn!("[QUERY] {} 数据源({}) 查询失败: {}", l, entry.db_type.label(), e);
                    e
                }).ok()
            })
        }).collect();
        handles.into_iter().filter_map(join_scoped).collect()
    })
}

/// 数据源级过滤的并行查询：provider_id 命中数据源 canonical 名（如 "CCS"）时
/// 只查询该源并剥离内部 provider 过滤（源返回全量）；否则保持原 provider 过滤语义。
fn parallel_query_scoped<R, F>(
    sources: &[SourceEntry],
    params: &FilterParams,
    label: &str,
    query: F,
) -> Vec<R>
where
    R: Send + 'static,
    F: for<'a> Fn(&'a SourceEntry, &'a FilterParams) -> Result<R, String> + Sync + Clone + Send,
{
    let (scoped, scoped_params) = scope_to_provider_source(sources, params);
    let params_cloned: Vec<FilterParams> = scoped.iter().map(|_| scoped_params.clone()).collect();
    std::thread::scope(|s| {
        let handles: Vec<_> = scoped.into_iter().zip(&params_cloned).map(|(entry, p)| {
            let l = label.to_string();
            let q = query.clone();
            s.spawn(move || {
                q(entry, p).map_err(|e| {
                    log::warn!("[QUERY] {} 数据源({}) 查询失败: {}", l, entry.db_type.label(), e);
                    e
                }).ok()
            })
        }).collect();
        handles.into_iter().filter_map(join_scoped).collect()
    })
}


#[tauri::command]
pub fn query_summary(params: FilterParams, state: State<AppState>) -> Result<SummaryData, String> {
    crate::commands::cursor::sync_and_reload_if_needed(&state)?;
    let sources = state.data_sources.read().map_err(|e| e.to_string())?;
    require_sources!(sources);
    let records = fetch_deduped_records(&sources, &params)?;
    Ok(aggregate_summary(&records))
}

#[tauri::command]
pub fn query_by_model(params: FilterParams, state: State<AppState>) -> Result<Vec<ModelBreakdown>, String> {
    crate::commands::cursor::sync_and_reload_if_needed(&state)?;
    let sources = state.data_sources.read().map_err(|e| e.to_string())?;
    require_sources!(sources);
    let records = fetch_deduped_records(&sources, &params)?;
    let pricing = state.pricing_engine.read().map_err(|e| e.to_string())?;
    Ok(fold_model_breakdown(aggregate_model_breakdown(&records), &pricing))
}

#[tauri::command]
pub fn query_by_provider(params: FilterParams, state: State<AppState>) -> Result<Vec<ProviderBreakdown>, String> {
    crate::commands::cursor::sync_and_reload_if_needed(&state)?;
    let sources = state.data_sources.read().map_err(|e| e.to_string())?;
    require_sources!(sources);
    let records = fetch_deduped_records(&sources, &params)?;
    let provider_names = collect_provider_names(&sources);
    Ok(aggregate_provider_breakdown(&records, &provider_names))
}

#[tauri::command]
pub fn query_provider_model_tokens(params: FilterParams, state: State<AppState>) -> Result<Vec<ProviderModelToken>, String> {
    crate::commands::cursor::sync_and_reload_if_needed(&state)?;
    let sources = state.data_sources.read().map_err(|e| e.to_string())?;
    require_sources!(sources);
    let records = fetch_deduped_records(&sources, &params)?;
    Ok(aggregate_provider_model_tokens(&records))
}

#[tauri::command]
pub fn query_daily_trend(params: FilterParams, state: State<AppState>) -> Result<Vec<DailyTrendRow>, String> {
    crate::commands::cursor::sync_and_reload_if_needed(&state)?;
    let sources = state.data_sources.read().map_err(|e| e.to_string())?;
    require_sources!(sources);
    let records = fetch_deduped_records(&sources, &params)?;
    let tz_offset = params.tz_offset.unwrap_or(0);
    let pricing = state.pricing_engine.read().map_err(|e| e.to_string())?;
    Ok(fold_trend_rows(aggregate_daily_trend(&records, tz_offset), &pricing))
}

#[tauri::command]
pub fn query_hourly_trend(params: FilterParams, state: State<AppState>) -> Result<Vec<DailyTrendRow>, String> {
    crate::commands::cursor::sync_and_reload_if_needed(&state)?;
    let sources = state.data_sources.read().map_err(|e| e.to_string())?;
    require_sources!(sources);
    let records = fetch_deduped_records(&sources, &params)?;
    let tz_offset = params.tz_offset.unwrap_or(0);
    let pricing = state.pricing_engine.read().map_err(|e| e.to_string())?;
    Ok(fold_trend_rows(aggregate_hourly_trend(&records, tz_offset), &pricing))
}

#[tauri::command]
pub fn query_session_model_tokens(params: FilterParams, state: State<AppState>) -> Result<Vec<SessionModelToken>, String> {
    crate::commands::cursor::sync_and_reload_if_needed(&state)?;
    let sources = state.data_sources.read().map_err(|e| e.to_string())?;
    require_sources!(sources);
    let records = fetch_deduped_records(&sources, &params)?;
    Ok(aggregate_session_model_tokens(&records))
}

#[tauri::command]
pub fn query_session_request_tokens(params: FilterParams, state: State<AppState>) -> Result<Vec<SessionRequestToken>, String> {
    crate::commands::cursor::sync_and_reload_if_needed(&state)?;
    let sources = state.data_sources.read().map_err(|e| e.to_string())?;
    require_sources!(sources);
    // 数据源级过滤：provider_id 命中数据源 canonical 名时只看该源。
    // 缓存记录无 db_type 列，按 provider→数据源映射归并后再比对。
    let source_hit = params
        .provider_id
        .as_deref()
        .filter(|p| !p.is_empty())
        .map(|pid| sources.iter().any(|s| s.enabled && s.db_type.label() == pid))
        .unwrap_or(false);
    let provider_to_db = build_provider_to_db_map(&sources);

    // 缓存记录不含 data_source 列，CCS 会话同步过滤依赖它 → 启用过滤时绕过缓存走全量查询
    let ccs_filter_enabled = params
        .ccs_filter_session_apps
        .as_ref()
        .map(|apps| !apps.is_empty())
        .unwrap_or(false);
    // 优先使用缓存（由 refresh_database 增量维护），按 params 过滤
    if !ccs_filter_enabled {
        {
            let cache = state.request_cache.lock().map_err(|e| e.to_string())?;
            if cache.len() > 0 {
                let filtered: Vec<_> = cache.records().iter()
                    .filter(|r| {
                        if let Some(from) = params.from_epoch {
                            if from > 0 && r.created_at < from { return false; }
                        }
                        if let Some(to) = params.to_epoch {
                            if to > 0 && r.created_at >= to { return false; }
                        }
                        if let Some(ref model) = params.model_id {
                            if !model.is_empty() && r.model != *model { return false; }
                        }
                        if let Some(ref provider) = params.provider_id {
                            if !provider.is_empty() {
                                if source_hit {
                                    // 数据源级过滤：记录归并到所属数据源后比对
                                    if provider_to_db.get(&r.provider_id).map(|db| db != provider).unwrap_or(true) {
                                        return false;
                                    }
                                } else if r.provider_id != *provider {
                                    return false;
                                }
                            }
                        }
                        true
                    })
                    .cloned()
                    .collect();
                return Ok(filtered);
            }
        }
    }
    // 缓存为空，回退到全量并行查询 + 去重（同样应用数据源级过滤）
    let all: Vec<Vec<SessionRequestToken>> = parallel_query_scoped(&sources, &params, "session_request_tokens", |e, p| e.source.get_session_request_tokens(p));
    Ok(dedup_request_tokens(all.into_iter().flatten().collect()))
}

#[tauri::command]
pub fn query_session_timestamps(session_ids: Vec<String>, state: State<AppState>) -> Result<HashMap<String, Vec<i64>>, String> {
    crate::commands::cursor::sync_and_reload_if_needed(&state)?;
    let sources = state.data_sources.read().map_err(|e| e.to_string())?;
    require_sources!(sources);
    let all_maps: Vec<HashMap<String, Vec<i64>>> = {
        let srcs = &sources;
        std::thread::scope(|s| {
            let handles: Vec<_> = srcs.iter().map(|e| {
                let ids = session_ids.clone();
                s.spawn(move || {
                    let label = e.db_type.label();
                    e.source.get_session_timestamps(&ids).map_err(|e| {
                        log::warn!("[QUERY] session_timestamps 数据源({}) 查询失败: {}", label, e);
                        e
                    }).ok()
                })
            }).collect();
            handles.into_iter().filter_map(join_scoped).collect()
        })
    };
    let mut result = HashMap::new();
    for map in all_maps {
        for (k, v) in map {
            result.entry(k).or_insert_with(Vec::new).extend(v);
        }
    }
    Ok(result)
}

#[tauri::command]
pub fn query_realtime(state: State<AppState>) -> Result<Vec<RealtimeBucket>, String> {
    crate::commands::cursor::sync_and_reload_if_needed(&state)?;
    let sources = state.data_sources.read().map_err(|e| e.to_string())?;
    require_sources!(sources);
    let results: Vec<Vec<RealtimeBucket>> = parallel_query(&sources, (), "realtime", |e, _| e.source.get_minute_level_token_trend());
    Ok(merge_realtime_buckets(results))
}

#[tauri::command]
pub fn query_realtime_logs(since: Option<i64>, state: State<AppState>) -> Result<RealtimeLogsPage, String> {
    crate::commands::cursor::sync_and_reload_if_needed(&state)?;
    let sources = state.data_sources.read().map_err(|e| e.to_string())?;
    require_sources!(sources);
    drop(sources);

    // CCS 会话同步过滤：实时流式日志与统计查询口径一致，
    // 按 settings 中的 ccs_filter_session_enabled / ccs_filter_session_apps 广播到数据源
    // （仅 CCS 消费，其余源 no-op）。
    let filter_apps: Option<Vec<String>> = {
        let app_db = state.app_db.lock().map_err(|e| e.to_string())?;
        if app_db.get_setting("ccs_filter_session_enabled").as_deref() != Some("1") {
            None
        } else {
            app_db
                .get_setting("ccs_filter_session_apps")
                .and_then(|v| serde_json::from_str::<Vec<String>>(&v).ok())
                .filter(|a| !a.is_empty())
        }
    };
    {
        let mut sources_w = state.data_sources.write().map_err(|e| e.to_string())?;
        for s in sources_w.iter_mut() {
            s.source.set_ccs_filter_apps(filter_apps.as_deref());
        }
    }

    let sources = state.data_sources.read().map_err(|e| e.to_string())?;
    require_sources!(sources);

    // provider_id → 数据源 canonical 名映射：动态供应商(CCS/OpenCode 内部)归并到所属数据源，
    // 供实时 Tab 一级分组
    let provider_to_db = build_provider_to_db_map(&sources);

    let (all_raw, absorbed) = run_streaming_dedup(&sources, since);
    drop(sources);

    // Codex 会话重映射：CC-Switch 给 codex 每个请求分配独立 UUID 作为 session_id，
    // 通过时间戳匹配 codex JSONL 真实 session_id 把同一会话的多个请求合并。
    // 仅对 is_codex 记录做重映射，其他数据源 session_id 保持原值。
    let codex_ts_mapping = {
        let codex_ts: Vec<i64> = all_raw.iter()
            .filter_map(|(_, _, _, ts, _, _, _, _, _, _, is_codex, _)| is_codex.then_some(*ts))
            .collect();
        crate::services::codex_sessions::get_or_build_codex_ts_mapping(&codex_ts)
    };

    let pricing = state.pricing_engine.read().map_err(|e| e.to_string())?;
    let tz_offset = (chrono::Local::now().offset().local_minus_utc() / 3600) as i64;

    let mut result: Vec<RealtimeRequestLog> = all_raw.into_iter().map(|(session_id, model, provider_id, created_at, input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens, latency_ms, first_token_latency, is_codex, request_id)| {
        // 映射结果会随本地会话日志与 TTL 缓存变化，不能作为请求的稳定身份。
        let source_session_id = session_id.clone();
        let session_id = if is_codex {
            codex_ts_mapping.get(&created_at).cloned().unwrap_or(session_id)
        } else {
            session_id
        };
        // 展示与算费用归一化模型名：路由前缀名（group/glm-5.3-flashx 等）
        // 折叠为 canonical id，与 ByModel 口径一致；未定价名保留原始名。
        let model = pricing.resolve_model_id(&model).unwrap_or(model);
        let db_type = provider_to_db.get(&provider_id).cloned().unwrap_or_else(|| provider_id.clone());
        let context_size = pricing_context_width(&db_type, &provider_id, input_tokens, cache_read_tokens);
        let (input_cost, output_cost, cache_read_cost, cache_creation_cost) =
            if let Some(p) = pricing.get_pricing_at_with_context(&model, created_at, context_size, tz_offset) {
                (
                    input_tokens as f64 * p.input_cost_per_million / 1_000_000.0,
                    output_tokens as f64 * p.output_cost_per_million / 1_000_000.0,
                    cache_read_tokens as f64 * p.cache_read_cost_per_million / 1_000_000.0,
                    cache_creation_tokens as f64 * p.cache_creation_cost_per_million / 1_000_000.0,
                )
            } else {
                (0.0, 0.0, 0.0, 0.0)
            };
        let context_tier_threshold = pricing.get_matched_tier_threshold(&model, created_at, context_size);
        RealtimeRequestLog {
            session_id, source_session_id, request_id, model, provider_id, db_type, created_at,
            input_tokens, output_tokens, cache_read_tokens, cache_creation_tokens,
            latency_ms,
            time_to_first_token: if first_token_latency > 0 { Some(first_token_latency) } else { None },
            input_cost, output_cost, cache_read_cost, cache_creation_cost,
            total_cost: input_cost + output_cost + cache_read_cost + cache_creation_cost,
            context_tier_threshold,
        }
    }).collect();

    // 各数据源经 channel 并发混流,到达顺序无序;全局按时间倒序并截断到最近
    // SESSION_TOP_N 条,保证「最近 500 条」语义,同时让轮询游标 data[0]/fresh[0]
    // 取到全局最新记录(见 useRealtimePolling)。
    result.sort_by(|a, b| b.created_at.cmp(&a.created_at));
    result.truncate(SESSION_TOP_N as usize);

    // absorbed 是本轮被端侧吸收的网关行 request_id：这些行不在 logs 里（保留的
    // 是端侧行），但可能已在早前轮次被前端显示（两源扫描轮错峰导致的残留），
    // 前端按 requestId 定位移除；已被截断挤出的行找不到即跳过，无需过滤。
    Ok(RealtimeLogsPage { logs: result, absorbed })
}

/// 展示层模型归并（口径参考 dsh-token-usage 的 attachCosts byModel fold）：
/// 模型名先按定价表规范化为 canonical id（含 `provider/` 路由前缀兜底），
/// 同名的行合并求和；解析不出的行保留原始名。仅作用于模型维度的展示聚合
/// ——落库与会话明细保留原始名，与跨源去重「落库不动」的约定一致。
/// 实时列表同样归一化展示（见 query_realtime_logs）。
fn fold_model_breakdown(
    mut rows: Vec<ModelBreakdown>,
    pricing: &crate::services::pricing_engine::PricingEngine,
) -> Vec<ModelBreakdown> {
    let mut folded: Vec<ModelBreakdown> = Vec::with_capacity(rows.len());
    let mut index: HashMap<String, usize> = HashMap::new();
    for mut row in rows.drain(..) {
        if let Some(canonical) = pricing.resolve_model_id(&row.model) {
            row.model = canonical;
        }
        let slot = match index.get(&row.model) {
            Some(&i) => &mut folded[i],
            None => {
                index.insert(row.model.clone(), folded.len());
                folded.push(row);
                continue;
            }
        };
        slot.requests += row.requests;
        slot.input_tokens += row.input_tokens;
        slot.output_tokens += row.output_tokens;
        slot.cache_read += row.cache_read;
        slot.cache_creation += row.cache_creation;
    }
    folded.sort_by(|a, b| {
        let total_a = a.input_tokens + a.output_tokens + a.cache_read + a.cache_creation;
        let total_b = b.input_tokens + b.output_tokens + b.cache_read + b.cache_creation;
        total_b.cmp(&total_a).then(a.model.cmp(&b.model))
    });
    folded
}

/// 趋势行（按天/按小时）的模型归并：规范化后按 (day, model) 折叠，
/// 平均耗时按请求数加权合并。
fn fold_trend_rows(
    mut rows: Vec<DailyTrendRow>,
    pricing: &crate::services::pricing_engine::PricingEngine,
) -> Vec<DailyTrendRow> {
    let mut folded: Vec<DailyTrendRow> = Vec::with_capacity(rows.len());
    let mut index: HashMap<(String, String), usize> = HashMap::new();
    for mut row in rows.drain(..) {
        if let Some(canonical) = pricing.resolve_model_id(&row.model) {
            row.model = canonical;
        }
        let key = (row.day.clone(), row.model.clone());
        let slot = match index.get(&key) {
            Some(&i) => &mut folded[i],
            None => {
                index.insert(key, folded.len());
                folded.push(row);
                continue;
            }
        };
        let total_requests = slot.requests + row.requests;
        slot.avg_latency = if total_requests > 0 {
            (slot.avg_latency * slot.requests as f64 + row.avg_latency * row.requests as f64)
                / total_requests as f64
        } else {
            0.0
        };
        slot.requests = total_requests;
        slot.input_tokens += row.input_tokens;
        slot.output_tokens += row.output_tokens;
        slot.cache_read += row.cache_read;
        slot.cache_creation += row.cache_creation;
    }
    folded.sort_by(|a, b| a.day.cmp(&b.day).then(a.model.cmp(&b.model)));
    folded
}

/// 共享的预计算查询核心逻辑，不依赖 Tauri State，可被 HTTP 服务复用。
/// 使用中心去重管道：一次获取所有去重记录，在内存中聚合。
pub fn compute_precompute(
    sources: &[SourceEntry],
    pricing: &crate::services::pricing_engine::PricingEngine,
    params: &FilterParams,
) -> Result<PrecomputeQueryResult, String> {
    let tz_offset = params.tz_offset.unwrap_or(0);
    let thresholds = pricing.get_all_tier_thresholds();

    // 中心去重管道：一次获取所有去重记录
    let records = fetch_deduped_records(sources, params)?;

    // 内存聚合
    let summary = aggregate_summary(&records);
    let provider_names = collect_provider_names(sources);
    let provider_breakdown = aggregate_provider_breakdown(&records, &provider_names);
    let combined = aggregate_combined_records(&records, tz_offset);
    let tier_buckets = aggregate_model_context_tier_buckets(&records, tz_offset, &thresholds, Some(pricing));

    log::debug!("[QUERY] summary.requests={}, providers={}, combined_rows={}, tier_buckets={}",
        summary.total_requests, provider_breakdown.len(), combined.len(), tier_buckets.len());

    // 别名解析
    let combined = {
        let mut resolved = combined;
        for row in &mut resolved {
            if let Some(canonical) = pricing.resolve_model_id(&row.model) {
                row.model = canonical;
            }
        }
        resolved
    };
    let tier_buckets = {
        let mut resolved = tier_buckets;
        for bucket in &mut resolved {
            if let Some(canonical) = pricing.resolve_model_id(&bucket.model) {
                bucket.model = canonical;
            }
        }
        resolved
    };
    let agg = aggregate_combined_breakdown(&combined);

    let mut precomputed = precompute_costs(&agg.daily_trend, &agg.provider_model_tokens, pricing, tz_offset);

    let (tier_costs, ctx_model_costs, ctx_model_breakdown, ctx_day_cost_map) = build_context_tier_and_model_costs(&tier_buckets, pricing, tz_offset);
    precomputed.model_context_tier_costs = tier_costs;

    let mut compare_buckets_map: HashMap<String, Vec<CompareBucket>> = HashMap::new();
    for bucket in &tier_buckets {
        let actual_tier = pricing
            .get_matched_tier_threshold(&bucket.model, bucket.representative_epoch, bucket.context_tier.max(0))
            .unwrap_or(0);
        let cb = CompareBucket {
            threshold: actual_tier,
            representative_epoch: bucket.representative_epoch,
            input_tokens: bucket.input_tokens,
            output_tokens: bucket.output_tokens,
            cache_read: bucket.cache_read,
            cache_creation: bucket.cache_creation,
            slot_key: bucket.slot_key,
        };
        compare_buckets_map
            .entry(bucket.model.clone())
            .or_default()
            .push(cb);
    }
    precomputed.model_compare_buckets = compare_buckets_map;

    if !ctx_model_costs.is_empty() {
        precomputed.model_costs = ctx_model_costs;
        precomputed.model_cost_breakdown = ctx_model_breakdown;
        precomputed.day_cost_map = ctx_day_cost_map;

        precomputed.provider_costs.clear();
        let mut model_total_tokens: HashMap<String, i64> = HashMap::new();
        for pmt in &agg.provider_model_tokens {
            let total = pmt.input_tokens + pmt.output_tokens + pmt.cache_read + pmt.cache_creation;
            *model_total_tokens.entry(pmt.model.clone()).or_insert(0) += total;
        }
        for pmt in &agg.provider_model_tokens {
            let model_cost = precomputed.model_costs.get(&pmt.model).copied().unwrap_or(0.0);
            if model_cost <= 0.0 { continue; }
            let pmt_tokens = pmt.input_tokens + pmt.output_tokens + pmt.cache_read + pmt.cache_creation;
            let total_tokens = model_total_tokens.get(&pmt.model).copied().unwrap_or(0);
            if total_tokens <= 0 || pmt_tokens <= 0 { continue; }
            *precomputed.provider_costs.entry(pmt.provider_id.clone()).or_insert(0.0) +=
                model_cost * (pmt_tokens as f64 / total_tokens as f64);
        }
    }

    // providerCosts 归并到数据源粒度（db_type），与 providerBreakdown 的卡片 key 对齐：
    // OpenCode 等动态 provider 的 provider_id 与 db_type 取值不一致时，
    // 避免 ByProvider 按数据源名查 providerCosts 失败回退 0。
    merge_provider_costs_to_db_type(&records, &mut precomputed.provider_costs);

    Ok(PrecomputeQueryResult {
        summary,
        model_breakdown: agg.model_breakdown,
        provider_breakdown,
        precomputed,
    })
}

#[tauri::command]
pub fn query_precompute(params: FilterParams, state: State<AppState>) -> Result<PrecomputeQueryResult, String> {
    log::debug!("[QUERY] query_precompute: params={:?}", params);

    crate::commands::cursor::sync_and_reload_if_needed(&state)?;
    let sources = state.data_sources.read().map_err(|e| e.to_string())?;
    require_sources!(sources);
    let pricing = state.pricing_engine.read().map_err(|e| e.to_string())?;

    compute_precompute(&sources, &pricing, &params)
}


#[cfg(test)]
mod fold_tests {
    use super::*;
    use crate::services::app_db::AppDbService;
    use crate::services::cloud_pricing;
    use crate::services::pricing_engine::PricingEngine;

    /// 定价表：modelId `glm-5.3` 带正则别名；`glm-5.3-flash` 独立定价
    fn test_engine() -> PricingEngine {
        let table = cloud_pricing::parse_cloud_pricing(r#"{
            "version": 1, "updatedAt": 1, "currency": "RMB", "models": [
                { "modelId": "glm-5.3", "inputCostPerMillion": 1, "outputCostPerMillion": 1,
                  "cacheReadCostPerMillion": 0, "cacheCreationCostPerMillion": 0,
                  "aliasPatterns": ["^glm-5\\.3-(low|high)$"] },
                { "modelId": "glm-5.3-flash", "inputCostPerMillion": 2, "outputCostPerMillion": 2,
                  "cacheReadCostPerMillion": 0, "cacheCreationCostPerMillion": 0 }
            ]
        }"#).unwrap();
        let db = AppDbService::new_in_memory().unwrap();
        db.save_cloud_pricing(&table).unwrap();
        let mut engine = PricingEngine::new();
        engine.refresh(&db).unwrap();
        engine
    }

    fn breakdown(model: &str, requests: i64, input: i64) -> ModelBreakdown {
        ModelBreakdown {
            model: model.into(),
            requests,
            input_tokens: input,
            output_tokens: 0,
            cache_read: 0,
            cache_creation: 0,
        }
    }

    #[test]
    fn by_model_rows_fold_onto_canonical_names() {
        let pricing = test_engine();
        let rows = vec![
            breakdown("auto/GLM-5.3", 10, 1000),
            breakdown("glm-5.3", 5, 500),
            breakdown("glm-5.3-flash", 3, 300),
            breakdown("zcode/GLM-5.3-Flash", 2, 200),
            breakdown("GLM-5.3-Flash-Trial", 1, 100),
        ];
        let folded = fold_model_breakdown(rows, &pricing);
        // 别名行折叠进 canonical；未定价的 Trial 保留原名单列
        assert_eq!(folded.len(), 3);
        assert_eq!(folded[0].model, "glm-5.3");
        assert_eq!(folded[0].requests, 15);
        assert_eq!(folded[0].input_tokens, 1500);
        assert_eq!(folded[1].model, "glm-5.3-flash");
        assert_eq!(folded[1].requests, 5);
        assert_eq!(folded[2].model, "GLM-5.3-Flash-Trial");
        assert_eq!(folded[2].requests, 1);
    }

    #[test]
    fn trend_rows_fold_by_day_and_model_with_weighted_latency() {
        let pricing = test_engine();
        let row = |day: &str, model: &str, requests: i64, latency: f64| DailyTrendRow {
            day: day.into(),
            model: model.into(),
            requests,
            input_tokens: requests * 10,
            output_tokens: 0,
            cache_read: 0,
            cache_creation: 0,
            avg_latency: latency,
        };
        let rows = vec![
            row("2026-10-24", "auto/glm-5.3", 3, 10.0),
            row("2026-10-24", "glm-5.3", 1, 20.0),
            row("2026-10-23", "glm-5.3", 2, 5.0),
        ];
        let folded = fold_trend_rows(rows, &pricing);
        assert_eq!(folded.len(), 2);
        // 同日同 canonical 折叠，耗时按请求数加权：(10×3 + 20×1) / 4
        assert_eq!(folded[0].day, "2026-10-23");
        assert_eq!(folded[0].requests, 2);
        assert_eq!(folded[1].day, "2026-10-24");
        assert_eq!(folded[1].model, "glm-5.3");
        assert_eq!(folded[1].requests, 4);
        assert!((folded[1].avg_latency - 12.5).abs() < 1e-9);
    }
}
