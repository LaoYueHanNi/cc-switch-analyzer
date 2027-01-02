<template>
  <div class="session-analysis">
    <!-- 顶部独立控制条（不与主页 FilterBar 互相干扰） -->
    <div v-if="dbStore.hasDatabase" class="session-toolbar">
      <div class="toolbar-row">
        <!-- 视图切换 -->
        <div class="view-switch">
          <button
            class="seg-btn"
            :class="{ active: viewMode === 'groups' }"
            @click="switchViewMode('groups')"
          >按分组</button>
          <button
            class="seg-btn"
            :class="{ active: viewMode === 'list' }"
            @click="switchViewMode('list')"
          >全部会话</button>
        </div>

        <!-- 快捷时间窗（默认近 7 天） -->
        <div class="quick-dates">
          <button
            v-for="btn in quickDateButtons"
            :key="btn.label"
            class="quick-btn"
            :class="{ active: activeQuickDays === btn.days }"
            @click="onSelectQuickDays(btn.days)"
          >{{ btn.label }}</button>
        </div>

        <CompactDateRange v-model:value="dateRange" />

        <!-- 客户端 / 工具筛选 -->
        <div class="filter-group">
          <span class="filter-label">工具</span>
          <CompactSelect
            :model-value="selectedClient"
            :options="clientOptions"
            clearable
            placeholder="全部"
            @update:model-value="selectedClient = $event"
          />
        </div>

        <!-- 排序 -->
        <div class="filter-group">
          <span class="filter-label">排序</span>
          <CompactSelect
            :model-value="sortBy"
            :options="sortOptions"
            @update:model-value="sortBy = ($event as SessionSortBy) || 'last_active'"
          />
        </div>

        <!-- 搜索 -->
        <div class="search-box">
          <input
            v-model="searchInput"
            class="search-input"
            type="text"
            placeholder="搜索标题 / 项目 / 会话 ID…"
          />
          <button v-if="searchInput" class="search-clear" @click="searchInput = ''" title="清空">×</button>
        </div>

        <div class="toolbar-spacer" />

        <!-- 当前筛选范围紧凑摘要 -->
        <div v-if="overview.sessionCount > 0" class="overview-strip">
          <span class="ov-item"><strong>{{ overview.sessionCount }}</strong> 会话</span>
          <span class="ov-sep">·</span>
          <span class="ov-item cost">{{ formatCost(overview.totalCost) }}</span>
          <span class="ov-sep">·</span>
          <span class="ov-item tokens">{{ formatNum(overview.totalTokens) }}</span>
        </div>
      </div>
    </div>

    <!-- 空状态 / 加载态 -->
    <div v-if="!dbStore.hasDatabase" class="tab-empty">
      <p>请先在设置中添加数据源</p>
    </div>

    <div v-else-if="loading && !hasAnyContent" class="tab-loading">
      <n-spin size="medium" />
      <p>正在加载会话数据...</p>
    </div>

    <!-- 视图 A：按分组（一级分组卡 -> 二级分组内会话列表） -->
    <template v-else-if="viewMode === 'groups'">
      <template v-if="!activeGroup">
        <div v-if="groups.length === 0" class="tab-empty">
          <p>当前筛选范围内暂无会话数据</p>
        </div>

        <div v-else class="group-sections">
          <!-- 分区 1：本地项目 -->
          <section v-if="localGroups.length > 0" class="group-section">
            <div class="section-header">
              <span class="section-title">本地项目</span>
              <span class="section-count">{{ localGroups.length }} 个目录</span>
            </div>
            <div class="card-grid">
              <ProjectCard
                v-for="group in localGroups"
                :key="group.groupKey"
                :group-kind="group.groupKind"
                :display-name="group.displayName"
                :project-dir="group.projectDir"
                :subtitle="group.subtitle"
                :client-types="group.clientTypes"
                :session-count="group.sessionCount"
                :last-active-at="group.lastAt"
                :total-cost="group.totalCost"
                :total-tokens="group.totalTokens"
                :can-open-terminal="group.canOpenTerminal"
                :has-ccs-db="!!ccswitchDbPath"
                :terminal-active="activeProjectDir === group.projectDir"
                @click="enterGroup(group)"
                @open-terminal="onOpenProjectTerminal"
                @context-terminal="onContextTerminal"
              />
            </div>
          </section>

          <!-- 分区 2：工作区与按应用分组 -->
          <section v-if="appGroups.length > 0" class="group-section">
            <div class="section-header">
              <span class="section-title">工作区与应用分组</span>
              <span class="section-count">{{ appGroups.length }} 组</span>
            </div>
            <div class="card-grid">
              <ProjectCard
                v-for="group in appGroups"
                :key="group.groupKey"
                :group-kind="group.groupKind"
                :display-name="group.displayName"
                :project-dir="group.projectDir"
                :subtitle="group.subtitle"
                :client-types="group.clientTypes"
                :session-count="group.sessionCount"
                :last-active-at="group.lastAt"
                :total-cost="group.totalCost"
                :total-tokens="group.totalTokens"
                :can-open-terminal="false"
                @click="enterGroup(group)"
              />
            </div>
          </section>

          <!-- 分区 3：未归属项目（仅存在解析失败的孤儿会话时展示） -->
          <section v-if="unassignedGroups.length > 0" class="group-section">
            <div class="section-header">
              <span class="section-title">未归属</span>
            </div>
            <div class="card-grid">
              <ProjectCard
                v-for="group in unassignedGroups"
                :key="group.groupKey"
                :group-kind="group.groupKind"
                :display-name="group.displayName"
                :project-dir="group.projectDir"
                :subtitle="group.subtitle"
                :client-types="group.clientTypes"
                :session-count="group.sessionCount"
                :last-active-at="group.lastAt"
                :total-cost="group.totalCost"
                :total-tokens="group.totalTokens"
                :can-open-terminal="false"
                @click="enterGroup(group)"
              />
            </div>
          </section>
        </div>
      </template>

      <!-- 二级：某个分组下的分页会话列表 -->
      <div v-else class="session-detail">
        <div class="detail-header">
          <button class="back-btn" @click="leaveGroup">&larr; 返回分组</button>
          <span class="detail-name">{{ activeGroup.displayName }}</span>
          <span v-if="activeGroup.subtitle" class="detail-path" :title="activeGroup.subtitle">
            {{ activeGroup.subtitle }}
          </span>
          <span class="detail-count">{{ listTotal }} 个会话</span>
          <div
            v-if="activeGroup.canOpenTerminal && activeGroup.projectDir"
            class="detail-terminal-actions"
          >
            <button
              v-for="client in TERMINAL_LAUNCH_CLIENTS"
              :key="client.id"
              class="mini-term-btn"
              @click="onOpenProjectTerminal(client.id as ResumableClientType, activeGroup.projectDir)"
              @contextmenu.prevent="client.supportsCcsProviderMenu && onContextTerminal(activeGroup.projectDir, $event)"
              :title="client.supportsCcsProviderMenu ? `打开 ${client.label}（右键选择 CCS 供应商）` : `打开 ${client.label}`"
            >{{ client.shortLabel }}</button>
          </div>
        </div>

        <div v-if="loadingList" class="tab-loading" style="padding: 32px 0">
          <n-spin size="medium" />
          <p>正在加载会话列表...</p>
        </div>

        <div v-else-if="sessionItems.length === 0" class="tab-empty">
          <p>该分组下无匹配会话</p>
        </div>

        <template v-else>
          <div class="session-list">
            <SessionCard
              v-for="s in sessionItems"
              :key="s.sessionId"
              :session-id="s.sessionId"
              :client-type="s.clientType"
              :title="s.title"
              :group-name="s.groupName"
              :project-dir="s.projectDir"
              :show-group-badge="false"
              :total-cost="s.totalCost"
              :total-tokens="s.totalTokens"
              :request-count="s.requestCount"
              :duration-sec="s.durationSec"
              :start-time="s.startTime"
              :end-time="s.endTime"
              :can-resume="s.canResume"
              :subagent-count="s.subagentCount"
              :expanded="openSessionId === s.sessionId"
              :detail-loading="detailLoadingId === s.sessionId"
              :detail="detailCache.get(s.sessionId) || null"
              @toggle="toggleSession(s.sessionId)"
              @resume="onResumeItem(s)"
              @context-resume="onContextResumeItem(s, $event)"
            />
          </div>

          <div v-if="totalPages > 1" class="pager-bar">
            <span class="pager-info">第 {{ currentPage }} / {{ totalPages }} 页（共 {{ listTotal }} 条）</span>
            <button class="pager-btn" :disabled="currentPage <= 1" @click="goPage(1)">第一页</button>
            <button class="pager-btn" :disabled="currentPage <= 1" @click="goPage(currentPage - 1)">上一页</button>
            <button class="pager-btn" :disabled="currentPage >= totalPages" @click="goPage(currentPage + 1)">下一页</button>
          </div>
        </template>
      </div>
    </template>

    <!-- 视图 B：全部会话扁平流（分页 + 懒加载详情） -->
    <div v-else class="session-detail">
      <div v-if="loadingList && sessionItems.length === 0" class="tab-loading" style="padding: 36px 0">
        <n-spin size="medium" />
        <p>正在加载会话列表...</p>
      </div>

      <div v-else-if="sessionItems.length === 0" class="tab-empty">
        <p>当前筛选范围内暂无会话数据</p>
      </div>

      <template v-else>
        <div class="session-list">
          <SessionCard
            v-for="s in sessionItems"
            :key="s.sessionId"
            :session-id="s.sessionId"
            :client-type="s.clientType"
            :title="s.title"
            :group-name="s.groupName"
            :project-dir="s.projectDir"
            :show-group-badge="true"
            :total-cost="s.totalCost"
            :total-tokens="s.totalTokens"
            :request-count="s.requestCount"
            :duration-sec="s.durationSec"
            :start-time="s.startTime"
            :end-time="s.endTime"
            :can-resume="s.canResume"
            :subagent-count="s.subagentCount"
            :expanded="openSessionId === s.sessionId"
            :detail-loading="detailLoadingId === s.sessionId"
            :detail="detailCache.get(s.sessionId) || null"
            @toggle="toggleSession(s.sessionId)"
            @resume="onResumeItem(s)"
            @context-resume="onContextResumeItem(s, $event)"
          />
        </div>

        <div v-if="totalPages > 1" class="pager-bar">
          <span class="pager-info">第 {{ currentPage }} / {{ totalPages }} 页（共 {{ listTotal }} 条）</span>
          <button class="pager-btn" :disabled="currentPage <= 1" @click="goPage(1)">第一页</button>
          <button class="pager-btn" :disabled="currentPage <= 1" @click="goPage(currentPage - 1)">上一页</button>
          <button class="pager-btn" :disabled="currentPage >= totalPages" @click="goPage(currentPage + 1)">下一页</button>
        </div>
      </template>
    </div>

    <!-- Claude Code 供应商配置选择右键菜单 -->
    <ProviderContextMenu
      :menu="providerMenu.menu"
      :adjust-position="providerMenu.adjustMenuPosition"
      @select="providerMenu.selectItem"
      @close="providerMenu.closeMenu"
    />
  </div>
