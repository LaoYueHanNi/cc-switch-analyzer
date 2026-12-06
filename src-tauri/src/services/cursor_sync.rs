use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

use chrono::{DateTime, FixedOffset, TimeZone, Utc};
use serde::{Deserialize, Serialize};

use crate::services::cursor_csv::parse_date_to_epoch_secs;
use crate::services::cursor_local_hook::{read_setting_raw, write_setting_raw};
use crate::utils;

const CURSOR_HTTP_TIMEOUT: Duration = Duration::from_secs(8);
/// 自动同步缓存有效期：24 小时内不重复请求 Cursor API（手动同步不受限）
pub const CURSOR_AUTO_SYNC_FRESHNESS: Duration = Duration::from_secs(24 * 60 * 60);

/// 自动同步后台调度状态：防并发重入 + 失败指数退避（60s→120s→240s→480s→600s）
#[derive(Debug, Default)]
struct AutoSyncState {
    in_flight: bool,
    failures: u32,
    next_retry_at: Option<Instant>,
}

static AUTO_SYNC_STATE: Mutex<AutoSyncState> = Mutex::new(AutoSyncState {
    in_flight: false,
    failures: 0,
    next_retry_at: None,
});

/// 第 n 次连续失败后的等待秒数（n 从 1 起）：60s, 120s, 240s, 480s, 封顶 600s
fn auto_sync_backoff_secs(failures: u32) -> u64 {
    let shift = failures.saturating_sub(1).min(4);
    (60u64 << shift).min(600)
}

fn try_begin_background_auto_sync_at(
    state: &Mutex<AutoSyncState>,
    now: Instant,
    logged_in: bool,
    fresh: bool,
) -> bool {
    if !logged_in || fresh {
        return false;
    }
    let Ok(mut guard) = state.lock() else {
        return false;
    };
    if guard.in_flight {
        return false;
    }
    if guard.next_retry_at.is_some_and(|t| now < t) {
        return false;
    }
    guard.in_flight = true;
    true
}

fn finish_background_auto_sync_at(state: &Mutex<AutoSyncState>, now: Instant, synced: bool) {
    let Ok(mut guard) = state.lock() else {
        return;
    };
    guard.in_flight = false;
    if synced {
        guard.failures = 0;
        guard.next_retry_at = None;
    } else {
        guard.failures = guard.failures.saturating_add(1);
        let delay = auto_sync_backoff_secs(guard.failures);
        guard.next_retry_at = Some(now + Duration::from_secs(delay));
    }
}

fn reset_auto_sync_backoff_in(state: &Mutex<AutoSyncState>) {
    if let Ok(mut guard) = state.lock() {
        guard.failures = 0;
        guard.next_retry_at = None;
    }
}

/// 检查是否允许在后台启动一次 Cursor 自动同步；命中则标记 `in_flight = true`。
pub fn try_begin_background_auto_sync() -> bool {
    try_begin_background_auto_sync_at(
        &AUTO_SYNC_STATE,
        Instant::now(),
        is_logged_in(),
        cache_is_fresh(),
    )
}

/// 后台自动同步结束时更新状态：成功清零退避，失败累加连续失败次数并进入指数退避。
pub fn finish_background_auto_sync(synced: bool) {
    finish_background_auto_sync_at(&AUTO_SYNC_STATE, Instant::now(), synced);
}

/// 手动登录、手动同步成功或登出后重置自动同步退避窗口。
pub fn reset_auto_sync_backoff() {
    reset_auto_sync_backoff_in(&AUTO_SYNC_STATE);
}

const USAGE_CSV_BASE: &str = "https://cursor.com/api/dashboard/export-usage-events-csv";
const BILLING_ITEMS_ENDPOINT: &str = "https://cursor.com/api/dashboard/v2/query-billing-items";
const USAGE_SUMMARY_ENDPOINT: &str = "https://cursor.com/api/usage-summary";
const BILLING_PAGE_SIZE: usize = 100;
const BILLING_MAX_PAGES: usize = 200;
const USAGE_CSV_HEADER: &str = "Date,Cloud Agent ID,Automation ID,Kind,Model,Max Mode,Input (w/ Cache Write),Input (w/o Cache Write),Cache Read,Output Tokens,Total Tokens,Cost";
pub const SYNC_LOOKBACK_SETTING_KEY: &str = "cursor_sync_lookback";

/// Cursor CSV 同步时间范围档位。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncLookback {
    Days(u32),
    All,
}

impl SyncLookback {
    pub fn as_str(self) -> &'static str {
        match self {
            SyncLookback::Days(1) => "1d",
            SyncLookback::Days(7) => "7d",
            SyncLookback::Days(30) => "30d",
            SyncLookback::All => "all",
            SyncLookback::Days(_) => "7d",
        }
    }

    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_lowercase().as_str() {
            "1d" | "1" => SyncLookback::Days(1),
            "30d" | "30" => SyncLookback::Days(30),
            "all" => SyncLookback::All,
            "7d" | "7" => SyncLookback::Days(7),
            _ => SyncLookback::Days(7),
        }
    }
}

pub fn get_sync_lookback() -> SyncLookback {
    read_setting_raw(SYNC_LOOKBACK_SETTING_KEY)
        .map(|v| SyncLookback::parse(&v))
        .unwrap_or(SyncLookback::Days(7))
}

pub fn set_sync_lookback(lookback: &str) -> Result<SyncLookback, String> {
    let parsed = SyncLookback::parse(lookback);
    write_setting_raw(SYNC_LOOKBACK_SETTING_KEY, parsed.as_str())?;
    Ok(parsed)
}

fn beijing_tz() -> FixedOffset {
    FixedOffset::east_opt(8 * 3600).expect("UTC+8")
}

