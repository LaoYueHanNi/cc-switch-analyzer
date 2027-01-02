import { invoke } from '@tauri-apps/api/core'
import { getVersion } from '@tauri-apps/api/app'
import { open } from '@tauri-apps/plugin-dialog'
import { listen } from '@tauri-apps/api/event'
import { check } from '@tauri-apps/plugin-updater'
import type { PlatformAdapter, DbResult, SourceInfo, RefreshResult, FilterParams, CcsSessionFilter, PricingOverrideData, TimePricingRuleData, UpdateTimePricingRuleData, SessionQueryParams, SessionListParams, SessionGroupsResponse, SessionListResponse, SessionExpandedDetail, UpdateInfo, CursorSyncResult, CursorStatusInfo, CursorCsvPreviewPage, CursorOverrideAction, HookBackupResult, HookMergeResult, DefaultPaths, DshScanResult, DshSettings, MagpieSettings, TmServiceStatus, MenubarStatus, BackgroundModeStatus } from './types'
import type { SummaryData, ModelBreakdown, ProviderBreakdown, RealtimeBucket, RealtimeRequestLog, DailyTrendRow } from '@/types/database'
import type { PrecomputeQueryResult } from '@/types/common'
import type { PricingData, PricingFamily } from '@/types/pricing'

interface TauriFilterParams {
  fromEpoch?: number
  toEpoch?: number
  tzOffset: number
  providerId?: string
  modelId?: string
  ccsFilterSessionApps?: string[]
}

function localDateToEpoch(d: Date): number {
  return Math.floor(new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime() / 1000)
}

function localDateToEpochEndExclusive(d: Date): number {
  return Math.floor(new Date(d.getFullYear(), d.getMonth(), d.getDate() + 1).getTime() / 1000)
}

function toTauriParams(params: FilterParams): TauriFilterParams {
  return {
    fromEpoch: params.fromDate ? localDateToEpoch(params.fromDate) : undefined,
    toEpoch: params.toDate ? localDateToEpochEndExclusive(params.toDate) : undefined,
    tzOffset: -(new Date().getTimezoneOffset() / 60),
    providerId: params.providerId || undefined,
    modelId: params.modelId || undefined,
    ccsFilterSessionApps: params.ccsFilterSessionApps?.length ? params.ccsFilterSessionApps : undefined
  }
}

interface TauriSessionQueryParams {
  fromEpoch?: number
  toEpoch?: number
  tzOffset: number
  clientTypes?: string[]
  search?: string
  sortBy?: string
  ccsFilterSessionApps?: string[]
}

function toTauriSessionQueryParams(params: SessionQueryParams): TauriSessionQueryParams {
  return {
    fromEpoch: params.fromDate ? localDateToEpoch(params.fromDate) : undefined,
    toEpoch: params.toDate ? localDateToEpochEndExclusive(params.toDate) : undefined,
    tzOffset: -(new Date().getTimezoneOffset() / 60),
    clientTypes: params.clientTypes?.length ? params.clientTypes : undefined,
    search: params.search?.trim() ? params.search.trim() : undefined,
    sortBy: params.sortBy || undefined,
    ccsFilterSessionApps: params.ccsFilterSessionApps?.length ? params.ccsFilterSessionApps : undefined
  }
}

