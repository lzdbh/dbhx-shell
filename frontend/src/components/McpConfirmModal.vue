<script setup lang="ts">
import { onBeforeUnmount, ref, watch } from 'vue'

import { useMcpStore } from '@/stores/mcp'

const mcp = useMcpStore()
const countdown = ref(60)
let timer: number | undefined

const TOOL_LABELS: Record<string, string> = {
  dbhx_exec: '执行命令（dbhx_exec）',
  dbhx_sftp_write: '写入远端文件（dbhx_sftp_write）',
  dbhx_sftp_remove: '删除远端文件（dbhx_sftp_remove）',
  dbhx_sftp_rename: '重命名远端文件（dbhx_sftp_rename）',
  dbhx_upload: '上传文件（dbhx_upload）',
  dbhx_download: '下载文件（dbhx_download）',
}

function toolLabel(tool: string): string {
  return TOOL_LABELS[tool] ?? tool
}

function clearTimer(): void {
  if (timer !== undefined) {
    window.clearInterval(timer)
    timer = undefined
  }
}

watch(() => mcp.currentConfirm, async current => {
  clearTimer()
  if (!current) return
  countdown.value = 60
  // 询问是对当前操作的阻断：把主窗口提到最前，免得用户没看见、60 秒后自动拒绝
  try {
    const { getCurrentWindow } = await import('@tauri-apps/api/window')
    await getCurrentWindow().setFocus()
  } catch {
    // 浏览器预览里没有 Tauri
  }
  timer = window.setInterval(() => {
    countdown.value -= 1
    if (countdown.value <= 0) {
      clearTimer()
      void mcp.replyConfirm(false)
    }
  }, 1000)
}, { immediate: true })

onBeforeUnmount(clearTimer)
</script>

<template>
  <a-modal
    v-if="mcp.currentConfirm"
    :open="true"
    title="AI 工具请求执行操作"
    ok-text="允许一次"
    cancel-text="拒绝"
    :mask-closable="false"
    @ok="void mcp.replyConfirm(true)"
    @cancel="void mcp.replyConfirm(false)"
  >
    <a-alert
      :message="mcp.currentConfirm.reason"
      :description="`客户端「${mcp.currentConfirm.client}」请求在主机上执行操作。确认后本次调用才会继续；${countdown} 秒内未处理将自动拒绝。`"
      type="warning"
      show-icon
    />
    <a-descriptions :column="1" size="small" bordered style="margin-top: 12px">
      <a-descriptions-item label="客户端">
        {{ mcp.currentConfirm.client }}
      </a-descriptions-item>
      <a-descriptions-item label="主机">
        {{ mcp.currentConfirm.host_label }}
      </a-descriptions-item>
      <a-descriptions-item label="操作">
        {{ toolLabel(mcp.currentConfirm.tool) }}
      </a-descriptions-item>
      <a-descriptions-item label="内容">
        <span class="mono">{{ mcp.currentConfirm.summary }}</span>
      </a-descriptions-item>
    </a-descriptions>
  </a-modal>
</template>

<style scoped>
.mono {
  font-family: ui-monospace, Menlo, Consolas, monospace;
  word-break: break-all;
}
</style>