</template>

<script setup lang="ts">
defineOptions({ name: 'SessionAnalysis' })
import { ref, computed, watch, onActivated, onDeactivated } from 'vue'
import { NSpin } from 'naive-ui'
import { platformAdapter } from '@/platform'
import { useDatabaseStore } from '@/stores/database'
import { useFilterStore } from '@/stores/filter'
import { useProviderContextMenu } from '@/composables/useProviderContextMenu'
import { useSessionResume } from '@/composables/useSessionResume'
import { formatNum, formatCost } from '@/utils/format'
import {
  buildSessionDateRange,
  getSessionClientMeta,
  TERMINAL_LAUNCH_CLIENTS,
  type ResumableClientType,
} from '@/utils/sessionClient'
import CompactSelect from '@/components/common/CompactSelect.vue'
import CompactDateRange from '@/components/common/CompactDateRange.vue'
import ProjectCard from '@/components/session/ProjectCard.vue'
import SessionCard from '@/components/session/SessionCard.vue'
import ProviderContextMenu from '@/components/common/ProviderContextMenu.vue'
import type {
  SessionExpandedDetail,
  SessionGroupCard,
  SessionOverviewStats,
  SessionQueryParams,
  SessionSortBy,
  SessionSummaryItem,
} from '@/platform/types'

