<template>
  <div class="session-card" :class="{ expanded }" @click="$emit('toggle')">
    <div class="session-row">
      <div class="session-row-main">
        <div class="session-title-line">
          <span class="client-badge" :title="clientMeta.label">
            <span v-if="clientMeta.svg" class="badge-svg" v-html="clientMeta.svg" />
            <span v-else class="badge-dot" :style="{ background: clientMeta.color }" />
            <span class="badge-label">{{ clientMeta.shortLabel }}</span>
          </span>
          <span class="session-row-title" :title="title || sessionId">
            {{ title ? truncateText(title, 44) : shortId }}
          </span>
          <span v-if="(subagentCount || 0) > 0" class="subagent-pill" title="已自动归并子代理会话的用量与费用">
            含 {{ subagentCount }} 子代理
          </span>
        </div>
        <div class="session-row-sub">
          <span class="sub-id">{{ shortId }}</span>
          <template v-if="showGroupBadge && groupName">
            <span class="sub-sep">·</span>
            <span class="sub-group" :title="projectDir || groupName">{{ groupName }}</span>
          </template>
          <span class="sub-sep">·</span>
          <span>{{ formatRange(startTime, endTime) }}</span>
          <span v-if="durationSec > 0" class="sub-sep">·</span>
          <span v-if="durationSec > 0">{{ formatDuration(durationSec) }}</span>
        </div>
      </div>

      <span class="session-row-cost">{{ formatCost(totalCost) }}</span>
      <span class="session-row-tok">{{ formatNum(totalTokens) }}</span>
      <span class="session-row-req">{{ requestCount }} 次</span>

      <div class="session-row-actions" @click.stop>
        <button
          class="action-btn"
          :title="copied ? '已复制 Session ID' : `复制 Session ID (${sessionId})`"
          @click="copySessionId"
        >
          {{ copied ? '✓' : '⧉' }}
        </button>
        <button
          v-if="canResume"
          class="action-btn action-resume"
          :title="resumeTooltip"
          @click="$emit('resume')"
          @contextmenu.prevent="onContextResume($event)"
        >
          <span v-if="clientMeta.svg" class="resume-svg" v-html="clientMeta.svg" />
          <span v-else>▶</span>
        </button>
      </div>
    </div>

    <div v-if="expanded" class="session-extra" @click.stop>
      <div v-if="detailLoading" class="detail-loading">
        <n-spin size="small" />
        <span>正在加载会话明细...</span>
      </div>
      <template v-else-if="detail">
        <div class="session-overview">
          <div class="session-meta">{{ requestCount }} 次请求，持续 {{ formatDuration(durationSec) }}</div>
          <div class="session-meta">最大上下文: {{ formatNum(detail.maxContextWidth) }}</div>
          <div class="session-meta">缓存命中率: {{ formatPercent(detail.cacheHitRate) }}</div>
        </div>
        <div class="session-density">
          <DensityChart
            v-if="detail.timestamps.length > 0"
            :timestamps="detail.timestamps"
            :start-time="startTime"
            :end-time="endTime"
          />
        </div>
        <div class="session-models">
          <ModelBreakdown :items="modelBreakdownWithCosts" />
        </div>
        <div v-if="detail.subagents && detail.subagents.length > 0" class="subagents-section">
          <div class="subagents-header">归并子代理（{{ detail.subagents.length }} 个）</div>
          <div class="subagent-list">
            <div
              v-for="sub in detail.subagents"
              :key="sub.sessionId"
              class="subagent-row"
            >
              <span class="subagent-role">{{ sub.agentName || 'subagent' }}</span>
              <span class="subagent-id" :title="sub.sessionId">{{ shortSessionId(sub.sessionId) }}</span>
              <span class="subagent-time">{{ formatRange(sub.startTime, sub.endTime) }}</span>
              <span class="subagent-cost">{{ formatCost(sub.totalCost) }}</span>
              <span class="subagent-tok">{{ formatNum(sub.totalTokens) }}</span>
              <span class="subagent-req">{{ sub.requestCount }} 次</span>
              <button
                class="action-btn subagent-copy"
                :title="copiedSubId === sub.sessionId ? '已复制' : `复制子会话 ID (${sub.sessionId})`"
                @click="copySubSessionId(sub.sessionId)"
              >{{ copiedSubId === sub.sessionId ? '✓' : '⧉' }}</button>
            </div>
          </div>
        </div>
      </template>
      <div v-else class="detail-loading">
        <span>暂无明细数据</span>
      </div>
    </div>
  </div>
