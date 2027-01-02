import type { SummaryData, ModelBreakdown, ProviderBreakdown, RealtimeBucket, RealtimeRequestLog, DailyTrendRow } from '@/types/database'
import type { PrecomputeQueryResult, SessionModelCostEntry } from '@/types/common'
import type { PricingData, PricingFamily } from '@/types/pricing'

export type SessionGranularity = 'real' | 'none'
export type ProjectKind = 'local_path' | 'workspace' | 'none'
export type SessionGroupKind = 'local_path' | 'workspace' | 'source' | 'unassigned'
export type SessionSortBy = 'last_active' | 'cost' | 'tokens' | 'requests'

export interface SessionQueryParams {
  fromDate: Date | null
  toDate: Date | null
  clientTypes?: string[]
  search?: string
  sortBy?: SessionSortBy
  ccsFilterSessionApps?: string[]
}

export interface SessionListParams extends SessionQueryParams {
  groupKey?: string | null
  page?: number
  pageSize?: number
}

export interface SessionOverviewStats {
  sessionCount: number
  groupCount: number
  totalCost: number
  totalTokens: number
  totalRequests: number
}

export interface SessionGroupCard {
  groupKey: string
  groupKind: SessionGroupKind
  displayName: string
  projectDir: string
  subtitle: string
  clientTypes: string[]
  sessionCount: number
  totalCost: number
  totalTokens: number
  totalRequests: number
  firstAt: number
  lastAt: number
  canOpenTerminal: boolean
}

export interface SessionGroupsResponse {
  summary: SessionOverviewStats
  availableClients: string[]
  groups: SessionGroupCard[]
}

export interface SessionSummaryItem {
  sessionId: string
  dbType: string
  clientType: string
  title: string
  projectDir: string
  projectKind: ProjectKind
  groupKey: string
  groupName: string
  requestCount: number
  totalTokens: number
  totalCost: number
  startTime: number
  endTime: number
  durationSec: number
  canResume: boolean
  subagentCount: number
}

export interface SessionListResponse {
  summary: SessionOverviewStats
  availableClients: string[]
  total: number
  page: number
  pageSize: number
  items: SessionSummaryItem[]
}

export interface SubagentSummary {
  sessionId: string
  agentName: string
  requestCount: number
  totalTokens: number
  totalCost: number
  startTime: number
  endTime: number
}

export interface SessionExpandedDetail {
  sessionId: string
  maxContextWidth: number
  cacheHitRate: number
  timestamps: number[]
  modelBreakdown: SessionModelCostEntry[]
  subagents: SubagentSummary[]
}

export interface DbResult {
  path: string
  recordCount: number
  dateRange: { min: number; max: number }
  providers: { id: string; name: string }[]
  models: string[]
}

export interface SourceCapabilities {
  sessionGranularity: SessionGranularity
  projectKind: ProjectKind
  fallbackGroupBySource: boolean
  incrementalScan: boolean
}

export interface SourceInfo {
  id: string
  path: string
  dbType: string
  recordCount: number
  enabled: boolean
  capabilities: SourceCapabilities
}

export interface RefreshResult {
  hasNew: boolean
  recordCount: number | null
}

export interface FilterParams {
  fromDate: Date | null
  toDate: Date | null
  providerId: string
  modelId: string
  /** CCS 会话日志同步写入记录过滤（app_type 列表，如 opencode/claude） */
  ccsFilterSessionApps?: string[]
}

/** CCS 会话日志同步记录过滤配置（与后端 CcsSessionFilter 对应） */
export interface CcsSessionFilter {
  enabled: boolean
  apps: string[]
}

export interface DailySlotData {
  label: string
  windows: Array<{ startMinute: number; endMinute: number }>
  daysOfWeek?: number[]
  inputCostPerMillion: number
  outputCostPerMillion: number
  cacheReadCostPerMillion: number
  cacheCreationCostPerMillion: number
}

export interface PricingOverrideData {
  modelId: string
  input: number
  output: number
  cacheRead: number
  cacheCreation: number
  dailySlots?: DailySlotData[]
}

export interface TimePricingRuleData {
  modelId: string
  startTime: number
  endTime: number
  input: number
  output: number
  cacheRead: number
  cacheCreation: number
  label: string
  dailySlots?: DailySlotData[]
}