const PAGE_SIZE = 50
const dbStore = useDatabaseStore()
const filterStore = useFilterStore()
const providerMenu = useProviderContextMenu('SessionAnalysis')
const { resumeSession, openProjectTerminal } = useSessionResume('SessionAnalysis')

const ccswitchDbPath = computed(() =>
  dbStore.sources.find(s => s.dbType === 'CCS')?.path
)

// ===== 独立筛选状态 =====
const viewMode = ref<'groups' | 'list'>('groups')
const activeQuickDays = ref<number | null>(7)
const initialRange = buildSessionDateRange(7)
const fromDate = ref<Date | null>(initialRange.fromDate)
const toDate = ref<Date | null>(initialRange.toDate)
const dateRange = ref<[number, number] | null>(
  initialRange.fromDate && initialRange.toDate
    ? [initialRange.fromDate.getTime(), initialRange.toDate.getTime()]
    : null
)
let skipDateRangeReset = false

const selectedClient = ref('')
const sortBy = ref<SessionSortBy>('last_active')
const searchInput = ref('')
const debouncedSearch = ref('')

const quickDateButtons: { label: string; days: number | null }[] = [
  { label: '1天', days: 1 },
  { label: '7天', days: 7 },
  { label: '30天', days: 30 },
  { label: '全部', days: null },
]

