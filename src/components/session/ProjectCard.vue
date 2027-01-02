<template>
  <div class="project-card" :class="`kind-${groupKind}`" @click="$emit('click')">
    <div class="card-header">
      <span class="project-name" :title="subtitle || displayName">{{ displayName }}</span>
      <div
        v-if="canOpenTerminal && projectDir"
        class="terminal-trigger-wrap"
        :class="{ active: menuOpen || terminalActive }"
        @click.stop
      >
        <button
          class="terminal-trigger-btn"
          title="在此目录打开终端"
          @click="toggleMenu"
        >
          <span class="trigger-label">终端</span>
          <span class="trigger-caret">▾</span>
        </button>

        <div v-if="menuOpen" class="terminal-dropdown" @click.stop>
          <template v-for="client in TERMINAL_LAUNCH_CLIENTS" :key="client.id">
            <button
              class="dropdown-item"
              @click="onPickTerminal(client.id as ResumableClientType)"
              @contextmenu.prevent="client.supportsCcsProviderMenu && onPickClaudeWithProvider($event)"
              :title="client.supportsCcsProviderMenu ? '点击直接打开，右键或选择下方项指定 CCS 供应商' : `在此目录打开 ${client.label}`"
            >
              <span v-if="client.svg" class="item-icon" v-html="client.svg" />
              <span class="item-text">{{ client.label }}</span>
            </button>
            <button
              v-if="client.supportsCcsProviderMenu && hasCcsDb"
              class="dropdown-item sub-item"
              @click="onPickClaudeWithProvider($event)"
            >
              <span class="item-text">{{ client.label }}（选供应商…）</span>
            </button>
          </template>
        </div>
      </div>
    </div>

    <div v-if="clientMetas.length > 0" class="client-chips">
      <span
        v-for="c in clientMetas"
        :key="c.id"
        class="client-chip"
        :title="c.label"
      >
        <span class="chip-dot" :style="{ background: c.color }" />
        <span class="chip-text">{{ c.shortLabel }}</span>
      </span>
    </div>

    <div class="metrics-row">
      <div class="cost-section">
        <span class="cost-value">{{ formatCost(totalCost) }}</span>
      </div>
      <div class="info-section">
        <span class="info-value">{{ sessionCount }}</span>
        <span class="info-label">会话</span>
      </div>
    </div>

    <div class="stats-row">
      <span class="stat-item">{{ formatTime(lastActiveAt) }}</span>
      <span v-if="totalTokens > 0" class="stat-item">{{ formatNum(totalTokens) }} Token</span>
    </div>

    <div v-if="subtitle" class="path-row" @click.stop>
      <span class="path-text" :title="subtitle">{{ subtitle }}</span>
      <button
        v-if="groupKind === 'local_path' && projectDir"
        class="copy-btn"
        @click.stop="copyPath"
        title="复制路径"
      >{{ copied ? '✓' : '⧉' }}</button>
    </div>
  </div>
</template>

<script setup lang="ts">
import { computed, onMounted, onUnmounted, ref } from 'vue'
import { formatNum, formatCost } from '@/utils/format'
import {
  getSessionClientMeta,
  TERMINAL_LAUNCH_CLIENTS,
  type ResumableClientType,
} from '@/utils/sessionClient'
import type { SessionGroupKind } from '@/platform/types'

const props = defineProps<{
  groupKind: SessionGroupKind
  displayName: string
  projectDir: string
  subtitle: string
  clientTypes: string[]
  sessionCount: number
  lastActiveAt: number
  totalCost: number
  totalTokens: number
  canOpenTerminal: boolean
  hasCcsDb?: boolean
  terminalActive?: boolean
}>()

const emit = defineEmits<{
  click: []
  openTerminal: [clientType: ResumableClientType, dir: string]
  contextTerminal: [dir: string, event: MouseEvent]
}>()

const copied = ref(false)
const menuOpen = ref(false)

const clientMetas = computed(() =>
  props.clientTypes.map(ct => getSessionClientMeta(ct))
)

function toggleMenu() {
  menuOpen.value = !menuOpen.value
}

function closeMenu() {
  menuOpen.value = false
}

function onPickTerminal(kind: ResumableClientType) {
  menuOpen.value = false
  emit('openTerminal', kind, props.projectDir)
}

function onPickClaudeWithProvider(event: MouseEvent) {
  menuOpen.value = false
  emit('contextTerminal', props.projectDir, event)
}

async function copyPath() {
  if (!props.projectDir) return
  try {
    await navigator.clipboard.writeText(props.projectDir)
    copied.value = true
    setTimeout(() => { copied.value = false }, 1500)
  } catch {}
}

function formatTime(ts: number): string {
  if (!ts) return '-'
  const d = new Date(ts * 1000)
  const diffMin = Math.floor((Date.now() - d.getTime()) / 60000)
  if (diffMin < 1) return '刚刚'
  if (diffMin < 60) return `${diffMin}分钟前`
  const diffHours = Math.floor(diffMin / 60)
  if (diffHours < 24) return `${diffHours}小时前`
  const diffDays = Math.floor(diffHours / 24)
  if (diffDays === 1) return '昨天'
  if (diffDays < 7) return `${diffDays}天前`
  return d.toLocaleDateString('zh-CN', { month: 'short', day: 'numeric' })
}