export const platformAdapter: PlatformAdapter = {
  async autoLoadDatabase(): Promise<SourceInfo[]> {
    return invoke<SourceInfo[]>('auto_load_database')
  },
  async addDatabase(filePath: string, dbType?: string): Promise<SourceInfo[]> {
    return invoke<SourceInfo[]>('add_database', { filePath, dbType })
  },
  async getCcsAutoDiscover(): Promise<boolean> {
    return invoke<boolean>('get_ccs_auto_discover')
  },
  async setCcsAutoDiscover(enabled: boolean): Promise<void> {
    return invoke<void>('set_ccs_auto_discover', { enabled })
  },
  async getCcsSessionFilter(): Promise<CcsSessionFilter> {
    return invoke<CcsSessionFilter>('get_ccs_session_filter')
  },
  async setCcsSessionFilter(enabled: boolean, apps: string[]): Promise<CcsSessionFilter> {
    return invoke<CcsSessionFilter>('set_ccs_session_filter', { enabled, apps })
  },
  async removeDatabase(sourceId: string): Promise<SourceInfo[]> {
    return invoke<SourceInfo[]>('remove_database', { sourceId })
  },
  async toggleDatabase(sourceId: string): Promise<SourceInfo[]> {
    return invoke<SourceInfo[]>('toggle_database', { sourceId })
  },
  async listDatabases(): Promise<SourceInfo[]> {
    return invoke<SourceInfo[]>('list_databases')
  },
  async pickDatabaseFile(defaultPath?: string): Promise<string | null> {
    const selected = await open({
      title: '选择数据库文件',
      filters: [{ name: 'SQLite 数据库', extensions: ['db', 'sqlite', 'sqlite3'] }],
      multiple: false,
      defaultPath
    })
    if (!selected) return null
    return typeof selected === 'string' ? selected : (selected as any).path
  },
  async refreshDatabase(): Promise<RefreshResult> {
    return invoke<RefreshResult>('refresh_database')
  },
  async scanDshNow(): Promise<DshScanResult> {
    return invoke<DshScanResult>('scan_dsh_now')
  },
  async scanMinimaxNow(): Promise<DshScanResult> {
    return invoke<DshScanResult>('scan_minimax_now')
  },
  async scanKimiNow(): Promise<DshScanResult> {
    return invoke<DshScanResult>('scan_kimi_now')
  },
  async scanPiNow(): Promise<DshScanResult> {
    return invoke<DshScanResult>('scan_pi_now')
  },
  async scanMagpieNow(): Promise<DshScanResult> {
    return invoke<DshScanResult>('scan_magpie_now')
  },
  async scanAntigravityNow(): Promise<DshScanResult> {
    return invoke<DshScanResult>('scan_antigravity_now')
  },
  async scanPromaNow(): Promise<DshScanResult> {
    return invoke<DshScanResult>('scan_proma_now')
  },
  async getDshSettings(): Promise<DshSettings> {
    return invoke<DshSettings>('dsh_settings')
  },
  async setDshPluginMode(usePlugin: boolean): Promise<DshSettings> {
    return invoke<DshSettings>('set_dsh_plugin_mode', { usePlugin })
  },
  async setDshPluginDataDir(dir: string | null): Promise<DshSettings> {
    return invoke<DshSettings>('set_dsh_plugin_data_dir', { dir })
  },
  async getMagpieSettings(): Promise<MagpieSettings> {
    return invoke<MagpieSettings>('magpie_settings')
  },
  async setMagpieDataDir(dir: string | null): Promise<MagpieSettings> {
    return invoke<MagpieSettings>('set_magpie_data_dir', { dir })
  },
  async openPluginRepo(): Promise<void> {
    return invoke<void>('open_plugin_repo')
  },
  async getFilterOptions() {
    return invoke<{ providers: { id: string; name: string }[]; models: string[]; dateRange: { min: number; max: number } }>('get_filter_options')
  },
  // 查询 — 日期转字符串给 Rust
  async querySummary(params: FilterParams): Promise<SummaryData> {
    return invoke<SummaryData>('query_summary', { params: toTauriParams(params) })
  },
  async queryByModel(params: FilterParams): Promise<ModelBreakdown[]> {
    return invoke<ModelBreakdown[]>('query_by_model', { params: toTauriParams(params) })
  },
  async queryByProvider(params: FilterParams): Promise<ProviderBreakdown[]> {
    return invoke<ProviderBreakdown[]>('query_by_provider', { params: toTauriParams(params) })
  },
  async queryPrecompute(params: FilterParams): Promise<PrecomputeQueryResult> {
    return invoke<PrecomputeQueryResult>('query_precompute', { params: toTauriParams(params) })
  },
  async queryHourlyTrend(params: FilterParams): Promise<DailyTrendRow[]> {
    return invoke<DailyTrendRow[]>('query_hourly_trend', { params: toTauriParams(params) })
  },
  async queryRealtime(): Promise<RealtimeBucket[]> {
    return invoke<RealtimeBucket[]>('query_realtime')
  },
  async queryRealtimeLogs(since?: number): Promise<RealtimeLogsPage> {
    return invoke<RealtimeLogsPage>('query_realtime_logs', { since: since ?? null })
  },
  // 定价
  async getAllPricing(): Promise<PricingData[]> {
    return invoke<PricingData[]>('get_all_pricing')
  },
  async getPricingFamilies(): Promise<PricingFamily[]> {
    return invoke<PricingFamily[]>('get_pricing_families')
  },
  async setPricingOverride(data: PricingOverrideData): Promise<void> {
    return invoke<void>('set_pricing_override', {
      modelId: data.modelId, input: data.input, output: data.output,
      cacheRead: data.cacheRead, cacheCreation: data.cacheCreation,
      dailySlots: data.dailySlots || null
    })
  },
  async removePricingOverride(modelId: string): Promise<void> {
    return invoke<void>('remove_pricing_override', { modelId })
  },
  async addTimePricingRule(data: TimePricingRuleData): Promise<void> {
    return invoke<void>('add_time_pricing_rule', {
      modelId: data.modelId, startTime: data.startTime, endTime: data.endTime,
      input: data.input, output: data.output, cacheRead: data.cacheRead,
      cacheCreation: data.cacheCreation, label: data.label,
      dailySlots: data.dailySlots || []
    })
  },
  async updateTimePricingRule(data: UpdateTimePricingRuleData): Promise<void> {
    return invoke<void>('update_time_pricing_rule', {
      id: data.id, startTime: data.startTime, endTime: data.endTime,
      input: data.input, output: data.output, cacheRead: data.cacheRead,
      cacheCreation: data.cacheCreation, label: data.label,
      dailySlots: data.dailySlots || []
    })
  },
  async deleteTimePricingRule(data: { id: number }): Promise<void> {
    return invoke<void>('delete_time_pricing_rule', {
      id: data.id
    })
  },
  async refreshPricing(): Promise<void> {
    return invoke<void>('refresh_pricing')
  },
  async saveOverrideContextTier(data: { modelId: string; threshold: number; input: number; output: number; cacheRead: number; cacheCreation: number; dailySlots?: unknown[] }): Promise<void> {
    return invoke<void>('save_override_context_tier', {
      modelId: data.modelId, threshold: data.threshold, input: data.input, output: data.output,
      cacheRead: data.cacheRead, cacheCreation: data.cacheCreation,
      dailySlots: data.dailySlots || []
    })
  },
  async deleteOverrideContextTier(data: { modelId: string; threshold: number }): Promise<void> {
    return invoke<void>('delete_override_context_tier', {
      modelId: data.modelId, threshold: data.threshold
    })
  },
  async saveTimeRuleContextTier(data: { modelId: string; startTime: number; endTime: number; threshold: number; input: number; output: number; cacheRead: number; cacheCreation: number; dailySlots?: unknown[] }): Promise<void> {
    return invoke<void>('save_time_rule_context_tier', {
      modelId: data.modelId, startTime: data.startTime, endTime: data.endTime,
      threshold: data.threshold, input: data.input, output: data.output,
      cacheRead: data.cacheRead, cacheCreation: data.cacheCreation,
      dailySlots: data.dailySlots || []
    })
  },
  async updateTimeRuleContextTier(data: { id: number; input: number; output: number; cacheRead: number; cacheCreation: number; dailySlots?: unknown[] }): Promise<void> {
    return invoke<void>('update_time_rule_context_tier', {
      id: data.id, input: data.input, output: data.output,
      cacheRead: data.cacheRead, cacheCreation: data.cacheCreation,
      dailySlots: data.dailySlots || []
    })
  },
  async deleteTimeRuleContextTier(id: number): Promise<void> {
    return invoke<void>('delete_time_rule_context_tier', { id })
  },
  async fetchCloudPricing(): Promise<void> {
    return invoke<void>('fetch_cloud_pricing')
  },
  async addUserAlias(modelId: string, alias: string): Promise<void> {
    return invoke<void>('add_user_alias', { modelId, alias })
  },
  async removeUserAlias(modelId: string, alias: string): Promise<void> {
    return invoke<void>('remove_user_alias', { modelId, alias })
  },
  // 会话分析与终端恢复
  async querySessionGroups(params: SessionQueryParams): Promise<SessionGroupsResponse> {
    return invoke<SessionGroupsResponse>('query_session_groups', {
      params: toTauriSessionQueryParams(params)
    })
  },
  async querySessionList(params: SessionListParams): Promise<SessionListResponse> {
    return invoke<SessionListResponse>('query_session_list', {
      params: {
        ...toTauriSessionQueryParams(params),
        groupKey: params.groupKey || undefined,
        page: params.page ?? 1,
        pageSize: params.pageSize ?? 50
      }
    })
  },
  async querySessionDetail(params: SessionQueryParams, sessionId: string): Promise<SessionExpandedDetail> {
    return invoke<SessionExpandedDetail>('query_session_detail', {
      params: toTauriSessionQueryParams(params),
      sessionId
    })
  },
  async openClaudeTerminal(projectDir: string): Promise<void> {
    return invoke<void>('open_claude_terminal', { projectDir })
  },
  async openOpenCodeTerminal(projectDir: string): Promise<void> {
    return invoke<void>('open_opencode_terminal', { projectDir })
  },
  async resumeClaudeSession(sessionId: string, projectDir?: string): Promise<void> {
    return invoke<void>('resume_claude_session', { sessionId, projectDir: projectDir || null })
  },
  async getCcswitchProviders(dbPath: string): Promise<{ id: string; name: string; hasEnv: boolean }[]> {
    return invoke<{ id: string; name: string; hasEnv: boolean }[]>('get_ccswitch_providers', { dbPath })
  },
  async openClaudeTerminalWithProvider(projectDir: string, providerId: string, dbPath: string): Promise<void> {
    return invoke<void>('open_claude_terminal_with_provider', { projectDir, providerId, dbPath })
  },
  async resumeClaudeSessionWithProvider(sessionId: string, providerId: string, dbPath: string, projectDir?: string): Promise<void> {
    return invoke<void>('resume_claude_session_with_provider', { sessionId, projectDir: projectDir || null, providerId, dbPath })
  },
  async resumeOpenCodeSession(sessionId: string, projectDir?: string): Promise<void> {
    return invoke<void>('resume_opencode_session', { sessionId, projectDir: projectDir || null })
  },
  async openCodexTerminal(projectDir: string): Promise<void> {
    return invoke<void>('open_codex_terminal', { projectDir })
  },
  async resumeCodexSession(sessionId: string, projectDir?: string): Promise<void> {
    return invoke<void>('resume_codex_session', { sessionId, projectDir: projectDir || null })
  },
  async openGrokTerminal(projectDir: string): Promise<void> {
    return invoke<void>('open_grok_terminal', { projectDir })
  },
  async resumeGrokSession(sessionId: string, projectDir?: string): Promise<void> {
    return invoke<void>('resume_grok_session', { sessionId, projectDir: projectDir || null })
  },
  // Cursor 数据源
  async cursorLogin(sessionToken: string): Promise<SourceInfo[]> {
    return invoke<SourceInfo[]>('cursor_login', { sessionToken })
  },
  async cursorSync(): Promise<CursorSyncResult> {
    return invoke('cursor_sync')
  },
  async cursorStatus(): Promise<CursorStatusInfo> {
    return invoke('cursor_status')
  },
  async cursorPreviewCsv(
    page = 1,
    pageSize = 50,
    filteredOnly = false,
    model: string | null = null,
    cachePath: string | null = null,
    userId: string | null = null,
  ): Promise<CursorCsvPreviewPage> {
    return invoke('cursor_preview_csv', { page, pageSize, filteredOnly, model, cachePath, userId })
  },
  async cursorSetAttributionOverride(
    rowKey: string,
    action: CursorOverrideAction,
    createdAt: number,
    model: string,
    cachePath: string | null = null,
    userId: string | null = null,
  ): Promise<CursorStatusInfo> {
    return invoke('cursor_set_attribution_override', {
      rowKey,
      action,
      createdAt,
      model,
      cachePath,
      userId,
    })
  },
  async cursorClearAttributionOverride(
    rowKey: string,
    cachePath: string | null = null,
    userId: string | null = null,
  ): Promise<CursorStatusInfo> {
    return invoke('cursor_clear_attribution_override', { rowKey, cachePath, userId })
  },
  async cursorToggleAttribution(
    enabled: boolean,
    cachePath: string | null = null,
    userId: string | null = null,
  ): Promise<CursorStatusInfo> {
    return invoke('cursor_toggle_attribution', { enabled, cachePath, userId })
  },
  async cursorSetHookWriting(enabled: boolean): Promise<CursorStatusInfo> {
    return invoke('cursor_set_hook_writing', { enabled })
  },
  async cursorSetAttributionFilterStart(epoch: number): Promise<CursorStatusInfo> {
    return invoke('cursor_set_attribution_filter_start', { epoch })
  },
  async cursorSetSyncLookback(lookback: string): Promise<CursorStatusInfo> {
    return invoke('cursor_set_sync_lookback', { lookback })
  },
  async cursorSetHookBackupPeriod(period: string): Promise<CursorStatusInfo> {
    return invoke('cursor_set_hook_backup_period', { period })
  },
  async cursorBackupHooksNow(): Promise<HookBackupResult> {
    return invoke('cursor_backup_hooks_now')
  },
  async cursorMergeHooksNow(): Promise<HookMergeResult> {
    return invoke('cursor_merge_hooks_now')
  },
  async cursorLogout(clearCache = false): Promise<SourceInfo[]> {
    return invoke<SourceInfo[]>('cursor_logout', { clearCache })
  },
  // 应用信息 / 系统交互
  async getAppVersion(): Promise<string> {
    return getVersion()
  },
  async pickDirectory(title: string): Promise<string | null> {
    const selected = await open({ directory: true, multiple: false, title })
    return typeof selected === 'string' ? selected : null
  },
  async onCheckUpdateRequested(callback: () => void): Promise<() => void> {
    return listen('check-update', () => callback())
  },
  // 默认路径 / TrafficMonitor 插件
  async getDefaultPaths(): Promise<DefaultPaths> {
    return invoke<DefaultPaths>('get_default_paths')
  },
  async getHttpServiceStatus(): Promise<TmServiceStatus> {
    return invoke<TmServiceStatus>('get_http_service_status')
  },
  async toggleHttpService(enabled: boolean): Promise<TmServiceStatus> {
    return invoke<TmServiceStatus>('toggle_http_service', { enabled })
  },
  async downloadTrafficMonitorPlugin(arch: 'x86' | 'x64'): Promise<string> {
    return invoke<string>('download_traffic_monitor_plugin', { arch })
  },
  // macOS 菜单栏显示
  async getMenubarStatus(): Promise<MenubarStatus> {
    return invoke<MenubarStatus>('get_menubar_status')
  },
  async toggleMenubarDisplay(enabled: boolean): Promise<MenubarStatus> {
    return invoke<MenubarStatus>('toggle_menubar_display', { enabled })
  },
  // 后台常驻模式
  async getBackgroundMode(): Promise<BackgroundModeStatus> {
    return invoke<BackgroundModeStatus>('get_background_mode')
  },
  async setBackgroundMode(enabled: boolean): Promise<BackgroundModeStatus> {
    return invoke<BackgroundModeStatus>('set_background_mode', { enabled })
  },
  async toggleHeadlessMode(): Promise<boolean> {
    return invoke<boolean>('toggle_headless_mode')
  },
  async consumePendingUpdate(): Promise<boolean> {
    return invoke<boolean>('consume_pending_update')
  },
  async checkForUpdate(proxy?: string): Promise<UpdateInfo | null> {
    const opts = proxy ? { proxy } : undefined
    const update = await check(opts)
    if (!update) return null
    const currentVersion = update.currentVersion || await getVersion()
    return {
      version: update.version,
      currentVersion,
      date: update.date ?? undefined,
      body: update.body ?? undefined,
    }
  },
  async downloadAndInstall(onProgress?: (downloaded: number) => void, proxy?: string): Promise<void> {
    const opts = proxy ? { proxy } : undefined
    const update = await check(opts)
    if (!update) throw new Error('没有可用的更新')
    console.log('[updater] downloading version', update.version)
    // 安装覆盖前优雅关闭后台 Daemon，防止旧版 Daemon 驻留内存
    await invoke('shutdown_daemon').catch(() => {})
    let downloaded = 0
    await update.downloadAndInstall((event) => {
      switch (event.event) {
        case 'Started':
          console.log('[updater] download started, contentLength:', event.data.contentLength)
          break
        case 'Progress':
          downloaded += event.data.chunkLength
          onProgress?.(downloaded)
          break
        case 'Finished':
          console.log('[updater] download finished, total:', downloaded)
          break
      }
    })
    console.log('[updater] install complete')
    await invoke('restart_after_update')
  }
}