const sortOptions = [
  { label: '最近活跃', value: 'last_active' },
  { label: '费用最高', value: 'cost' },
  { label: 'Token最多', value: 'tokens' },
  { label: '请求最多', value: 'requests' },
]

// ===== 数据状态 =====
const overview = ref<SessionOverviewStats>({
  sessionCount: 0,
  groupCount: 0,
  totalCost: 0,
  totalTokens: 0,
  totalRequests: 0,
})
const availableClients = ref<string[]>([])
const groups = ref<SessionGroupCard[]>([])
const activeGroup = ref<SessionGroupCard | null>(null)
const sessionItems = ref<SessionSummaryItem[]>([])
const listTotal = ref(0)
const currentPage = ref(1)

const openSessionId = ref<string | null>(null)
const detailCache = ref<Map<string, SessionExpandedDetail>>(new Map())
const detailLoadingId = ref<string | null>(null)

const loadingGroups = ref(false)
const loadingList = ref(false)
const activeProjectDir = ref<string | null>(null)
const isActive = ref(true)
const needsRefresh = ref(false)

watch(() => providerMenu.menu.show, (show) => {
  if (!show) activeProjectDir.value = null
})

// 三段式分组切分
const localGroups = computed(() =>
  groups.value.filter(g => g.groupKind === 'local_path')
)
const appGroups = computed(() =>
  groups.value.filter(g => g.groupKind === 'workspace' || g.groupKind === 'source')
)
const unassignedGroups = computed(() =>
  groups.value.filter(g => g.groupKind === 'unassigned')
)

const clientOptions = computed(() =>
  availableClients.value.map(c => ({
    label: getSessionClientMeta(c).label,
    value: c,
  }))
)

const totalPages = computed(() =>
  Math.max(1, Math.ceil(listTotal.value / PAGE_SIZE))
)

const loading = computed(() =>
  viewMode.value === 'groups' && !activeGroup.value ? loadingGroups.value : loadingList.value
)

const hasAnyContent = computed(() =>
  viewMode.value === 'groups' && !activeGroup.value
    ? groups.value.length > 0
    : sessionItems.value.length > 0
)

function buildQueryParams(): SessionQueryParams {
  return {
    fromDate: fromDate.value,
    toDate: toDate.value,
    clientTypes: selectedClient.value ? [selectedClient.value] : undefined,
    search: debouncedSearch.value || undefined,
    sortBy: sortBy.value,
    ccsFilterSessionApps: filterStore.ccsFilterSessionApps.length
      ? [...filterStore.ccsFilterSessionApps]
      : undefined,
  }
}

function clearDetailCache() {
  detailCache.value = new Map()
  detailLoadingId.value = null
}

// 防止并发请求乱序覆盖
let groupsReqSeq = 0
let listReqSeq = 0

async function loadGroups() {
  if (!dbStore.hasDatabase) return
  const seq = ++groupsReqSeq
  loadingGroups.value = true
  try {
    const resp = await platformAdapter.querySessionGroups(buildQueryParams())
    if (seq !== groupsReqSeq) return
    overview.value = resp.summary
    availableClients.value = resp.availableClients
    groups.value = resp.groups
  } catch (err: any) {
    if (seq !== groupsReqSeq) return
    console.error('[SessionAnalysis] 分组查询失败:', err?.message || err)
    groups.value = []
  } finally {
    if (seq === groupsReqSeq) loadingGroups.value = false
  }
}

