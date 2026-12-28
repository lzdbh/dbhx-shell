<script setup lang="ts">
import { onMounted, ref, watch } from 'vue'

import { message } from 'ant-design-vue'

import type { HostMcpMode, McpMode, McpSnippet } from '@/lib/ipc/bindings'
import { clipboardApi, mcpApi } from '@/lib/ipc/client'
import { useMcpStore } from '@/stores/mcp'

const mcp = useMcpStore()
const [messageApi, holder] = message.useMessage()

const MODE_OPTIONS: { value: McpMode, label: string }[] = [
  { value: 'readonly', label: '只读' },
  { value: 'readwrite', label: '读写（危险操作询问）' },
  { value: 'full', label: '完全控制' },
]
const HOST_MODE_OPTIONS: { value: HostMcpMode, label: string }[] = [
  { value: 'inherit', label: '继承全局' },
  { value: 'readonly', label: '只读' },
  { value: 'readwrite', label: '读写（危险操作询问）' },
  { value: 'full', label: '完全控制' },
]
const CLIENT_OPTIONS = [
  { value: 'qoder', label: 'Qoder' },
  { value: 'workbuddy', label: 'WorkBuddy' },
  { value: 'trae', label: 'Trae' },
  { value: 'opencode', label: 'OpenCode' },
  { value: 'generic', label: '通用 JSON' },
]

const snippetClient = ref('qoder')
const snippet = ref<McpSnippet | null>(null)
const busy = ref(false)

function modeLabel(mode: McpMode | null | undefined): string {
  return MODE_OPTIONS.find(o => o.value === mode)?.label ?? '未开通'
}

async function act(fn: () => Promise<boolean>, okText?: string): Promise<void> {
  busy.value = true
  try {
    if (await fn()) {
      if (okText) messageApi.success(okText)
    } else if (mcp.error) {
      messageApi.error(mcp.error)
    }
  } finally {
    busy.value = false
  }
}

function toggleEnabled(checked: boolean): void {
  void act(() => mcp.setEnabled(checked), checked ? '已开启 MCP 服务' : '已关闭 MCP 服务')
}

function changeMode(mode: McpMode): void {
  void act(() => mcp.setGlobalMode(mode))
}

function onModeChange(value: unknown): void {
  if (value === 'readonly' || value === 'readwrite' || value === 'full') changeMode(value)
}

function onHostModeChange(hostId: string, value: unknown): void {
  if (value === 'inherit' || value === 'readonly' || value === 'readwrite' || value === 'full') {
    changeHost(hostId, true, value)
  }
}

function toggleAutoLaunch(checked: boolean): void {
  void act(() => mcp.setAutoLaunch(checked))
}

function changeHost(hostId: string, enabled: boolean, mode: HostMcpMode): void {
  void act(() => mcp.setHostPolicy(hostId, enabled, mode), enabled ? '已更新该主机的 MCP 权限' : '已关闭该主机的 MCP 权限')
}

function resetToken(): void {
  void act(() => mcp.resetToken(), '已重置令牌，已连接的客户端需重启')
}

async function loadSnippet(): Promise<void> {
  try {
    snippet.value = await mcpApi.configSnippet(snippetClient.value)
  } catch {
    snippet.value = null
  }
}

async function copySnippet(): Promise<void> {
  if (!snippet.value) return
  try {
    await clipboardApi.write(snippet.value.config_json)
    messageApi.success('已复制配置片段')
  } catch (e) {
    messageApi.error(e instanceof Error ? e.message : '复制失败')
  }
}

watch(snippetClient, () => { void loadSnippet() })

onMounted(async () => {
  await mcp.refresh()
  await loadSnippet()
})
</script>