</template>

<script setup lang="ts">
import { computed, ref } from 'vue'
import { NSpin } from 'naive-ui'
import { formatNum, formatCost, formatDuration, formatPercent, epochToDateTimeStr, shortSessionId } from '@/utils/format'
import { getSessionClientMeta } from '@/utils/sessionClient'
import type { SessionExpandedDetail } from '@/platform/types'
import DensityChart from '@/components/charts/DensityChart.vue'
import ModelBreakdown from '@/components/session/ModelBreakdown.vue'

const props = defineProps<{
  sessionId: string
  clientType: string
  title?: string
  groupName?: string
  projectDir?: string
  showGroupBadge?: boolean
  totalCost: number
  totalTokens: number
  requestCount: number
  durationSec: number
  startTime: number
  endTime: number
  canResume: boolean
  subagentCount?: number
  expanded?: boolean
  detailLoading?: boolean
  detail?: SessionExpandedDetail | null
}>()

const emit = defineEmits<{
  toggle: []
  resume: []
  contextResume: [event: MouseEvent]
}>()

const copied = ref(false)
const copiedSubId = ref<string | null>(null)
const shortId = computed(() => shortSessionId(props.sessionId))
const clientMeta = computed(() => getSessionClientMeta(props.clientType))

const resumeTooltip = computed(() => {
  if (props.clientType === 'claude') {
    return '恢复 Claude Code 会话（右键选择 CCS 供应商配置）'
  }
  return `恢复 ${clientMeta.value.label} 会话`
})

const modelBreakdownWithCosts = computed(() =>
  (props.detail?.modelBreakdown || []).map(m => ({
    model: m.model,
    inputTokens: m.inputTokens || 0,
    outputTokens: m.outputTokens || 0,
    cacheRead: m.cacheReadTokens || 0,
    cacheCreation: m.cacheCreationTokens || 0,
    inputCost: m.inputCost,
    outputCost: m.outputCost,
    cacheReadCost: m.cacheReadCost,
    cacheCreationCost: m.cacheCreationCost,
    totalCost: m.cost,
    totalTokens:
      (m.inputTokens || 0) +
      (m.outputTokens || 0) +
      (m.cacheReadTokens || 0) +
      (m.cacheCreationTokens || 0),
    contextTierCosts: m.contextTierCosts || [],
  }))
)

async function copySessionId() {
  try {
    await navigator.clipboard.writeText(props.sessionId)
    copied.value = true
    setTimeout(() => { copied.value = false }, 1500)
  } catch {}
}

async function copySubSessionId(sid: string) {
  try {
    await navigator.clipboard.writeText(sid)
    copiedSubId.value = sid
    setTimeout(() => {
      if (copiedSubId.value === sid) copiedSubId.value = null
    }, 1500)
  } catch {}
}

function onContextResume(event: MouseEvent) {
  if (props.clientType === 'claude') {
    emit('contextResume', event)
  }
}

function truncateText(text: string, max: number): string {
  if (text.length <= max) return text
  return text.slice(0, max) + '…'
}

function formatRange(start: number, end: number): string {
  if (!start && !end) return '-'
  const startStr = epochToDateTimeStr(start)
  const endStr = epochToDateTimeStr(end)
  const [startDate] = startStr.split(' ')
  const [endDate, endTime] = endStr.split(' ')
  return startDate === endDate ? `${startStr} ~ ${endTime}` : `${startStr} ~ ${endStr}`
}
</script>

<style scoped>
.session-card {
  padding: 6px 10px;
  border-radius: 10px;
  cursor: pointer;
  transition: background var(--transition-speed);
}
.session-card:hover,
.session-card.expanded {
  background: var(--bg-hover);
}

.session-row {
  display: grid;
  grid-template-columns: minmax(0, 1fr) auto auto auto auto;
  gap: 10px;
  align-items: center;
  min-height: 36px;
}
.session-row-main {
  min-width: 0;
}
.session-title-line {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
}

.client-badge {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  padding: 1px 6px;
  border-radius: 4px;
  background: color-mix(in srgb, var(--bg-base) 75%, transparent);
  border: 0.5px solid var(--border-light);
  color: var(--text-secondary);
  font-size: 10px;
  flex-shrink: 0;
  line-height: 1.35;
}
.badge-svg {
  display: inline-flex;
  align-items: center;
  width: 11px;
  height: 11px;
}
.badge-svg :deep(svg) {
  width: 11px;
  height: 11px;
}
.badge-dot {
  width: 6px;
  height: 6px;
  border-radius: 50%;
  flex-shrink: 0;
}