async function loadList(page = 1) {
  if (!dbStore.hasDatabase) return
  const seq = ++listReqSeq
  loadingList.value = true
  currentPage.value = page
  try {
    const resp = await platformAdapter.querySessionList({
      ...buildQueryParams(),
      groupKey: viewMode.value === 'groups' ? activeGroup.value?.groupKey || null : null,
      page,
      pageSize: PAGE_SIZE,
    })
    if (seq !== listReqSeq) return
    overview.value = resp.summary
    availableClients.value = resp.availableClients
    sessionItems.value = resp.items
    listTotal.value = resp.total
    currentPage.value = resp.page
  } catch (err: any) {
    if (seq !== listReqSeq) return
    console.error('[SessionAnalysis] 会话列表查询失败:', err?.message || err)
    sessionItems.value = []
    listTotal.value = 0
  } finally {
    if (seq === listReqSeq) loadingList.value = false
  }
}

function reloadCurrentView(resetPage = true) {
  clearDetailCache()
  openSessionId.value = null
  if (viewMode.value === 'groups' && !activeGroup.value) {
    loadGroups()
  } else {
    loadList(resetPage ? 1 : currentPage.value)
  }
}

// ===== 视图与筛选交互 =====
function switchViewMode(mode: 'groups' | 'list') {
  if (viewMode.value === mode) return
  viewMode.value = mode
  activeGroup.value = null
  openSessionId.value = null
  currentPage.value = 1
  if (mode === 'groups') {
    loadGroups()
  } else {
    loadList(1)
  }
}

function onSelectQuickDays(days: number | null) {
  activeQuickDays.value = days
  const range = buildSessionDateRange(days)
  fromDate.value = range.fromDate
  toDate.value = range.toDate
  skipDateRangeReset = true
  dateRange.value =
    range.fromDate && range.toDate
      ? [range.fromDate.getTime(), range.toDate.getTime()]
      : null
}

watch(dateRange, (val) => {
  if (skipDateRangeReset) {
    skipDateRangeReset = false
    return
  }
  activeQuickDays.value = null
  if (val) {
    fromDate.value = new Date(val[0])
    toDate.value = new Date(val[1])
  } else {
    fromDate.value = null
    toDate.value = null
    activeQuickDays.value = null
  }
})

let searchTimer: ReturnType<typeof setTimeout> | null = null
watch(searchInput, (val) => {
  if (searchTimer) clearTimeout(searchTimer)
  searchTimer = setTimeout(() => {
    debouncedSearch.value = val.trim()
  }, 250)
})

function enterGroup(group: SessionGroupCard) {
  activeGroup.value = group
  openSessionId.value = null
  clearDetailCache()
  loadList(1)
}

function leaveGroup() {
  activeGroup.value = null
  openSessionId.value = null
  sessionItems.value = []
  listTotal.value = 0
  loadGroups()
}

function goPage(page: number) {
  if (page < 1 || page > totalPages.value || page === currentPage.value) return
  openSessionId.value = null
  loadList(page)
}

// ===== 单会话按需懒加载详情 =====
async function toggleSession(sessionId: string) {
  if (openSessionId.value === sessionId) {
    openSessionId.value = null
    return
  }
  openSessionId.value = sessionId
  if (detailCache.value.has(sessionId)) return

  detailLoadingId.value = sessionId
  try {
    const detail = await platformAdapter.querySessionDetail(buildQueryParams(), sessionId)
    const next = new Map(detailCache.value)
    next.set(sessionId, detail)
    detailCache.value = next
  } catch (err: any) {
    console.error('[SessionAnalysis] 懒加载会话详情失败:', err?.message || err)
  } finally {
    if (detailLoadingId.value === sessionId) {
      detailLoadingId.value = null
    }
  }
}

// ===== 终端启动与白名单会话恢复 =====
async function onResumeItem(item: SessionSummaryItem) {
  if (!item.canResume) return
  const dir = item.projectKind === 'local_path' ? item.projectDir || undefined : undefined
  await resumeSession(item.clientType, item.sessionId, dir)
}