export interface UpdateTimePricingRuleData {
  id: number
  startTime: number
  endTime: number
  input: number
  output: number
  cacheRead: number
  cacheCreation: number
  label: string
  dailySlots?: DailySlotData[]
}

export interface ContextTierData {
  modelId: string
  threshold: number
  input: number
  output: number
  cacheRead: number
  cacheCreation: number
  dailySlots?: DailySlotData[]
}

export interface TimeRuleContextTierData {
  modelId: string
  startTime: number
  endTime: number
  threshold: number
  input: number
  output: number
  cacheRead: number
  cacheCreation: number
  dailySlots?: DailySlotData[]
}

export interface DeleteTimePricingRuleData {
  id: number
}

export interface UpdateInfo {
  version: string
  currentVersion: string
  date?: string
  body?: string
}

export interface CursorSyncResult {
  synced: boolean
  rows: number
  error?: string
}

export interface TokenQuad {
  input: number
  output: number
  cacheRead: number
  cacheCreation: number
}

export interface AttributionTokenStats {
  csvTotal: TokenQuad
  filteredOut: TokenQuad
}

export type CursorFilterReason = 'model' | 'time' | 'none'
export type CursorOverrideAction = 'keep' | 'filter'

export interface CursorCsvPreviewRow {
  createdAt: number
  model: string
  input: number
  output: number
  cacheRead: number
  cacheCreation: number
  filtered: boolean
  reason: CursorFilterReason | null
  rowKey: string
  /** 手动改判；无记录时为 undefined/null */
  override?: CursorOverrideAction | null
  /** 所属 Cursor 账号 */
  userId?: string | null
  /** 账号缓存目录（改判路由） */
  cachePath?: string | null
}

export interface CursorCsvPreviewPage {
  items: CursorCsvPreviewRow[]
  total: number
  page: number
  pageSize: number
  /** 当前过滤条件下可选模型（未应用模型筛选前） */
  availableModels?: string[]
}

export interface CursorAccountInfo {
  userId: string
  path: string
  recordCount: number
  lastSync: number | null
  isSyncAccount: boolean
  enabled: boolean
  sourceId: string
  attributionStats?: AttributionTokenStats
  /** 该账号的精准归因生效开关（账号级配置优先，回落全局默认） */
  attributionEnabled?: boolean
}

export interface CursorStatusInfo {
  loggedIn: boolean
  /** 当前可同步账号 userId */
  userId?: string | null
  lastSync: number | null
  recordCount: number
  cachePath: string | null
  attributionEnabled?: boolean
  hookInstalled?: boolean
  localEventCount?: number
  attributionHint?: string
  attributionStats?: AttributionTokenStats
  /** 本机归因过滤起始时刻（Unix 秒，东八区语义） */
  attributionFilterStart?: number
  /** Cursor CSV 同步范围：1d | 7d | 30d | all */
  syncLookback?: string
  /** Hook 备份周期：off | daily */
  hookBackupPeriod?: string
  hookBackupCount?: number
  /** 最近备份时刻（Unix 秒，来自文件名） */
  hookLastBackupAt?: number | null
  hookAlert?: { level: 'error'; message: string } | null
  accounts?: CursorAccountInfo[]
}

export interface HookMergeResult {
  merged: boolean
  rowsBefore: number
  rowsAfter: number
  message: string
}

export interface HookBackupResult {
  backedUp: boolean
  path?: string | null
  skippedReason?: string | null
  message: string
  merge?: HookMergeResult | null
}

export interface DefaultPaths {
  ccSwitch: string | null
  opencode: string | null
  aiProxy: string | null
  cursor: string | null
  zCode: string | null
  proma: string | null
  dsh: string | null
  minimax: string | null
  antigravity: string | null
  kimi: string | null
  pi: string[]
  magpie: string | null
}

export interface DshScanResult {
  filesScanned: number
  imported: number
  skipped: number
  errors: number
  totalRecords: number
}

export interface DshSettings {
  /** 当前是否使用插件数据(关闭时走会话扫描) */
  usePlugin: boolean
  /** DSH 数据目录(~/.dsh,存在时) */
  dataDir: string | null
  /** 用户自定义的插件数据目录(未设置为 null) */
  customDataDir: string | null
  /** 插件数据目录(实际生效:自定义目录或计算默认路径,可能不存在) */
  pluginDataDir: string | null
  /** 插件是否已安装(插件数据目录存在) */
  pluginInstalled: boolean
  /** 插件 usage-*.jsonl 文件数 */
  usageFiles: number
  /** 已入库的 DSH 记录总数 */
  totalRecords: number
}