.session-row-title {
  font-size: 13px;
  font-weight: 600;
  color: var(--text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  flex: 1;
}
.subagent-pill {
  flex-shrink: 0;
  font-size: 10px;
  padding: 1px 6px;
  border-radius: 999px;
  background: color-mix(in srgb, var(--color-purple, var(--color-indigo)) 14%, transparent);
  color: var(--color-purple, var(--color-indigo));
  font-weight: 500;
  line-height: 1.4;
}
.session-row-sub {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 4px;
  font-size: 11px;
  color: var(--text-muted);
  margin-top: 2px;
}
.sub-id {
  font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
  font-size: 10px;
  color: var(--text-faint);
}
.sub-group {
  color: var(--text-secondary);
  max-width: 180px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.sub-sep {
  color: var(--text-faint);
}

.session-row-cost {
  font-weight: 700;
  color: var(--color-cost);
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
}
.session-row-tok {
  font-weight: 600;
  color: var(--color-green);
  font-variant-numeric: tabular-nums;
  white-space: nowrap;
}
.session-row-req {
  font-size: 11px;
  color: var(--text-faint);
  min-width: 3.5em;
  text-align: right;
  white-space: nowrap;
  font-variant-numeric: tabular-nums;
}

.session-row-actions {
  display: inline-flex;
  align-items: center;
  gap: 4px;
  min-width: 44px;
  justify-content: flex-end;
}
.action-btn {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 22px;
  height: 22px;
  border: none;
  background: transparent;
  color: var(--text-tertiary);
  border-radius: 5px;
  cursor: pointer;
  font-size: 11px;
  transition: color var(--transition-speed), background var(--transition-speed);
}
.action-btn:hover {
  color: var(--color-blue);
  background: color-mix(in srgb, var(--color-blue) 12%, transparent);
}
.resume-svg {
  display: inline-flex;
  align-items: center;
  justify-content: center;
}
.resume-svg :deep(svg) {
  width: 13px;
  height: 13px;
}

.session-extra {
  display: flex;
  flex-wrap: wrap;
  gap: 12px;
  align-items: center;
  padding: 8px 0 6px;
  border-top: 0.5px solid var(--border-light);
  margin-top: 6px;
}
.detail-loading {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 8px 0;
  font-size: 12px;
  color: var(--text-muted);
}

.session-overview {
  width: 168px;
  flex-shrink: 0;
}
.session-meta {
  font-size: 11px;
  color: var(--text-muted);
  margin-top: 2px;
}
.session-density {
  min-width: 140px;
  flex: 0 0 auto;
  display: flex;
  align-items: center;
  justify-content: center;
}
.session-models {
  flex: 1;
  min-width: 200px;
  overflow-x: auto;
}

.subagents-section {
  flex-basis: 100%;
  margin-top: 2px;
  padding-top: 8px;
  border-top: 0.5px dashed var(--border-light);
}
.subagents-header {
  font-size: 11px;
  font-weight: 600;
  color: var(--text-secondary);
  margin-bottom: 4px;
}
.subagent-list {
  display: flex;
  flex-direction: column;
  gap: 3px;
}
.subagent-row {
  display: grid;
  grid-template-columns: auto auto minmax(0, 1fr) auto auto auto auto;
  align-items: center;
  gap: 8px;
  padding: 3px 6px;
  border-radius: 6px;
  background: color-mix(in srgb, var(--bg-base) 55%, transparent);
  font-size: 11px;
}
.subagent-role {
  font-size: 10px;
  padding: 1px 6px;
  border-radius: 4px;
  background: color-mix(in srgb, var(--color-purple, var(--color-indigo)) 14%, transparent);
  color: var(--color-purple, var(--color-indigo));
  font-weight: 600;
  white-space: nowrap;
}
.subagent-id {
  font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace;
  font-size: 10px;
  color: var(--text-faint);
}
.subagent-time {
  color: var(--text-muted);
  font-size: 10px;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.subagent-cost {
  font-weight: 600;
  color: var(--color-cost);
  font-variant-numeric: tabular-nums;
}
.subagent-tok {
  color: var(--color-green);
  font-variant-numeric: tabular-nums;
}
.subagent-req {
  color: var(--text-faint);
  font-size: 10px;
  min-width: 3em;
  text-align: right;
  font-variant-numeric: tabular-nums;
}
.subagent-copy {
  width: 18px;
  height: 18px;
  font-size: 10px;
}
</style>