async function onContextResumeItem(item: SessionSummaryItem, event: MouseEvent) {
  if (!item.canResume || item.clientType !== 'claude') return
  const dbPath = ccswitchDbPath.value
  if (!dbPath) return
  const items = await providerMenu.loadProviderItems(dbPath)
  const dir = item.projectKind === 'local_path' ? item.projectDir || undefined : undefined
  providerMenu.openMenu(event, items, async (providerId) => {
    try {
      await platformAdapter.resumeClaudeSessionWithProvider(item.sessionId, providerId, dbPath, dir)
    } catch (err: any) {
      console.error('[SessionAnalysis] 携带配置恢复会话失败:', err?.message || err)
    }
  })
}

async function onOpenProjectTerminal(clientType: ResumableClientType, projectDir: string) {
  await openProjectTerminal(clientType, projectDir)
}

async function onContextTerminal(projectDir: string, event: MouseEvent) {
  const dbPath = ccswitchDbPath.value
  if (!dbPath) return
  const items = await providerMenu.loadProviderItems(dbPath)
  const opened = providerMenu.openMenu(event, items, async (providerId) => {
    try {
      await platformAdapter.openClaudeTerminalWithProvider(projectDir, providerId, dbPath)
    } catch (err: any) {
      console.error('[SessionAnalysis] 携带配置打开终端失败:', err?.message || err)
    }
  })
  if (opened) activeProjectDir.value = projectDir
}

// ===== 响应式触发 =====
function scheduleReload(resetPage = true) {
  if (!dbStore.hasDatabase) return
  if (isActive.value) {
    reloadCurrentView(resetPage)
  } else {
    needsRefresh.value = true
  }
}

watch(
  [fromDate, toDate, selectedClient, sortBy, debouncedSearch, () => filterStore.ccsFilterSessionApps],
  () => scheduleReload(true),
  { deep: true }
)

watch(
  () => dbStore.hasDatabase,
  (val) => {
    if (val) scheduleReload(true)
  },
  { immediate: true }
)

watch(
  () => dbStore.refreshVersion,
  () => {
    if (dbStore.hasDatabase) scheduleReload(false)
  }
)

onActivated(() => {
  isActive.value = true
  if (needsRefresh.value) {
    needsRefresh.value = false
    reloadCurrentView(false)
  }
})

onDeactivated(() => {
  isActive.value = false
})
</script>

<style scoped>
.session-analysis {
  min-height: 200px;
  display: flex;
  flex-direction: column;
  gap: 10px;
}

/* 顶部独立控制条 */
.session-toolbar {
  padding-bottom: 8px;
  border-bottom: 0.5px solid var(--border-light);
}
.toolbar-row {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 8px;
}

.view-switch {
  display: inline-flex;
  background: var(--bg-card);
  border: 0.5px solid var(--border-main);
  border-radius: var(--chip-radius);
  padding: 1px;
}
.seg-btn {
  border: none;
  background: transparent;
  color: var(--text-tertiary);
  font-size: 11px;
  padding: 2px 10px;
  border-radius: calc(var(--chip-radius) - 1px);
  cursor: pointer;
  line-height: 1.4;
  transition: background var(--transition-speed), color var(--transition-speed);
}
.seg-btn:hover {
  color: var(--text-primary);
}
.seg-btn.active {
  background: color-mix(in srgb, var(--color-blue) 16%, transparent);
  color: var(--color-blue);
  font-weight: 600;
}

.quick-dates {
  display: flex;
  gap: 2px;
}
.quick-btn {
  font-size: 10px;
  padding: 2px 8px;
  border: 0.5px solid var(--border-main);
  border-radius: var(--chip-radius);
  background: transparent;
  color: var(--text-tertiary);
  cursor: pointer;
  line-height: 1.4;
}
.quick-btn:hover {
  border-color: var(--color-blue);
  color: var(--color-blue);
}
.quick-btn.active {
  background: color-mix(in srgb, var(--color-blue) 16%, transparent);
  border-color: transparent;
  color: var(--color-blue);
}

.filter-group {
  display: flex;
  align-items: center;
  gap: 4px;
}
.filter-label {
  font-size: 11px;
  color: var(--text-tertiary);
  white-space: nowrap;
}

