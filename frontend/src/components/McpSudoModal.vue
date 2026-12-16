<script setup lang="ts">
import { onBeforeUnmount, ref, watch } from 'vue'

import { message } from 'ant-design-vue'

import { useMcpStore } from '@/stores/mcp'

const mcp = useMcpStore()
const [messageApi, holder] = message.useMessage()
const password = ref('')
const countdown = ref(60)
let timer: number | undefined

const TOOL_LABELS: Record<string, string> = {
  dbhx_exec: '以 sudo 执行命令（dbhx_exec）',
  dbhx_sftp_list: '以 sudo 列出远端目录',
  dbhx_sftp_stat: '以 sudo 查看远端路径',
  dbhx_sftp_read: '以 sudo 读取远端文件',
  dbhx_sftp_write: '以 sudo 写入远端文件',
  dbhx_sftp_mkdir: '以 sudo 创建远端目录',
  dbhx_sftp_rename: '以 sudo 重命名远端文件',
  dbhx_sftp_remove: '以 sudo 删除远端文件',
  dbhx_upload: '以 sudo 上传文件',
  dbhx_download: '以 sudo 下载文件',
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

watch(() => mcp.currentSudo, async current => {
  clearTimer()
  password.value = ''
  if (!current) return
  countdown.value = 60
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
      password.value = ''
      void mcp.replySudo(null)
    }
  }, 1000)
}, { immediate: true })

onBeforeUnmount(clearTimer)

async function submit(): Promise<void> {
  const pw = password.value
  if (!pw) {
    messageApi.warning('请输入当前 SSH 登录用户的 sudo 口令')
    return
  }
  password.value = ''
  clearTimer()
  await mcp.replySudo(pw)
}

async function deny(): Promise<void> {
  password.value = ''
  clearTimer()
  await mcp.replySudo(null)
}
</script>

<template>
  <a-modal
    v-if="mcp.currentSudo"
    :open="true"
    title="AI 工具请求 sudo 提权"
    :mask-closable="false"
  >
    <holder />
    <a-alert
      :message="mcp.currentSudo.reason"
      type="warning"
      show-icon
    />
    <a-descriptions :column="1" size="small" bordered style="margin-top: 12px">
      <a-descriptions-item label="客户端">
        {{ mcp.currentSudo.client }}
      </a-descriptions-item>
      <a-descriptions-item label="主机">
        {{ mcp.currentSudo.host_label }}
      </a-descriptions-item>
      <a-descriptions-item label="操作">
        {{ toolLabel(mcp.currentSudo.tool) }}
      </a-descriptions-item>
      <a-descriptions-item label="提权用户">
        {{ mcp.currentSudo.sudo_user }}
      </a-descriptions-item>
      <a-descriptions-item label="内容">
        <span class="mono">{{ mcp.currentSudo.summary }}</span>
      </a-descriptions-item>
    </a-descriptions>
    <a-input-password
      v-model:value="password"
      style="margin-top: 12px"
      placeholder="当前 SSH 登录用户的 sudo 口令"
      autocomplete="off"
      @press-enter="void submit()"
    />
    <p class="hint">
      口令只用于本次提权（sudo -k -A，askpass 临时文件用后即删），不写入 vault、日志或审计；{{ countdown }} 秒内未处理将自动拒绝。
    </p>
    <template #footer>
      <a-button @click="void deny()">
        拒绝
      </a-button>
      <a-button type="primary" danger :disabled="!password" @click="void submit()">
        允许并提权
      </a-button>
    </template>
  </a-modal>
</template>

<style scoped>
.mono {
  font-family: ui-monospace, Menlo, Consolas, monospace;
  word-break: break-all;
}

.hint {
  margin: 8px 0 0;
  font-size: 12px;
  color: var(--text-2);
  line-height: 1.6;
}
</style>
