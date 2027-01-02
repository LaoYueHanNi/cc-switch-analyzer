import claudeSvg from '@/assets/claude.svg?raw'
import opencodeSvg from '@/assets/opencode.svg?raw'
import codexSvg from '@/assets/codex.svg?raw'
import grokSvg from '@/assets/grok.svg?raw'
import kimiSvg from '@/assets/kimi.svg?raw'

export type ResumableClientType = 'claude' | 'opencode' | 'codex' | 'grokbuild'

export interface SessionClientMeta {
  id: string
  label: string
  shortLabel: string
  color: string
  svg?: string
  resumable: boolean
  /** 是否支持右键/二级菜单选择 CCS 供应商配置 */
  supportsCcsProviderMenu?: boolean
}

export const RESUMABLE_CLIENT_TYPES: readonly ResumableClientType[] = [
  'claude',
  'opencode',
  'codex',
  'grokbuild',
]

const CLIENT_META_MAP: Record<string, SessionClientMeta> = {
  claude: {
    id: 'claude',
    label: 'Claude Code',
    shortLabel: 'Claude',
    color: 'var(--color-blue)',
    svg: claudeSvg,
    resumable: true,
    supportsCcsProviderMenu: true,
  },
  opencode: {
    id: 'opencode',
    label: 'OpenCode',
    shortLabel: 'OpenCode',
    color: 'var(--color-amber)',
    svg: opencodeSvg,
    resumable: true,
  },
  codex: {
    id: 'codex',
    label: 'Codex',
    shortLabel: 'Codex',
    color: '#10b981',
    svg: codexSvg,
    resumable: true,
  },
  grokbuild: {
    id: 'grokbuild',
    label: 'Grok Build',
    shortLabel: 'Grok',
    color: 'var(--text-primary)',
    svg: grokSvg,
    resumable: true,
  },
  kimi: {
    id: 'kimi',
    label: 'Kimi',
    shortLabel: 'Kimi',
    color: '#38bdf8',
    svg: kimiSvg,
    resumable: false,
  },
  pi: {
    id: 'pi',
    label: 'PI',
    shortLabel: 'PI',
    color: '#f43f5e',
    resumable: false,
  },
  dsh: {
    id: 'dsh',
    label: 'DSH',
    shortLabel: 'DSH',
    color: 'var(--color-green)',
    resumable: false,
  },
  proma: {
    id: 'proma',
    label: 'Proma',
    shortLabel: 'Proma',
    color: 'var(--color-orange)',
    resumable: false,
  },
  antigravity: {
    id: 'antigravity',
    label: 'Antigravity',
    shortLabel: 'Antigravity',
    color: 'var(--color-purple, var(--color-indigo))',
    resumable: false,
  },
  zcode: {
    id: 'zcode',
    label: 'ZCode',
    shortLabel: 'ZCode',
    color: 'var(--text-secondary)',
    resumable: false,
  },
  minimax: {
    id: 'minimax',
    label: 'MiniMax',
    shortLabel: 'MiniMax',
    color: 'var(--text-muted)',
    resumable: false,
  },
  gemini: {
    id: 'gemini',
    label: 'Gemini CLI',
    shortLabel: 'Gemini',
    color: '#6366f1',
    resumable: false,
  },
  mcode: {
    id: 'mcode',
    label: 'MCode',
    shortLabel: 'MCode',
    color: '#14b8a6',
    resumable: false,
  },
  hermes: {
    id: 'hermes',
    label: 'Hermes',
    shortLabel: 'Hermes',
    color: '#ec4899',
    resumable: false,
  },
  ccs: {
    id: 'ccs',
    label: 'CCS',
    shortLabel: 'CCS',
    color: 'var(--color-blue)',
    resumable: false,
  },
}

export function isResumableClientType(clientType: string | undefined | null): clientType is ResumableClientType {
  if (!clientType) return false
  return (RESUMABLE_CLIENT_TYPES as readonly string[]).includes(clientType.toLowerCase())
}

/** 可在本地项目目录启动的终端 CLI 注册表（供项目卡下拉与二级页头统一数据驱动渲染） */
export const TERMINAL_LAUNCH_CLIENTS: readonly SessionClientMeta[] =
  RESUMABLE_CLIENT_TYPES.map(id => CLIENT_META_MAP[id])

export function getSessionClientMeta(clientType: string | undefined | null): SessionClientMeta {
  const key = (clientType || '').trim().toLowerCase()
  if (key && CLIENT_META_MAP[key]) {
    return CLIENT_META_MAP[key]
  }
  const fallback = key ? key.toUpperCase() : '未知'
  return {
    id: key || 'unknown',
    label: fallback,
    shortLabel: fallback,
    color: 'var(--text-muted)',
    resumable: false,
  }
}

/**
 * 构建会话页快捷时间窗：
 * - `days === null`（全部）：返回 `{ fromDate: null, toDate: null }`
 * - `days === 1`（今天）：今天 00:00 ~ 今天
 * - `days === 7` / `30`：含今天在内向前推 `days - 1` 天
 */
export function buildSessionDateRange(
  days: number | null,
  now: Date = new Date()
): { fromDate: Date | null; toDate: Date | null } {
  if (days == null || days <= 0) {
    return { fromDate: null, toDate: null }
  }
  const end = new Date(now.getFullYear(), now.getMonth(), now.getDate())
  const start = new Date(end)
  start.setDate(end.getDate() - (days - 1))
  return { fromDate: start, toDate: end }
}
