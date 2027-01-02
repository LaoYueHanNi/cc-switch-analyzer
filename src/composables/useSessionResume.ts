import { platformAdapter } from '@/platform'
import { getSessionClientMeta, isResumableClientType } from '@/utils/sessionClient'

export type ResumableSourceType = string | undefined | null

/**
 * 严格按白名单分发到对应的终端恢复命令。
 * 不在支持列表中的客户端（如 Kimi / PI / DSH / Proma / Antigravity / ZCode / MiniMax）
 * 直接返回 false，绝不静默回落成 Claude Code。
 */
export function useSessionResume(logTag: string, onError?: (label: string, err: any) => void) {
  async function resumeSession(
    clientType: ResumableSourceType,
    sessionId: string,
    projectDir?: string
  ): Promise<boolean> {
    if (!isResumableClientType(clientType)) {
      return false
    }
    const type = clientType.toLowerCase()
    const label = getSessionClientMeta(type).shortLabel
    try {
      if (type === 'opencode') await platformAdapter.resumeOpenCodeSession(sessionId, projectDir)
      else if (type === 'codex') await platformAdapter.resumeCodexSession(sessionId, projectDir)
      else if (type === 'grokbuild') await platformAdapter.resumeGrokSession(sessionId, projectDir)
      else await platformAdapter.resumeClaudeSession(sessionId, projectDir)
      return true
    } catch (err: any) {
      console.error(`[${logTag}] 恢复 ${label} 失败:`, err?.message || err)
      onError?.(label, err)
      return false
    }
  }

  /** 按白名单客户端在指定本地项目目录打开新终端，供 ProjectCard 与分组二级页共用 */
  async function openProjectTerminal(
    clientType: ResumableSourceType,
    projectDir: string
  ): Promise<boolean> {
    if (!isResumableClientType(clientType) || !projectDir) {
      return false
    }
    const type = clientType.toLowerCase()
    const label = getSessionClientMeta(type).shortLabel
    try {
      if (type === 'opencode') await platformAdapter.openOpenCodeTerminal(projectDir)
      else if (type === 'codex') await platformAdapter.openCodexTerminal(projectDir)
      else if (type === 'grokbuild') await platformAdapter.openGrokTerminal(projectDir)
      else await platformAdapter.openClaudeTerminal(projectDir)
      return true
    } catch (err: any) {
      console.error(`[${logTag}] 打开 ${label} 终端失败:`, err?.message || err)
      onError?.(label, err)
      return false
    }
  }

  return { resumeSession, openProjectTerminal }
}