<template>
  <div class="mcp">
    <holder />
    <a-alert
      v-if="mcp.status?.locked"
      message="应用已锁定"
      description="解锁前除 dbhx_status 外的 MCP 工具调用都会被拒绝。"
      type="warning"
      show-icon
      style="margin-bottom: 10px"
    />
    <a-alert
      v-if="mcp.error"
      :message="mcp.error"
      type="error"
      show-icon
      style="margin-bottom: 10px"
    />

    <div class="card">
      <div class="card-body">
        <div class="row">
          <div class="row-main">
            <div class="row-label">
              启用 MCP 服务
            </div>
            <div class="row-hint">
              默认关闭。开启后只在本机管道（Windows）或 Unix socket 上监听，不开 TCP 端口；令牌保存在 mcp.json（不进 vault、不云同步）
            </div>
          </div>
          <div class="row-ctl">
            <a-switch
              :checked="mcp.status?.enabled ?? false"
              :loading="busy"
              @change="(v: boolean | string | number) => toggleEnabled(Boolean(v))"
            />
          </div>
        </div>
        <div class="row">
          <div class="row-main">
            <div class="row-label">
              全局权限档位
            </div>
            <div class="row-hint">
              只读：仅发现与读取文件；读写：写入允许，危险操作在应用内弹窗确认；完全控制：全部放行（锁屏与主机密钥确认仍生效）
            </div>
          </div>
          <div class="row-ctl">
            <a-select
              :value="mcp.status?.global_mode"
              size="small"
              class="ctl-wide"
              :options="MODE_OPTIONS"
              :disabled="!mcp.status?.enabled || busy"
              @change="onModeChange"
            />
          </div>
        </div>
        <div class="row">
          <div class="row-main">
            <div class="row-label">
              自动拉起应用
            </div>
            <div class="row-hint">
              AI 工具调用时若 dbhx shell 未运行，适配器会自动启动应用并等待本地端点就绪
            </div>
          </div>
          <div class="row-ctl">
            <a-switch
              :checked="mcp.status?.auto_launch ?? true"
              :loading="busy"
              @change="(v: boolean | string | number) => toggleAutoLaunch(Boolean(v))"
            />
          </div>
        </div>
        <div class="row">
          <div class="row-main">
            <div class="row-label">
              访问令牌
            </div>
            <div class="row-hint">
              {{ mcp.status?.token_set ? '已生成（不显示内容）；重置后已连接的客户端会断开，需重启客户端' : '尚未生成（开启服务时生成）' }}
            </div>
          </div>
          <div class="row-ctl">
            <a-button
              size="small"
              :disabled="!mcp.status?.enabled || busy"
              @click="resetToken"
            >
              重置令牌
            </a-button>
          </div>
        </div>
        <div class="row">
          <div class="row-main">
            <div class="row-label">
              本地端点
            </div>
            <div class="row-hint mono">
              {{ mcp.status?.endpoint ?? '—' }}
            </div>
          </div>
          <div class="row-ctl">
            <span class="state">{{ mcp.status?.connected_clients ?? 0 }} 个已连接客户端</span>
          </div>
        </div>
        <div class="row">
          <div class="row-main">
            <div class="row-label">
              审计日志
            </div>
            <div class="row-hint mono">
              {{ mcp.status?.audit_path ?? '—' }}
            </div>
          </div>
        </div>
      </div>
    </div>

    <div class="card">
      <div class="card-head">
        主机授权
        <span class="head-ctl">
          <a-button size="small" type="text" :loading="mcp.loading" @click="void mcp.refresh()">
            刷新
          </a-button>
        </span>
      </div>
      <div v-if="!(mcp.status?.hosts.length)" class="empty">
        还没有已保存的主机
      </div>
      <div v-for="host in mcp.status?.hosts ?? []" :key="host.host_id" class="row">
        <div class="row-main">
          <div class="row-label">
            {{ host.label }}
            <span class="muted">{{ host.endpoint }}</span>
          </div>
          <div class="row-hint">
            生效档位：{{ host.enabled ? modeLabel(host.effective_mode) : '未开通' }}
          </div>
        </div>
        <div class="row-ctl">
          <a-select
            :value="host.mode"
            size="small"
            class="ctl-wide"
            :options="HOST_MODE_OPTIONS"
            :disabled="!host.enabled || !mcp.status?.enabled || busy"
            @change="(v: unknown) => onHostModeChange(host.host_id, v)"
          />
          <a-switch
            :checked="host.enabled"
            :disabled="!mcp.status?.enabled || busy"
            @change="(v: boolean | string | number) => changeHost(host.host_id, Boolean(v), host.mode)"
          />
        </div>
      </div>
      <div class="row-note">
        未开通的主机对 AI 工具完全不可见；单个主机可选择不同档位覆盖全局设置。
      </div>
    </div>

    <div class="card">
      <div class="card-head">
        客户端配置
        <span class="head-ctl">
          <a-select v-model:value="snippetClient" size="small" class="ctl-mid" :options="CLIENT_OPTIONS" />
        </span>
      </div>
      <div class="row">
        <div class="row-main">
          <div class="row-hint">
            把配置加入对应客户端并重启客户端；命令指向随应用安装的 <code>dbhx-mcp-adapter</code> 适配器（Node MCP 适配器），令牌由适配器从本机 mcp.json 读取。
          </div>
        </div>
      </div>
      <pre class="code">{{ snippet?.config_json ?? '加载中…' }}</pre>
      <div class="edit-actions">
        <a-button size="small" type="primary" :disabled="!snippet" @click="copySnippet">
          复制配置
        </a-button>
        <span class="row-hint">{{ snippet?.note }}</span>
      </div>
    </div>
  </div>
