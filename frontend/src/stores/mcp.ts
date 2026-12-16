import { computed, ref } from 'vue'

import { defineStore } from 'pinia'

import type { HostMcpMode, McpActivity, McpConfirmRequest, McpMode, McpStatus, McpSudoRequest } from '../lib/ipc/bindings'
import { mcpApi } from '../lib/ipc/client'
import { describeIpcError, normalizeIpcError } from '../lib/ipc/errors'

/** 顶栏活动提示里显示的一条在途调用。 */
export interface McpActiveCall {
  call: number
  client: string
  tool: string
  hostLabel: string | null
  summary: string
}

export const useMcpStore = defineStore('mcp', () => {
  const status = ref<McpStatus | null>(null)
  const loading = ref(false)
  const error = ref<string | null>(null)
  /** 正在执行的 MCP 工具调用（靠服务端 call id 与 finished 事件配对）。 */
  const active = ref<McpActiveCall[]>([])
  /** 危险操作确认队列：一次只弹一个。 */
  const confirms = ref<McpConfirmRequest[]>([])
  const currentConfirm = computed<McpConfirmRequest | null>(() => confirms.value[0] ?? null)
  /** sudo 提权（确认+口令合并）队列。 */
  const sudoRequests = ref<McpSudoRequest[]>([])
  const currentSudo = computed<McpSudoRequest | null>(() => sudoRequests.value[0] ?? null)

  async function refresh(): Promise<void> {
    loading.value = true
    try {
      status.value = await mcpApi.status()
      error.value = null
    } catch (e) {
      error.value = describeIpcError(normalizeIpcError(e))
    } finally {
      loading.value = false
    }
  }

  async function run(fn: () => Promise<McpStatus>): Promise<boolean> {
    try {
      status.value = await fn()
      error.value = null
      return true
    } catch (e) {
      error.value = describeIpcError(normalizeIpcError(e))
      return false
    }
  }

  const setEnabled = (enabled: boolean) => run(() => mcpApi.setEnabled(enabled))
  const setGlobalMode = (mode: McpMode) => run(() => mcpApi.setGlobalMode(mode))
  const setAutoLaunch = (autoLaunch: boolean) => run(() => mcpApi.setAutoLaunch(autoLaunch))
  const setHostPolicy = (hostId: string, enabled: boolean, mode: HostMcpMode) =>
    run(() => mcpApi.setHostPolicy(hostId, enabled, mode))
  const resetToken = () => run(() => mcpApi.resetToken())

  /* 事件入口，由 lib/ipc/bus.ts 调用 */

  function onActivity(event: McpActivity): void {
    if (event.phase === 'started') {
      active.value = [
        ...active.value.filter(a => a.call !== event.call),
        {
          call: event.call,
          client: event.client,
          tool: event.tool,
          hostLabel: event.host_label,
          summary: event.summary,
        },
      ]
      return
    }
    active.value = active.value.filter(a => a.call !== event.call)
  }

  function onConfirmRequest(event: McpConfirmRequest): void {
    if (confirms.value.some(c => c.request === event.request)) return
    confirms.value.push(event)
  }

  async function replyConfirm(allow: boolean): Promise<void> {
    const ask = confirms.value.shift()
    if (!ask) return
    try {
      await mcpApi.confirmReply(ask.request, allow)
    } catch {
      // 超时后后端已丢弃该请求（not_found），不算错误
    }
  }

  function onSudoRequest(event: McpSudoRequest): void {
    if (sudoRequests.value.some(c => c.request === event.request)) return
    sudoRequests.value.push(event)
  }

  /** password 为 null 表示拒绝；口令只在这一次调用里传递，不存响应式状态。 */
  async function replySudo(password: string | null): Promise<void> {
    const ask = sudoRequests.value.shift()
    if (!ask) return
    try {
      await mcpApi.sudoReply(ask.request, password)
    } catch {
      // 超时后后端已丢弃该请求（not_found），不算错误
    }
  }

  return {
    status,
    loading,
    error,
    active,
    confirms,
    currentConfirm,
    sudoRequests,
    currentSudo,
    refresh,
    setEnabled,
    setGlobalMode,
    setAutoLaunch,
    setHostPolicy,
    resetToken,
    onActivity,
    onConfirmRequest,
    replyConfirm,
    onSudoRequest,
    replySudo,
  }
})