/// 按北京日历日计算拉取窗口。
/// 返回 `(start_ms, end_ms, start_epoch_secs)`；`All` 返回 `None`。
pub fn lookback_window_ms(
    lookback: SyncLookback,
    now_utc: DateTime<Utc>,
) -> Option<(i64, i64, i64)> {
    let days = match lookback {
        SyncLookback::All => return None,
        SyncLookback::Days(n) => n.max(1),
    };
    let bj = now_utc.with_timezone(&beijing_tz());
    let today = bj.date_naive();
    let start_date = today - chrono::Duration::days((days as i64) - 1);
    let start_naive = start_date
        .and_hms_milli_opt(0, 0, 0, 0)
        .expect("valid start midnight");
    let end_naive = today
        .and_hms_milli_opt(23, 59, 59, 999)
        .expect("valid end of day");
    let start_bj = beijing_tz()
        .from_local_datetime(&start_naive)
        .single()
        .expect("beijing start");
    let end_bj = beijing_tz()
        .from_local_datetime(&end_naive)
        .single()
        .expect("beijing end");
    Some((
        start_bj.timestamp_millis(),
        end_bj.timestamp_millis(),
        start_bj.timestamp(),
    ))
}

fn build_usage_csv_url(lookback: SyncLookback) -> (String, Option<i64>) {
    match lookback_window_ms(lookback, Utc::now()) {
        None => (format!("{}?strategy=tokens", USAGE_CSV_BASE), None),
        Some((start_ms, end_ms, start_epoch)) => (
            format!(
                "{}?startDate={}&endDate={}&strategy=tokens",
                USAGE_CSV_BASE, start_ms, end_ms
            ),
            Some(start_epoch),
        ),
    }
}

/// 将本次拉取的 CSV 与本地缓存合并：保留 `created_at < start_epoch` 的旧行，窗口内用新数据。
pub fn merge_usage_csv(existing: Option<&str>, fetched: &str, start_epoch: i64) -> String {
    let fetched = fetched.trim_start_matches('\u{feff}');
    let mut fetched_lines = fetched.lines();
    let Some(new_header) = fetched_lines.next() else {
        return fetched.to_string();
    };
    let new_rows: Vec<&str> = fetched_lines.filter(|l| !l.trim().is_empty()).collect();

    let mut kept_old: Vec<String> = Vec::new();
    if let Some(old) = existing {
        let old = old.trim_start_matches('\u{feff}');
        let mut old_lines = old.lines();
        let Some(old_header) = old_lines.next() else {
            return format!("{}\n{}", new_header, new_rows.join("\n"));
        };
        if !old_header.contains("Date") {
            return format!("{}\n{}", new_header, new_rows.join("\n"));
        }
        for line in old_lines {
            if line.trim().is_empty() {
                continue;
            }
            let date_field = line.split(',').next().unwrap_or("").trim().trim_matches('"');
            let ts = parse_date_to_epoch_secs(date_field);
            if ts > 0 && ts < start_epoch {
                kept_old.push(line.to_string());
            }
        }
    }

    let mut out = String::with_capacity(fetched.len() + kept_old.iter().map(|s| s.len() + 1).sum::<usize>());
    out.push_str(new_header);
    out.push('\n');
    for line in &kept_old {
        out.push_str(line);
        out.push('\n');
    }
    for (i, line) in new_rows.iter().enumerate() {
        out.push_str(line);
        if i + 1 < new_rows.len() || !kept_old.is_empty() {
            // always newline between rows; final newline ok
        }
        out.push('\n');
    }
    // trim trailing newline for consistency with typical CSV? keep trailing newline
    if out.ends_with('\n') && !new_rows.is_empty() {
        // fine
    }
    out
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CursorCredentials {
    #[serde(rename = "sessionToken")]
    pub session_token: String,
    #[serde(rename = "userId", skip_serializing_if = "Option::is_none")]
    pub user_id: Option<String>,
    #[serde(rename = "createdAt")]
    pub created_at: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncCursorResult {
    pub synced: bool,
    pub rows: usize,
    pub error: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ValidateSessionResult {
    pub valid: bool,
    pub membership_type: Option<String>,
    pub error: Option<String>,
}

fn build_http_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(CURSOR_HTTP_TIMEOUT))
        .max_redirects(5)
        .build()
        .into()
}

fn build_billing_http_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(20)))
        .max_redirects(5)
        .build()
        .into()
}

fn extract_user_id_from_session_token(token: &str) -> Option<String> {
    let token = token.trim();
    let user_id = if token.contains("%3A%3A") {
        token.split("%3A%3A").next()?
    } else if token.contains("::") {
        token.split("::").next()?
    } else {
        return None;
    };
    let user_id = user_id.trim();
    if user_id.is_empty() {
        None
    } else {
        Some(user_id.to_string())
    }
}

/// 解析凭证对应的账号目录键：优先 userId，否则 token 哈希
pub fn account_dir_key_from_creds(creds: &CursorCredentials) -> String {
    if let Some(ref uid) = creds.user_id {
        if !uid.trim().is_empty() {
            return uid.clone();
        }
    }
    utils::token_fallback_dir_id(&creds.session_token)
}

/// 当前登录账号的缓存目录；未登录返回 Err
pub fn active_cursor_cache_dir() -> Result<std::path::PathBuf, String> {
    let creds = load_credentials().ok_or_else(|| "未登录 Cursor".to_string())?;
    let key = account_dir_key_from_creds(&creds);
    utils::get_cursor_account_cache_dir(&key)
}

pub fn try_active_cursor_cache_dir() -> Option<std::path::PathBuf> {
    active_cursor_cache_dir().ok()
}