onMounted(() => {
  window.addEventListener('click', closeMenu)
})
onUnmounted(() => {
  window.removeEventListener('click', closeMenu)
})
</script>

<style scoped>
.project-card {
  position: relative;
  background: var(--bg-card);
  border-radius: var(--card-radius);
  border: 0.5px solid transparent;
  box-shadow: var(--shadow-card);
  padding: 10px 11px;
  min-width: 0;
  transition: box-shadow var(--transition-speed), background var(--transition-speed), border-color var(--transition-speed);
  cursor: pointer;
}
.project-card:hover {
  box-shadow: var(--shadow-focus);
  background: var(--bg-hover);
}
.project-card.kind-unassigned {
  opacity: 0.88;
  border-style: dashed;
  border-color: var(--border-light);
}

.card-header {
  display: flex;
  align-items: center;
  gap: 6px;
  margin-bottom: 5px;
  min-width: 0;
}
.project-name {
  font-size: 13px;
  font-weight: 600;
  color: var(--text-primary);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  flex: 1;
}

.terminal-trigger-wrap {
  position: relative;
  flex-shrink: 0;
  opacity: 0;
  transition: opacity var(--transition-speed);
}
.project-card:hover .terminal-trigger-wrap,
.terminal-trigger-wrap.active {
  opacity: 1;
}
.terminal-trigger-btn {
  display: inline-flex;
  align-items: center;
  gap: 2px;
  border: 0.5px solid var(--border-main);
  background: var(--bg-base);
  color: var(--text-secondary);
  border-radius: var(--chip-radius);
  font-size: 10px;
  padding: 1px 6px;
  cursor: pointer;
  line-height: 1.4;
  transition: color var(--transition-speed), border-color var(--transition-speed);
}
.terminal-trigger-btn:hover {
  color: var(--color-blue);
  border-color: var(--color-blue);
}
.trigger-caret {
  font-size: 9px;
}

.terminal-dropdown {
  position: absolute;
  top: calc(100% + 4px);
  right: 0;
  min-width: 150px;
  background: var(--bg-card);
  border: 0.5px solid var(--border-main);
  border-radius: 8px;
  box-shadow: 0 6px 20px rgba(0, 0, 0, 0.22);
  padding: 4px;
  z-index: 50;
  display: flex;
  flex-direction: column;
  gap: 2px;
}
.dropdown-item {
  display: flex;
  align-items: center;
  gap: 6px;
  width: 100%;
  border: none;
  background: transparent;
  color: var(--text-primary);
  font-size: 11px;
  padding: 5px 8px;
  border-radius: 5px;
  cursor: pointer;
  text-align: left;
  white-space: nowrap;
}
.dropdown-item:hover {
  background: var(--bg-hover);
  color: var(--color-blue);
}
.dropdown-item.sub-item {
  padding-left: 24px;
  font-size: 10px;
  color: var(--text-muted);
}
.item-icon {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 13px;
  height: 13px;
  flex-shrink: 0;
}
.item-icon :deep(svg) {
  width: 13px;
  height: 13px;
}

.client-chips {
  display: flex;
  flex-wrap: wrap;
  gap: 4px;
  margin-bottom: 6px;
}
.client-chip {
  display: inline-flex;
  align-items: center;
  gap: 3px;
  padding: 1px 5px;
  border-radius: 4px;
  background: color-mix(in srgb, var(--bg-base) 70%, transparent);
  font-size: 9px;
  color: var(--text-secondary);
  line-height: 1.3;
}
.chip-dot {
  width: 5px;
  height: 5px;
  border-radius: 50%;
  flex-shrink: 0;
}

.metrics-row {
  display: flex;
  align-items: baseline;
  justify-content: space-between;
  gap: 8px;
  margin-bottom: 4px;
}
.cost-section {
  display: flex;
  align-items: baseline;
  gap: 4px;
}
.cost-value {
  font-size: var(--font-size-cost);
  font-weight: 700;
  color: var(--color-cost);
  font-variant-numeric: tabular-nums;
}
.info-section {
  display: flex;
  align-items: baseline;
  gap: 3px;
}
.info-value {
  font-size: 12px;
  font-weight: 600;
  color: var(--color-green);
  font-variant-numeric: tabular-nums;
}
.info-label {
  font-size: 10px;
  color: var(--text-muted);
}

.stats-row {
  display: flex;
  justify-content: space-between;
  gap: 8px;
  margin-bottom: 4px;
  font-size: 10px;
}
.stat-item {
  color: var(--text-tertiary);
  white-space: nowrap;
  font-variant-numeric: tabular-nums;
}

.path-row {
  display: flex;
  align-items: center;
  gap: 4px;
  font-size: 10px;
  color: var(--text-faint);
}
.path-text {
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  flex: 1;
}
.copy-btn {
  border: none;
  background: none;
  color: var(--text-faint);
  font-size: 10px;
  cursor: pointer;
  padding: 0 2px;
  flex-shrink: 0;
  line-height: 1;
  transition: color var(--transition-speed);
}
.copy-btn:hover {
  color: var(--color-blue);
}
</style>