</template>

<style scoped>
.mcp {
  display: flex;
  flex-direction: column;
  gap: 12px;
}

.card {
  border: 1px solid var(--line);
  border-radius: var(--radius-lg);
  background: var(--bg-raised);
  overflow: hidden;
}

.card-head {
  display: flex;
  align-items: center;
  gap: 8px;
  padding: 8px 10px 8px 14px;
  border-bottom: 1px solid var(--line);
  font-size: 13px;
  font-weight: 600;
  color: var(--text-2);
}

.head-ctl {
  margin-left: auto;
  display: flex;
  align-items: center;
  font-weight: 400;
}

.card-body > * + * {
  border-top: 1px solid var(--line);
}

.card .row + .row {
  border-top: 1px solid var(--line);
}

.row {
  display: flex;
  align-items: center;
  gap: 16px;
  padding: 12px 14px;
}

.row-main {
  flex: 1;
  min-width: 0;
}

.row-label {
  font-size: 13px;
  color: var(--text-1);
}

.row-hint {
  margin-top: 2px;
  font-size: 12px;
  color: var(--text-3);
  line-height: 1.6;
}

.row-ctl {
  flex: none;
  display: flex;
  align-items: center;
  gap: 8px;
}

.ctl-wide {
  width: 190px;
}

.ctl-mid {
  width: 130px;
}

.mono {
  font-family: ui-monospace, Menlo, Consolas, monospace;
  word-break: break-all;
}

.muted {
  margin-left: 6px;
  font-size: 12px;
  color: var(--text-3);
}

.state {
  font-size: 12px;
  color: var(--text-2);
}

.empty {
  margin: 0;
  padding: 14px;
  font-size: 12px;
  color: var(--text-3);
}

.row-note {
  margin: 0;
  padding: 0 14px 12px;
  font-size: 12px;
  color: var(--text-3);
}

.code {
  margin: 0;
  padding: 10px 14px;
  border-top: 1px solid var(--line);
  background: var(--bg-surface);
  font-family: ui-monospace, Menlo, Consolas, monospace;
  font-size: 12px;
  line-height: 1.6;
  white-space: pre-wrap;
  word-break: break-all;
  color: var(--text-2);
  max-height: 220px;
  overflow: auto;
}

.edit-actions {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 10px 14px;
  border-top: 1px solid var(--line);
}
</style>