pub fn active_usage_csv_path() -> Result<std::path::PathBuf, String> {
    Ok(active_cursor_cache_dir()?.join("usage.csv"))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CursorAccountMeta {
    pub user_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_synced_at: Option<i64>,
}

pub fn write_account_meta(cache_dir: &Path, user_id: &str, last_synced_at: Option<i64>) -> Result<(), String> {
    let path = cache_dir.join("account.json");
    let existing = fs::read_to_string(&path)
        .ok()
        .and_then(|c| serde_json::from_str::<CursorAccountMeta>(&c).ok());
    let meta = CursorAccountMeta {
        user_id: user_id.to_string(),
        created_at: existing
            .as_ref()
            .and_then(|m| m.created_at.clone())
            .or_else(|| Some(chrono::Utc::now().to_rfc3339())),
        last_synced_at: last_synced_at.or_else(|| existing.and_then(|m| m.last_synced_at)),
    };
    let json = serde_json::to_string_pretty(&meta).map_err(|e| format!("序列化 account.json 失败: {}", e))?;
    atomic_write_file(&path, &json)
}

pub fn read_account_meta(cache_dir: &Path) -> Option<CursorAccountMeta> {
    let content = fs::read_to_string(cache_dir.join("account.json")).ok()?;
    serde_json::from_str(&content).ok()
}

fn atomic_write_file(path: &Path, contents: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建目录失败: {}", e))?;
    }
    let temp_path = path.with_extension("tmp");
    {
        let mut file = fs::File::create(&temp_path)
            .map_err(|e| format!("创建临时文件失败: {}", e))?;
        file.write_all(contents.as_bytes())
            .map_err(|e| format!("写入临时文件失败: {}", e))?;
    }
    if let Err(err) = fs::rename(&temp_path, path) {
        if path.exists() {
            fs::copy(&temp_path, path).map_err(|copy_err| {
                let _ = fs::remove_file(&temp_path);
                format!("持久化文件失败: rename={}, copy={}", err, copy_err)
            })?;
            let _ = fs::remove_file(&temp_path);
        } else {
            let _ = fs::remove_file(&temp_path);
            return Err(format!("持久化文件失败: {}", err));
        }
    }
    Ok(())
}

pub fn load_credentials() -> Option<CursorCredentials> {
    let path = utils::get_cursor_credentials_path().ok()?;
    let content = fs::read_to_string(&path).ok()?;
    serde_json::from_str(&content).ok()
}

pub fn save_credentials(session_token: &str) -> Result<CursorCredentials, String> {
    let token = session_token.trim();
    if token.is_empty() {
        return Err("Session Token 不能为空".to_string());
    }
    let creds = CursorCredentials {
        session_token: token.to_string(),
        user_id: extract_user_id_from_session_token(token),
        created_at: chrono::Utc::now().to_rfc3339(),
    };
    let path = utils::get_cursor_credentials_path()?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("创建配置目录失败: {}", e))?;
    }
    let json = serde_json::to_string_pretty(&creds)
        .map_err(|e| format!("序列化凭证失败: {}", e))?;
    atomic_write_file(&path, &json)?;

    // 登录时把遗留扁平缓存迁入本账号目录
    let key = account_dir_key_from_creds(&creds);
    let _ = utils::migrate_legacy_cursor_cache(Some(&key));
    Ok(creds)
}

pub fn clear_credentials() -> Result<(), String> {
    let path = utils::get_cursor_credentials_path()?;
    if path.exists() {
        fs::remove_file(&path).map_err(|e| format!("删除凭证失败: {}", e))?;
    }
    Ok(())
}

pub fn is_logged_in() -> bool {
    load_credentials().is_some()
}

fn mask_token(token: &str) -> String {
    let t = token.trim();
    if t.len() <= 16 {
        return "***".to_string();
    }
    format!("{}...{}(len={})", &t[..8], &t[t.len().saturating_sub(6)..], t.len())
}

pub fn validate_cursor_session(session_token: &str) -> ValidateSessionResult {
    let agent = build_http_agent();
    log::info!(
        "[CURSOR] validate session GET {} token={}",
        USAGE_SUMMARY_ENDPOINT,
        mask_token(session_token)
    );

    let response = match agent
        .get(USAGE_SUMMARY_ENDPOINT)
        .header("Cookie", &format!("WorkosCursorSessionToken={}", session_token.trim()))
        .header("Referer", "https://www.cursor.com/settings")
        .header("Accept", "*/*")
        .call()
    {
        Ok(resp) => {
            log::info!(
                "[CURSOR] validate session OK status={}",
                resp.status()
            );
            resp
        }
        Err(ureq::Error::StatusCode(code)) => {
            log::warn!("[CURSOR] validate session HTTP {}", code);
            if code == 401 || code == 403 {
                return ValidateSessionResult {
                    valid: false,
                    membership_type: None,
                    error: Some("Session Token 已过期或无效".to_string()),
                };
            }
            return ValidateSessionResult {
                valid: false,
                membership_type: None,
                error: Some(format!("Cursor API 返回状态 {}", code)),
            };
        }
        Err(e) => {
            log::warn!("[CURSOR] validate session request failed: {}", e);
            return ValidateSessionResult {
                valid: false,
                membership_type: None,
                error: Some(format!("请求失败: {}", e)),
            };
        }
    };

    let body = match response.into_body().read_to_string() {
        Ok(body) => body,
        Err(e) => {
            log::warn!("[CURSOR] validate session read body failed: {}", e);
            return ValidateSessionResult {
                valid: false,
                membership_type: None,
                error: Some(format!("读取响应失败: {}", e)),
            };
        }
    };
    log::info!("[CURSOR] validate session body_len={}", body.len());

    let data: serde_json::Value = match serde_json::from_str(&body) {
        Ok(data) => data,
        Err(e) => {
            log::warn!(
                "[CURSOR] validate session JSON parse failed: {} body_prefix={:?}",
                e,
                body.chars().take(120).collect::<String>()
            );
            return ValidateSessionResult {
                valid: false,
                membership_type: None,
                error: Some(format!("解析响应失败: {}", e)),
            };
        }
    };

    let has_billing_start = data
        .get("billingCycleStart")
        .and_then(|v| v.as_str())
        .is_some();
    let has_billing_end = data
        .get("billingCycleEnd")
        .and_then(|v| v.as_str())
        .is_some();

    if has_billing_start && has_billing_end {
        let membership = data
            .get("membershipType")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());
        log::info!(
            "[CURSOR] validate session valid=true membership={:?}",
            membership
        );
        ValidateSessionResult {
            valid: true,
            membership_type: membership,
            error: None,
        }
    } else {
        log::warn!(
            "[CURSOR] validate session invalid body keys={:?}",
            data.as_object().map(|o| o.keys().collect::<Vec<_>>())
        );
        ValidateSessionResult {
            valid: false,
            membership_type: None,
            error: Some("Cursor API 响应格式无效".to_string()),
        }
    }
}