.search-box {
  position: relative;
  display: inline-flex;
  align-items: center;
}
.search-input {
  width: 170px;
  font-size: 11px;
  padding: 3px 20px 3px 8px;
  border-radius: var(--chip-radius);
  border: 0.5px solid var(--border-main);
  background: var(--bg-card);
  color: var(--text-primary);
  outline: none;
  transition: border-color var(--transition-speed);
}
.search-input:focus {
  border-color: var(--color-blue);
}
.search-input::placeholder {
  color: var(--text-faint);
}
.search-clear {
  position: absolute;
  right: 4px;
  border: none;
  background: none;
  color: var(--text-faint);
  font-size: 13px;
  cursor: pointer;
  line-height: 1;
  padding: 0 2px;
}
.search-clear:hover {
  color: var(--text-primary);
}

.toolbar-spacer {
  flex: 1;
  min-width: 4px;
}

.overview-strip {
  display: inline-flex;
  align-items: baseline;
  gap: 6px;
  font-size: 11px;
  color: var(--text-muted);
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
}
.ov-item strong {
  color: var(--text-primary);
  font-weight: 600;
}
.ov-item.cost {
  color: var(--color-cost);
  font-weight: 700;
}
.ov-item.tokens {
  color: var(--color-green);
  font-weight: 600;
}
.ov-sep {
  color: var(--text-faint);
}

.tab-loading,
.tab-empty {
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  padding: 56px 0;
  gap: 10px;
  color: var(--text-muted);
}

/* 三段式分组 */
.group-sections {
  display: flex;
  flex-direction: column;
  gap: 16px;
}
.group-section {
  display: flex;
  flex-direction: column;
  gap: 8px;
}
.section-header {
  display: flex;
  align-items: baseline;
  gap: 8px;
}
.section-title {
  font-size: 12px;
  font-weight: 600;
  color: var(--text-secondary);
}
.section-count {
  font-size: 10px;
  color: var(--text-faint);
}

.card-grid {
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(220px, 1fr));
  gap: var(--card-gap);
}

/* 二级详情与扁平流 */
.session-detail {
  display: flex;
  flex-direction: column;
  flex: 1;
  min-height: 0;
}
.detail-header {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 2px 0 8px;
  border-bottom: 0.5px solid var(--border-light);
  margin-bottom: 8px;
  flex-wrap: wrap;
}
.back-btn {
  font-size: 11px;
  color: var(--text-secondary);
  background: none;
  border: 0.5px solid var(--border-main);
  cursor: pointer;
  padding: 2px 10px;
  border-radius: var(--chip-radius);
  transition: background var(--transition-speed);
}
.back-btn:hover {
  background: var(--bg-hover);
}
.detail-name {
  font-size: 14px;
  font-weight: 600;
  color: var(--text-primary);
}
.detail-path {
  font-size: 11px;
  color: var(--text-muted);
  flex: 1;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.detail-count {
  font-size: 11px;
  color: var(--text-faint);
}
.detail-terminal-actions {
  display: inline-flex;
  gap: 4px;
}
.mini-term-btn {
  font-size: 10px;
  padding: 2px 7px;
  border-radius: var(--chip-radius);
  border: 0.5px solid var(--border-main);
  background: var(--bg-card);
  color: var(--text-secondary);
  cursor: pointer;
}
.mini-term-btn:hover {
  border-color: var(--color-blue);
  color: var(--color-blue);
}

.session-list {
  display: flex;
  flex-direction: column;
  gap: 2px;
}

.pager-bar {
  display: flex;
  align-items: center;
  justify-content: flex-end;
  gap: 6px;
  padding: 10px 0 4px;
  margin-top: 6px;
  border-top: 0.5px solid var(--border-light);
}
.pager-info {
  font-size: 11px;
  color: var(--text-muted);
  margin-right: 4px;
}
.pager-btn {
  font-size: 11px;
  padding: 2px 8px;
  border-radius: var(--chip-radius);
  border: 0.5px solid var(--border-main);
  background: transparent;
  color: var(--text-primary);
  cursor: pointer;
}
.pager-btn:hover:not(:disabled) {
  border-color: var(--color-blue);
  color: var(--color-blue);
}
.pager-btn:disabled {
  opacity: 0.4;
  cursor: not-allowed;
}
</style>