/** Magpie 数据源状态（只读 magpie 网关账本 usage.jsonl） */
export interface MagpieSettings {
  /** 实际生效的配置目录 */
  dataDir: string | null
  /** 用户自定义目录（未设置为 null） */
  customDataDir: string | null
  /** 实际生效的 usage.jsonl 路径（可能尚不存在） */
  usageFile: string | null
  /** usage.jsonl 是否存在 */
  usageFileExists: boolean
  /** 已入库的 Magpie 记录数 */
  totalRecords: number
}

export interface TmServiceStatus {
  supported: boolean
  enabled: boolean
  running: boolean
  port: number
}

export interface MenubarStatus {
  supported: boolean
  enabled: boolean
  running: boolean
}

/** 后台常驻模式状态 */
export interface BackgroundModeStatus {
  /** 当前是否处于后台模式（WebView 窗口已销毁，仅 Rust 进程存活） */
  active: boolean
  /** 关闭按钮是否配置为销毁窗口（false = 仅隐藏窗口） */
  destroyOnClose: boolean
}

export interface PlatformAdapter {
  // 数据库
  autoLoadDatabase(): Promise<SourceInfo[]>
  addDatabase(filePath: string, dbType?: string): Promise<SourceInfo[]>
  getCcsAutoDiscover(): Promise<boolean>
  setCcsAutoDiscover(enabled: boolean): Promise<void>
  getCcsSessionFilter(): Promise<CcsSessionFilter>
  setCcsSessionFilter(enabled: boolean, apps: string[]): Promise<CcsSessionFilter>
  removeDatabase(sourceId: string): Promise<SourceInfo[]>
  toggleDatabase(sourceId: string): Promise<SourceInfo[]>
  listDatabases(): Promise<SourceInfo[]>
  pickDatabaseFile(defaultPath?: string): Promise<string | null>
  refreshDatabase(): Promise<RefreshResult>
  scanDshNow(): Promise<DshScanResult>
  scanMinimaxNow(): Promise<DshScanResult>
  scanKimiNow(): Promise<DshScanResult>
  scanPiNow(): Promise<DshScanResult>
  scanMagpieNow(): Promise<DshScanResult>
  scanAntigravityNow(): Promise<DshScanResult>
  scanPromaNow(): Promise<DshScanResult>
  getDshSettings(): Promise<DshSettings>
  setDshPluginMode(usePlugin: boolean): Promise<DshSettings>
  setDshPluginDataDir(dir: string | null): Promise<DshSettings>
  getMagpieSettings(): Promise<MagpieSettings>
  setMagpieDataDir(dir: string | null): Promise<MagpieSettings>
  openPluginRepo(): Promise<void>
  getFilterOptions(): Promise<{ providers: { id: string; name: string }[]; models: string[]; dateRange: { min: number; max: number } }>
  // 查询
  querySummary(params: FilterParams): Promise<SummaryData>
  queryByModel(params: FilterParams): Promise<ModelBreakdown[]>
  queryByProvider(params: FilterParams): Promise<ProviderBreakdown[]>
  queryPrecompute(params: FilterParams): Promise<PrecomputeQueryResult>
  queryHourlyTrend(params: FilterParams): Promise<DailyTrendRow[]>
  queryRealtime(): Promise<RealtimeBucket[]>
  queryRealtimeLogs(since?: number): Promise<RealtimeLogsPage>
  // 定价
  getAllPricing(): Promise<PricingData[]>
  getPricingFamilies(): Promise<PricingFamily[]>
  setPricingOverride(data: PricingOverrideData): Promise<void>
  removePricingOverride(modelId: string): Promise<void>
  addTimePricingRule(data: TimePricingRuleData): Promise<void>
  updateTimePricingRule(data: UpdateTimePricingRuleData): Promise<void>
  deleteTimePricingRule(data: DeleteTimePricingRuleData): Promise<void>
  refreshPricing(): Promise<void>
  // 上下文定价档位
  saveOverrideContextTier(data: ContextTierData): Promise<void>
  deleteOverrideContextTier(data: { modelId: string; threshold: number }): Promise<void>
  saveTimeRuleContextTier(data: TimeRuleContextTierData): Promise<void>
  updateTimeRuleContextTier(data: { id: number; input: number; output: number; cacheRead: number; cacheCreation: number }): Promise<void>
  deleteTimeRuleContextTier(id: number): Promise<void>
  // 云端定价
  fetchCloudPricing(): Promise<void>
  // 用户别名
  addUserAlias(modelId: string, alias: string): Promise<void>
  removeUserAlias(modelId: string, alias: string): Promise<void>
  // 会话分析与终端恢复
  querySessionGroups(params: SessionQueryParams): Promise<SessionGroupsResponse>
  querySessionList(params: SessionListParams): Promise<SessionListResponse>
  querySessionDetail(params: SessionQueryParams, sessionId: string): Promise<SessionExpandedDetail>
  openClaudeTerminal(projectDir: string): Promise<void>
  openOpenCodeTerminal(projectDir: string): Promise<void>
  resumeClaudeSession(sessionId: string, projectDir?: string): Promise<void>
  getCcswitchProviders(dbPath: string): Promise<{ id: string; name: string; hasEnv: boolean }[]>
  openClaudeTerminalWithProvider(projectDir: string, providerId: string, dbPath: string): Promise<void>
  resumeClaudeSessionWithProvider(sessionId: string, providerId: string, dbPath: string, projectDir?: string): Promise<void>
  resumeOpenCodeSession(sessionId: string, projectDir?: string): Promise<void>
  openCodexTerminal(projectDir: string): Promise<void>
  resumeCodexSession(sessionId: string, projectDir?: string): Promise<void>
  openGrokTerminal(projectDir: string): Promise<void>
  resumeGrokSession(sessionId: string, projectDir?: string): Promise<void>
  // Cursor 数据源
  cursorLogin(sessionToken: string): Promise<SourceInfo[]>
  cursorSync(): Promise<CursorSyncResult>
  cursorStatus(): Promise<CursorStatusInfo>
  cursorPreviewCsv(
    page?: number,
    pageSize?: number,
    filteredOnly?: boolean,
    model?: string | null,
    cachePath?: string | null,
    userId?: string | null,
  ): Promise<CursorCsvPreviewPage>
  cursorSetAttributionOverride(
    rowKey: string,
    action: CursorOverrideAction,
    createdAt: number,
    model: string,
    cachePath?: string | null,
    userId?: string | null,
  ): Promise<CursorStatusInfo>
  cursorClearAttributionOverride(
    rowKey: string,
    cachePath?: string | null,
    userId?: string | null,
  ): Promise<CursorStatusInfo>
  cursorToggleAttribution(
    enabled: boolean,
    cachePath?: string | null,
    userId?: string | null,
  ): Promise<CursorStatusInfo>
  cursorSetAttributionFilterStart(epoch: number): Promise<CursorStatusInfo>
  cursorSetSyncLookback(lookback: string): Promise<CursorStatusInfo>
  cursorSetHookBackupPeriod(period: string): Promise<CursorStatusInfo>
  cursorBackupHooksNow(): Promise<HookBackupResult>
  cursorMergeHooksNow(): Promise<HookMergeResult>
  cursorLogout(clearCache?: boolean): Promise<SourceInfo[]>
  // 应用信息 / 系统交互
  getAppVersion(): Promise<string>
  pickDirectory(title: string): Promise<string | null>
  onCheckUpdateRequested(callback: () => void): Promise<() => void>
  // 默认路径 / TrafficMonitor 插件 / macOS 菜单栏显示
  getDefaultPaths(): Promise<DefaultPaths>
  getHttpServiceStatus(): Promise<TmServiceStatus>
  toggleHttpService(enabled: boolean): Promise<TmServiceStatus>
  downloadTrafficMonitorPlugin(arch: 'x86' | 'x64'): Promise<string>
  getMenubarStatus(): Promise<MenubarStatus>
  toggleMenubarDisplay(enabled: boolean): Promise<MenubarStatus>
  // 后台常驻模式
  getBackgroundMode(): Promise<BackgroundModeStatus>
  setBackgroundMode(enabled: boolean): Promise<BackgroundModeStatus>
  /** 立即切换：进入（销毁窗口）或退出（重建窗口），返回切换后是否在后台 */
  toggleHeadlessMode(): Promise<boolean>
  consumePendingUpdate(): Promise<boolean>
  // 更新
  checkForUpdate(proxy?: string): Promise<UpdateInfo | null>
  downloadAndInstall(onProgress?: (downloaded: number) => void, proxy?: string): Promise<void>
}
