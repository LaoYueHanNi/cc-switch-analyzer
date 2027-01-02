import { describe, it, expect } from 'vitest'
import { buildSessionDateRange, getSessionClientMeta, isResumableClientType } from '@/utils/sessionClient'

describe('sessionClient', () => {
  it('仅对 4 个 CLI 白名单返回可恢复', () => {
    expect(isResumableClientType('claude')).toBe(true)
    expect(isResumableClientType('opencode')).toBe(true)
    expect(isResumableClientType('codex')).toBe(true)
    expect(isResumableClientType('grokbuild')).toBe(true)

    expect(isResumableClientType('kimi')).toBe(false)
    expect(isResumableClientType('pi')).toBe(false)
    expect(isResumableClientType('dsh')).toBe(false)
    expect(isResumableClientType('proma')).toBe(false)
    expect(isResumableClientType('antigravity')).toBe(false)
    expect(isResumableClientType(undefined)).toBe(false)
  })

  it('未注册客户端返回可读兜底元信息且不可恢复', () => {
    const meta = getSessionClientMeta('custom_agent')
    expect(meta.label).toBe('CUSTOM_AGENT')
    expect(meta.resumable).toBe(false)
  })

  it('快捷时间窗按本地日历计算（1天/7天/30天/全部）', () => {
    const now = new Date(2027, 0, 10, 15, 30, 0) // 2027-01-10
    const all = buildSessionDateRange(null, now)
    expect(all.fromDate).toBeNull()
    expect(all.toDate).toBeNull()

    const oneDay = buildSessionDateRange(1, now)
    expect(oneDay.fromDate?.getDate()).toBe(10)
    expect(oneDay.toDate?.getDate()).toBe(10)

    const sevenDays = buildSessionDateRange(7, now)
    expect(sevenDays.fromDate?.getDate()).toBe(4)
    expect(sevenDays.toDate?.getDate()).toBe(10)
  })
})