fn percent_encode_query(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            _ => out.push_str(&format!("%{:02X}", byte)),
        }
    }
    out
}

fn iso_millis(dt: DateTime<Utc>) -> String {
    dt.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

fn billing_query_bounds(
    lookback: SyncLookback,
    now: DateTime<Utc>,
) -> (DateTime<Utc>, DateTime<Utc>, Option<i64>) {
    match lookback_window_ms(lookback, now) {
        Some((start_ms, end_ms, start_epoch)) => {
            let start = Utc
                .timestamp_millis_opt(start_ms)
                .single()
                .unwrap_or(now);
            let end = Utc
                .timestamp_millis_opt(end_ms.saturating_add(1))
                .single()
                .unwrap_or(now);
            (start, end, Some(start_epoch))
        }
        None => {
            let start = Utc.with_ymd_and_hms(2023, 1, 1, 0, 0, 0).unwrap();
            let end = now + chrono::Duration::days(1);
            (start, end, None)
        }
    }
}

/// Cursor 账单接口的 endTime 是开区间，并拒绝跨度超过 31 天的查询。
/// 每段是半开区间 [start, end)，跨度最多 30 天；交界时刻只属于下一段。
const BILLING_MAX_SPAN_MS: i64 = 30 * 24 * 60 * 60 * 1000;

fn split_billing_span(start: DateTime<Utc>, end: DateTime<Utc>) -> Vec<(DateTime<Utc>, DateTime<Utc>)> {
    if end <= start {
        return vec![(start, end)];
    }
    let mut windows = Vec::new();
    let mut cursor_ms = start.timestamp_millis();
    let end_ms = end.timestamp_millis();
    while cursor_ms < end_ms {
        let next_ms = cursor_ms.saturating_add(BILLING_MAX_SPAN_MS).min(end_ms);
        if next_ms <= cursor_ms {
            break;
        }
        let window_start = Utc.timestamp_millis_opt(cursor_ms).single().unwrap_or(start);
        let window_end = if next_ms == end_ms {
            end
        } else {
            Utc.timestamp_millis_opt(next_ms).single().unwrap_or(end)
        };
        windows.push((window_start, window_end));
        cursor_ms = next_ms;
    }
    windows
}

fn billing_query_windows(
    lookback: SyncLookback,
    now: DateTime<Utc>,
) -> (Vec<(String, String)>, Option<i64>) {
    let (start, end, epoch) = billing_query_bounds(lookback, now);
    let windows = split_billing_span(start, end)
        .into_iter()
        .map(|(start, end)| (iso_millis(start), iso_millis(end)))
        .collect();
    (windows, epoch)
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BillingItemsResponse {
    #[serde(default)]
    data: Vec<BillingItem>,
    #[serde(default)]
    pagination: Option<BillingPagination>,
    #[serde(default)]
    availability: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BillingPagination {
    #[serde(default)]
    has_more: bool,
    #[serde(default)]
    next_cursor: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BillingItem {
    event_time: String,
    #[serde(default)]
    product: Option<String>,
    #[serde(default)]
    charge_category: Option<String>,
    #[serde(default)]
    usage_type: Option<String>,
    #[serde(default)]
    usage: Option<serde_json::Map<String, serde_json::Value>>,
    #[serde(default)]
    display_extras: Option<BillingDisplayExtras>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct BillingDisplayExtras {
    #[serde(default)]
    model: Option<String>,
}

fn normalize_meter_key(key: &str) -> String {
    key.trim()
        .chars()
        .map(|c| match c {
            ' ' | '_' => '-',
            other => other.to_ascii_lowercase(),
        })
        .collect()
}

fn json_i64(value: &serde_json::Value) -> i64 {
    match value {
        serde_json::Value::String(text) => text.trim().parse::<i64>().unwrap_or(0),
        serde_json::Value::Number(number) => number
            .as_i64()
            .or_else(|| number.as_f64().map(|value| value as i64))
            .unwrap_or(0),
        _ => 0,
    }
}

fn meter_value(usage: &serde_json::Map<String, serde_json::Value>, name: &str) -> i64 {
    usage
        .iter()
        .find(|(key, _)| normalize_meter_key(key) == name)
        .map(|(_, value)| json_i64(value))
        .unwrap_or(0)
}

fn csv_field(value: &str) -> String {
    if value.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value.to_string()
    }
}

fn kind_and_cost(usage_type: Option<&str>) -> (&'static str, &'static str) {
    match usage_type.unwrap_or("").trim().to_ascii_lowercase().as_str() {
        "on_demand" | "on-demand" => ("On-Demand", "On-Demand"),
        "free" => ("Free", "Included"),
        "credits" => ("Credits", "Included"),
        _ => ("Included", "Included"),
    }
}

fn billing_item_to_csv_row(item: &BillingItem) -> Option<String> {
    if item
        .charge_category
        .as_deref()
        .is_some_and(|category| !category.eq_ignore_ascii_case("usage"))
    {
        return None;
    }
    if parse_date_to_epoch_secs(&item.event_time) == 0 {
        return None;
    }
    let model = item
        .display_extras
        .as_ref()
        .and_then(|extras| extras.model.as_deref())
        .map(str::trim)
        .filter(|model| !model.is_empty())
        .map(str::to_string)
        .or_else(|| {
            item.product
                .as_deref()
                .map(str::trim)
                .filter(|product| !product.is_empty())
                .map(str::to_string)
        })?;
    let prompt = item
        .usage
        .as_ref()
        .map(|usage| meter_value(usage, "prompt-text-tokens"))
        .unwrap_or(0);
    let cache_read = item
        .usage
        .as_ref()
        .map(|usage| meter_value(usage, "cached-prompt-text-tokens"))
        .unwrap_or(0);
    let cache_write = item
        .usage
        .as_ref()
        .map(|usage| meter_value(usage, "cache-write-text-tokens"))
        .unwrap_or(0);
    let output = item
        .usage
        .as_ref()
        .map(|usage| meter_value(usage, "completion-text-tokens"))
        .unwrap_or(0);
    if prompt == 0 && cache_read == 0 && cache_write == 0 && output == 0 {
        return None;
    }
    let input_with_cache_write = prompt.saturating_add(cache_write);
    let total = input_with_cache_write
        .saturating_add(cache_read)
        .saturating_add(output);
    let (kind, cost) = kind_and_cost(item.usage_type.as_deref());
    Some(format!(
        "{},,,{},{},No,{},{},{},{},{},{}",
        csv_field(&item.event_time),
        csv_field(kind),
        csv_field(&model),
        input_with_cache_write,
        prompt,
        cache_read,
        output,
        total,
        csv_field(cost)
    ))
}

fn billing_items_to_csv(items: &[BillingItem]) -> String {
    let mut out = String::from(USAGE_CSV_HEADER);
    out.push('\n');
    for item in items {
        if let Some(row) = billing_item_to_csv_row(item) {
            out.push_str(&row);
            out.push('\n');
        }
    }
    out
}

fn cursor_status_error(code: u16, expired: &str) -> String {
    if code == 401 || code == 403 {
        expired.to_string()
    } else {
        format!("Cursor API 返回状态 {}", code)
    }
}

fn fetch_billing_window(
    agent: &ureq::Agent,
    session_token: &str,
    lookback: SyncLookback,
    window_index: usize,
    window_count: usize,
    start: &str,
    end: &str,
) -> Result<Vec<BillingItem>, String> {
    let mut items = Vec::new();
    let mut cursor: Option<String> = None;
    let mut pages = 0usize;
    loop {
        pages += 1;
        if pages > BILLING_MAX_PAGES {
            log::warn!(
                "[CURSOR] v2 billing items truncated at {} pages window={}/{}",
                BILLING_MAX_PAGES,
                window_index,
                window_count
            );
            break;
        }
        let mut url = format!(
            "{}?scope=user&startTime={}&endTime={}&pageSize={}",
            BILLING_ITEMS_ENDPOINT,
            percent_encode_query(start),
            percent_encode_query(end),
            BILLING_PAGE_SIZE
        );
        if let Some(current) = &cursor {
            url.push_str("&cursor=");
            url.push_str(&percent_encode_query(current));
        }
        log::info!(
            "[CURSOR] fetch billing items window={}/{} page={} lookback={} token={}",
            window_index,
            window_count,
            pages,
            lookback.as_str(),
            mask_token(session_token)
        );
        let response = agent
            .get(&url)
            .header(
                "Cookie",
                &format!("WorkosCursorSessionToken={}", session_token.trim()),
            )
            .header("Referer", "https://cursor.com/dashboard?tab=usage")
            .header("Origin", "https://cursor.com")
            .header("Accept", "application/json")
            .call()
            .map_err(|err| match err {
                ureq::Error::StatusCode(code) => {
                    let msg = cursor_status_error(code, "Cursor Session Token 已过期，请重新登录");
                    log::warn!("[CURSOR] billing items HTTP {}", code);
                    msg
                }
                other => format!("Cursor 账单接口请求失败: {}", other),
            })?;
        let body = response.into_body().read_to_string().map_err(|err| {
            format!("读取 Cursor 账单响应失败: {}", err)
        })?;
        let page: BillingItemsResponse = serde_json::from_str(&body).map_err(|err| {
            format!(
                "解析 Cursor 账单响应失败: {} body_prefix={:?}",
                err,
                body.chars().take(120).collect::<String>()
            )
        })?;
        if page.availability.as_deref().is_some_and(|availability| {
            !availability.eq_ignore_ascii_case("available") && page.data.is_empty()
        }) {
            return Err(format!(
                "Cursor 账单接口不可用: {}",
                page.availability.unwrap_or_default()
            ));
        }
        let next = page.pagination.as_ref().and_then(|pagination| {
            if pagination.has_more {
                pagination
                    .next_cursor
                    .as_ref()
                    .filter(|cursor| !cursor.is_empty())
                    .cloned()
            } else {
                None
            }
        });
        items.extend(page.data);
        match next {
            Some(next_cursor) if cursor.as_deref() != Some(next_cursor.as_str()) => {
                cursor = Some(next_cursor);
            }
            _ => break,
        }
    }
    Ok(items)
}

fn fetch_billing_items_csv(session_token: &str) -> Result<(String, Option<i64>), String> {
    let lookback = get_sync_lookback();
    let (windows, start_epoch) = billing_query_windows(lookback, Utc::now());
    let agent = build_billing_http_agent();
    let mut items = Vec::new();
    let window_count = windows.len();
    for (index, (start, end)) in windows.iter().enumerate() {
        items.extend(fetch_billing_window(
            &agent,
            session_token,
            lookback,
            index + 1,
            window_count,
            start,
            end,
        )?);
    }
    let csv = billing_items_to_csv(&items);
    log::info!(
        "[CURSOR] billing items windows={} raw={} rows={}",
        window_count,
        items.len(),
        count_cursor_csv_rows(&csv)
    );
    Ok((csv, start_epoch))
}

pub fn fetch_cursor_usage_csv(session_token: &str) -> Result<(String, Option<i64>), String> {
    match fetch_billing_items_csv(session_token) {
        Ok((csv, start_epoch)) if count_cursor_csv_rows(&csv) > 0 => {
            log::info!(
                "[CURSOR] using v2 billing items rows={}",
                count_cursor_csv_rows(&csv)
            );
            Ok((csv, start_epoch))
        }
        Ok((csv, start_epoch)) => {
            log::warn!("[CURSOR] v2 billing items empty, trying legacy CSV");
            match fetch_legacy_usage_csv(session_token) {
                Ok((legacy, legacy_start)) if count_cursor_csv_rows(&legacy) > 0 => {
                    log::info!(
                        "[CURSOR] legacy CSV fallback rows={}",
                        count_cursor_csv_rows(&legacy)
                    );
                    Ok((legacy, legacy_start))
                }
                Ok(_) => Ok((csv, start_epoch)),
                Err(err) => {
                    log::warn!("[CURSOR] legacy CSV fallback failed: {}", err);
                    Ok((csv, start_epoch))
                }
            }
        }
        Err(err) => {
            log::warn!(
                "[CURSOR] v2 billing items failed: {}; trying legacy CSV",
                err
            );
            fetch_legacy_usage_csv(session_token)
        }
    }
}

fn fetch_legacy_usage_csv(session_token: &str) -> Result<(String, Option<i64>), String> {
    let lookback = get_sync_lookback();
    let (url, start_epoch) = build_usage_csv_url(lookback);
    let agent = build_http_agent();
    let started = std::time::Instant::now();
    log::info!(
        "[CURSOR] fetch CSV GET {} lookback={} token={} timeout={}s",
        url,
        lookback.as_str(),
        mask_token(session_token),
        CURSOR_HTTP_TIMEOUT.as_secs()
    );
    let response = agent
        .get(&url)
        .header("Cookie", &format!("WorkosCursorSessionToken={}", session_token.trim()))
        .header("Referer", "https://www.cursor.com/settings")
        .header("Accept", "*/*")
        .call()
        .map_err(|e| {
            let msg = match &e {
                ureq::Error::StatusCode(code) if *code == 401 || *code == 403 => {
                    "Cursor Session Token 已过期，请重新登录".to_string()
                }
                other => format!("Cursor API 请求失败: {}", other),
            };
            log::warn!(
                "[CURSOR] fetch CSV failed after {:?}: {}",
                started.elapsed(),
                msg
            );
            msg
        })?;

    let status = response.status();
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    log::info!(
        "[CURSOR] fetch CSV response status={} content-type={} elapsed={:?}",
        status,
        content_type,
        started.elapsed()
    );

    let body = response
        .into_body()
        .read_to_string()
        .map_err(|e| {
            let msg = format!("读取 Cursor CSV 响应失败: {}", e);
            log::warn!("[CURSOR] {}", msg);
            msg
        })?;

    let rows = count_cursor_csv_rows(&body);
    log::info!(
        "[CURSOR] fetch CSV body_len={} rows={} prefix={:?}",
        body.len(),
        rows,
        body.chars().take(60).collect::<String>()
    );

    if !body.trim_start_matches('\u{feff}').starts_with("Date,") {
        log::warn!(
            "[CURSOR] fetch CSV non-CSV body prefix={:?}",
            body.chars().take(160).collect::<String>()
        );
        return Err("Cursor API 返回非 CSV 格式".to_string());
    }
    Ok((body, start_epoch))
}

pub fn count_cursor_csv_rows(csv_text: &str) -> usize {
    csv_text.lines().skip(1).filter(|l| !l.trim().is_empty()).count()
}

pub fn cache_is_fresh() -> bool {
    let Ok(path) = active_usage_csv_path() else {
        return false;
    };
    let Ok(meta) = fs::metadata(&path) else {
        return false;
    };
    let Ok(modified) = meta.modified() else {
        return false;
    };
    modified
        .elapsed()
        .map(|elapsed| elapsed < CURSOR_AUTO_SYNC_FRESHNESS)
        .unwrap_or(false)
}

pub fn cache_last_modified() -> Option<SystemTime> {
    let path = active_usage_csv_path().ok()?;
    fs::metadata(&path).ok()?.modified().ok()
}

/// 指定账号目录下 usage.csv 的修改时间
pub fn account_cache_last_modified(cache_dir: &Path) -> Option<SystemTime> {
    fs::metadata(cache_dir.join("usage.csv")).ok()?.modified().ok()
}

pub fn sync_cursor_cache() -> SyncCursorResult {
    let creds = match load_credentials() {
        Some(c) => c,
        None => {
            log::warn!("[CURSOR] sync aborted: no credentials");
            return SyncCursorResult {
                synced: false,
                rows: 0,
                error: Some("未登录 Cursor".to_string()),
            };
        }
    };
    let account_key = account_dir_key_from_creds(&creds);
    log::info!(
        "[CURSOR] sync start user_id={:?} account_key={} creds_created_at={} token={}",
        creds.user_id,
        account_key,
        creds.created_at,
        mask_token(&creds.session_token)
    );

    let _ = utils::migrate_legacy_cursor_cache(Some(&account_key));

    match fetch_cursor_usage_csv(&creds.session_token) {
        Ok((csv_text, start_epoch)) => {
            let cache_dir = match utils::get_cursor_account_cache_dir(&account_key) {
                Ok(dir) => dir,
                Err(e) => {
                    log::warn!("[CURSOR] sync get account cache dir failed: {}", e);
                    return SyncCursorResult {
                        synced: false,
                        rows: 0,
                        error: Some(e),
                    };
                }
            };
            if let Err(e) = fs::create_dir_all(&cache_dir) {
                let msg = format!("创建缓存目录失败: {}", e);
                log::warn!("[CURSOR] {}", msg);
                return SyncCursorResult {
                    synced: false,
                    rows: 0,
                    error: Some(msg),
                };
            }
            let file_path = cache_dir.join("usage.csv");
            // 只 merge 本账号目录内的已有 CSV，绝不跨账号
            let existing = fs::read_to_string(&file_path).ok();
            let merged = match start_epoch {
                Some(start) => {
                    let out = merge_usage_csv(existing.as_deref(), &csv_text, start);
                    log::info!(
                        "[CURSOR] merge lookback={} start_epoch={} fetched_rows={} merged_rows={}",
                        get_sync_lookback().as_str(),
                        start,
                        count_cursor_csv_rows(&csv_text),
                        count_cursor_csv_rows(&out)
                    );
                    out
                }
                None => {
                    log::info!(
                        "[CURSOR] full overwrite lookback=all fetched_rows={}",
                        count_cursor_csv_rows(&csv_text)
                    );
                    csv_text
                }
            };
            let row_count = count_cursor_csv_rows(&merged);
            if let Err(e) = atomic_write_file(&file_path, &merged) {
                log::warn!("[CURSOR] sync write cache failed: {}", e);
                return SyncCursorResult {
                    synced: false,
                    rows: 0,
                    error: Some(e),
                };
            }
            let now = utils::now_epoch_seconds();
            if let Err(e) = write_account_meta(&cache_dir, &account_key, Some(now)) {
                log::warn!("[CURSOR] write account.json failed: {}", e);
            }
            log::info!(
                "[CURSOR] sync OK rows={} path={}",
                row_count,
                file_path.display()
            );
            crate::services::cursor_hook_backup::maybe_backup_after_sync();
            SyncCursorResult {
                synced: true,
                rows: row_count,
                error: None,
            }
        }
        Err(e) => {
            log::warn!("[CURSOR] sync failed: {}", e);
            SyncCursorResult {
                synced: false,
                rows: 0,
                error: Some(e),
            }
        }
    }
}

/// 缓存过期时自动同步，返回是否执行了同步
#[allow(dead_code)]
pub fn maybe_auto_sync() -> Result<bool, String> {
    if !is_logged_in() {
        log::debug!("[CURSOR] auto-sync skip: not logged in");
        return Ok(false);
    }
    if cache_is_fresh() {
        let age = cache_last_modified()
            .and_then(|t| t.elapsed().ok())
            .map(|d| format!("{}s", d.as_secs()))
            .unwrap_or_else(|| "unknown".into());
        log::info!(
            "[CURSOR] auto-sync skip: cache fresh (age≈{}, ttl={}h)",
            age,
            CURSOR_AUTO_SYNC_FRESHNESS.as_secs() / 3600
        );
        return Ok(false);
    }
    log::info!("[CURSOR] auto-sync triggered: cache stale or missing");
    let result = sync_cursor_cache();
    if result.synced {
        Ok(true)
    } else if let Some(err) = result.error {
        log::warn!("[CURSOR] 自动同步失败: {}", err);
        Ok(false)
    } else {
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn lookback_parse_defaults() {
        assert_eq!(SyncLookback::parse("7d"), SyncLookback::Days(7));
        assert_eq!(SyncLookback::parse("1d"), SyncLookback::Days(1));
        assert_eq!(SyncLookback::parse("30d"), SyncLookback::Days(30));
        assert_eq!(SyncLookback::parse("all"), SyncLookback::All);
        assert_eq!(SyncLookback::parse("ALL"), SyncLookback::All);
        assert_eq!(SyncLookback::parse("bogus"), SyncLookback::Days(7));
    }

    #[test]
    fn beijing_7d_window_from_fixed_now() {
        // 北京 2026-07-14 15:00 = UTC 2026-07-14 07:00
        let now = Utc.with_ymd_and_hms(2026, 7, 14, 7, 0, 0).unwrap();
        let (start_ms, end_ms, start_epoch) =
            lookback_window_ms(SyncLookback::Days(7), now).unwrap();
        // start: 2026-07-08 00:00:00 +08 = 2026-07-07 16:00:00 UTC
        let expect_start = beijing_tz()
            .with_ymd_and_hms(2026, 7, 8, 0, 0, 0)
            .unwrap()
            .timestamp_millis();
        let expect_end = beijing_tz()
            .with_ymd_and_hms(2026, 7, 14, 23, 59, 59)
            .unwrap()
            .timestamp_millis()
            + 999; // 23:59:59.999
        assert_eq!(start_ms, expect_start);
        assert_eq!(end_ms, expect_end);
        assert_eq!(start_epoch, expect_start / 1000);
        assert!(lookback_window_ms(SyncLookback::All, now).is_none());
    }

    #[test]
    fn beijing_1d_is_today_only() {
        let now = Utc.with_ymd_and_hms(2026, 7, 14, 7, 0, 0).unwrap();
        let (start_ms, end_ms, _) = lookback_window_ms(SyncLookback::Days(1), now).unwrap();
        let expect_start = beijing_tz()
            .with_ymd_and_hms(2026, 7, 14, 0, 0, 0)
            .unwrap()
            .timestamp_millis();
        assert_eq!(start_ms, expect_start);
        assert!(end_ms > start_ms);
    }

    #[test]
    fn merge_keeps_rows_before_window() {
        let header = "Date,Cloud Agent ID,Automation ID,Kind,Model,Max Mode,Input (w/ Cache Write),Input (w/o Cache Write),Cache Read,Output Tokens,Total Tokens,Cost";
        let old_outside = "2026-07-01T01:00:00.000Z,,,,,,,0,10,0,5,15,Included";
        let old_inside = "2026-07-10T01:00:00.000Z,,,,,,,0,20,0,5,25,Included";
        let existing = format!("{}\n{}\n{}\n", header, old_outside, old_inside);
        let fetched = format!(
            "{}\n{}\n",
            header, "2026-07-12T02:00:00.000Z,,,,,,,0,30,0,5,35,Included"
        );
        // 2026-07-08 00:00 +08
        let start_epoch = beijing_tz()
            .with_ymd_and_hms(2026, 7, 8, 0, 0, 0)
            .unwrap()
            .timestamp();
        let merged = merge_usage_csv(Some(&existing), &fetched, start_epoch);
        assert!(merged.contains("2026-07-01T01:00:00.000Z"));
        assert!(!merged.contains("2026-07-10T01:00:00.000Z"));
        assert!(merged.contains("2026-07-12T02:00:00.000Z"));
        assert_eq!(count_cursor_csv_rows(&merged), 2);
    }

    #[test]
    fn merge_without_existing_uses_fetched() {
        let fetched = "Date,Model\n2026-07-12T02:00:00.000Z,composer-2.5\n";
        let merged = merge_usage_csv(None, fetched, 0);
        assert_eq!(merged.lines().next().unwrap(), "Date,Model");
        assert!(merged.contains("composer-2.5"));
    }

    #[test]
    fn account_dir_key_prefers_user_id() {
        let creds = CursorCredentials {
            session_token: "userX::secret".into(),
            user_id: Some("userX".into()),
            created_at: "t".into(),
        };
        assert_eq!(account_dir_key_from_creds(&creds), "userX");
    }

    #[test]
    fn account_dir_key_falls_back_to_token_hash() {
        let creds = CursorCredentials {
            session_token: "raw-token-without-separator".into(),
            user_id: None,
            created_at: "t".into(),
        };
        let key = account_dir_key_from_creds(&creds);
        assert_eq!(key.len(), 16);
        assert_eq!(key, utils::token_fallback_dir_id("raw-token-without-separator"));
    }

    #[test]
    fn write_account_meta_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        write_account_meta(dir.path(), "uid-1", Some(12345)).unwrap();
        let meta = read_account_meta(dir.path()).unwrap();
        assert_eq!(meta.user_id, "uid-1");
        assert_eq!(meta.last_synced_at, Some(12345));
    }

    #[test]
    fn auto_sync_backoff_grows_then_caps_at_600s() {
        assert_eq!(
            (1..=6).map(auto_sync_backoff_secs).collect::<Vec<_>>(),
            vec![60, 120, 240, 480, 600, 600]
        );
    }

    #[test]
    fn auto_sync_state_prevents_reentry_backs_off_and_resets() {
        let state = Mutex::new(AutoSyncState::default());
        let t0 = Instant::now();

        // 未登录或缓存未过期时不触发
        assert!(!try_begin_background_auto_sync_at(&state, t0, false, false));
        assert!(!try_begin_background_auto_sync_at(&state, t0, true, true));

        // 首次触发成功并阻止并发重入
        assert!(try_begin_background_auto_sync_at(&state, t0, true, false));
        assert!(!try_begin_background_auto_sync_at(&state, t0, true, false));

        // 失败后进入 60s 退避窗口
        finish_background_auto_sync_at(&state, t0, false);
        assert!(!try_begin_background_auto_sync_at(
            &state,
            t0 + Duration::from_secs(59),
            true,
            false
        ));

        // 到达 60s 后允许再次尝试，第 2 次失败进入 120s 退避
        let t1 = t0 + Duration::from_secs(60);
        assert!(try_begin_background_auto_sync_at(&state, t1, true, false));
        finish_background_auto_sync_at(&state, t1, false);
        assert!(!try_begin_background_auto_sync_at(
            &state,
            t1 + Duration::from_secs(119),
            true,
            false
        ));

        // 手动同步重置退避后立即放行，成功后归零
        reset_auto_sync_backoff_in(&state);
        let t2 = t1 + Duration::from_secs(10);
        assert!(try_begin_background_auto_sync_at(&state, t2, true, false));
        finish_background_auto_sync_at(&state, t2, true);
        assert_eq!(state.lock().unwrap().failures, 0);
        assert!(state.lock().unwrap().next_retry_at.is_none());
    }

    #[test]
    fn billing_items_map_kebab_and_spaced_meters_into_csv() {
        let json = r#"[
            {
                "eventTime": "2026-12-03T02:17:26.457Z",
                "product": "cursor",
                "chargeCategory": "usage",
                "usageType": "included",
                "usage": {
                    "cache-write-text-tokens": "12",
                    "cached-prompt-text-tokens": "87040",
                    "completion-text-tokens": "1040",
                    "prompt-text-tokens": "4680"
                },
                "displayExtras": {"model": "grok-4.7-medium"}
            },
            {
                "eventTime": "2026-12-03T02:44:45.561Z",
                "product": "grok-build",
                "chargeCategory": "usage",
                "usageType": "included",
                "usage": {
                    "Cached prompt text tokens": "1152",
                    "Completion text tokens": "435",
                    "Prompt text tokens": "68515"
                }
            },
            {
                "eventTime": "2026-12-03T02:00:00.000Z",
                "product": "cursor",
                "chargeCategory": "adjustment",
                "usageType": "included",
                "usage": {"prompt-text-tokens": "10", "completion-text-tokens": "10"},
                "displayExtras": {"model": "should-skip"}
            }
        ]"#;
        let items: Vec<BillingItem> = serde_json::from_str(json).unwrap();
        let csv = billing_items_to_csv(&items);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("usage.csv");
        std::fs::write(&path, &csv).unwrap();
        let records = crate::services::cursor_csv::parse_cursor_csv_file(&path, "userZ").unwrap();
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].model, "grok-4.7-medium");
        assert_eq!(records[0].input_tokens, 4680);
        assert_eq!(records[0].cache_creation, 12);
        assert_eq!(records[0].cache_read, 87040);
        assert_eq!(records[0].output_tokens, 1040);
        assert_eq!(records[1].model, "grok-build");
        assert_eq!(records[1].input_tokens, 68515);
        assert_eq!(records[1].cache_creation, 0);
        assert_eq!(records[1].cache_read, 1152);
        assert_eq!(records[1].output_tokens, 435);
        assert!(csv.contains("Included"));
        assert!(!csv.contains("should-skip"));
    }

    #[test]
    fn billing_query_encodes_cursor_and_all_window_has_no_merge_epoch() {
        assert_eq!(percent_encode_query("a+b/c="), "a%2Bb%2Fc%3D");
        let now = Utc.with_ymd_and_hms(2026, 12, 3, 2, 0, 0).unwrap();
        let (start, end, epoch) = billing_query_bounds(SyncLookback::All, now);
        assert!(epoch.is_none());
        assert_eq!(start, Utc.with_ymd_and_hms(2023, 1, 1, 0, 0, 0).unwrap());
        assert!(end > now);
        let windows = split_billing_span(start, end);
        assert!(windows.len() > 1);
        assert_eq!(windows[0].0, start);
        assert_eq!(windows.last().unwrap().1, end);
        for (index, (window_start, window_end)) in windows.iter().enumerate() {
            let span_ms = window_end.timestamp_millis() - window_start.timestamp_millis();
            assert!(span_ms > 0);
            assert!(span_ms <= BILLING_MAX_SPAN_MS);
            if index + 1 < windows.len() {
                assert_eq!(windows[index + 1].0, *window_end);
            }
        }
        let (day_start, day_end, day_epoch) = billing_query_bounds(SyncLookback::Days(30), now);
        assert!(day_epoch.is_some());
        assert_eq!(split_billing_span(day_start, day_end).len(), 1);
    }
}
