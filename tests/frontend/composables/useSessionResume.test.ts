import { describe, it, expect, vi, beforeEach } from 'vitest'
import { useSessionResume } from '@/composables/useSessionResume'
import { platformAdapter } from '@/platform'

vi.mock('@/platform', () => ({
  platformAdapter: {
    resumeClaudeSession: vi.fn(),
    resumeOpenCodeSession: vi.fn(),
    resumeCodexSession: vi.fn(),
    resumeGrokSession: vi.fn(),
    openClaudeTerminal: vi.fn(),
    openOpenCodeTerminal: vi.fn(),
    openCodexTerminal: vi.fn(),
    openGrokTerminal: vi.fn(),
  },
}))

describe('useSessionResume.resumeSession', () => {
  beforeEach(() => {
    vi.clearAllMocks()
  })

  it('显式白名单内的 claude / opencode / codex / grokbuild 正确分发', async () => {
    const { resumeSession } = useSessionResume('Test')

    expect(await resumeSession('claude', 's-claude', '/proj')).toBe(true)
    expect(platformAdapter.resumeClaudeSession).toHaveBeenCalledWith('s-claude', '/proj')

    expect(await resumeSession('opencode', 's-oc', '/proj')).toBe(true)
    expect(platformAdapter.resumeOpenCodeSession).toHaveBeenCalledWith('s-oc', '/proj')

    expect(await resumeSession('codex', 's-codex', undefined)).toBe(true)
    expect(platformAdapter.resumeCodexSession).toHaveBeenCalledWith('s-codex', undefined)

    expect(await resumeSession('grokbuild', 's-grok', '/proj')).toBe(true)
    expect(platformAdapter.resumeGrokSession).toHaveBeenCalledWith('s-grok', '/proj')
  })

  it('不支持终端恢复的客户端（kimi / pi / dsh / proma / antigravity / undefined）直接返回 false，绝不误调 Claude', async () => {
    const { resumeSession } = useSessionResume('Test')
    for (const unsupported of ['kimi', 'pi', 'dsh', 'proma', 'antigravity', 'zcode', 'minimax', '', undefined]) {
      expect(await resumeSession(unsupported, 's-x', '/proj')).toBe(false)
    }
    expect(platformAdapter.resumeClaudeSession).not.toHaveBeenCalled()
    expect(platformAdapter.resumeOpenCodeSession).not.toHaveBeenCalled()
    expect(platformAdapter.resumeCodexSession).not.toHaveBeenCalled()
    expect(platformAdapter.resumeGrokSession).not.toHaveBeenCalled()
  })

  it('调用失败时吞掉异常并回调 onError，携带来源标签', async () => {
    vi.mocked(platformAdapter.resumeClaudeSession).mockRejectedValue(new Error('boom'))
    const onError = vi.fn()
    const { resumeSession } = useSessionResume('Test', onError)
    await expect(resumeSession('claude', 'sess-4')).resolves.toBe(false)
    expect(onError).toHaveBeenCalledWith('Claude', expect.any(Error))
  })

  it('openProjectTerminal 按白名单分发并拒绝非法客户端或空路径', async () => {
    const { openProjectTerminal } = useSessionResume('Test')
    expect(await openProjectTerminal('claude', '/repo')).toBe(true)
    expect(platformAdapter.openClaudeTerminal).toHaveBeenCalledWith('/repo')

    expect(await openProjectTerminal('opencode', '/repo')).toBe(true)
    expect(platformAdapter.openOpenCodeTerminal).toHaveBeenCalledWith('/repo')

    expect(await openProjectTerminal('kimi', '/repo')).toBe(false)
    expect(await openProjectTerminal('claude', '')).toBe(false)
  })
})
