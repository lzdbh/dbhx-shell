import { computed, ref } from 'vue'

import { defineStore } from 'pinia'

import type { UpdateCheck, UpdateProgress } from '../lib/ipc/bindings'
import { updateApi } from '../lib/ipc/client'
import { describeIpcError, normalizeIpcError } from '../lib/ipc/errors'

/**
 * 在线更新的前端门面。
 *
 * 安装进度不走命令返回值：Windows 上安装器会直接结束进程，那个 `await` 永远不会
 * 有结果。所以「下载到哪了」只从 `update-progress` 事件来，`finished` 为真就说明
 * 包已下完、安装器正在拉起，界面到这里为止。
 */
export const useUpdateStore = defineStore('update', () => {
  const version = ref('')
  const checking = ref(false)
  const installing = ref(false)
  const info = ref<UpdateCheck | null>(null)
  const downloaded = ref(0)
  const total = ref<number | null>(null)
  const finished = ref(false)
  const error = ref<string | null>(null)
  /** 设置页据此切到「关于」；每次请求自增，重复点通知也能再切一次。 */
  const aboutRequest = ref(0)
  /** 抽屉可能还没挂载（首次打开前），请求先存着，挂载时消费。 */
  const aboutPending = ref(false)

  const available = computed(() => info.value?.available ?? null)

  const percent = computed<number | null>(() => {
    if (total.value === null || total.value <= 0) return null
    return Math.min(100, Math.round(downloaded.value / total.value * 100))
  })

  async function loadVersion(): Promise<void> {
    if (version.value) return
    try {
      version.value = await updateApi.version()
    } catch {
      // 版本号取不到不该挡住设置页，其余功能与它无关
    }
  }

  /**
   * 查一次。返回是否有新版本。
   *
   * `silent` 给启动后的自动检查用：离线或代理不通是常态，失败不该在「关于」里
   * 留下一行红字，等用户主动点「检查更新」时再报。
   */
  async function check(silent = false): Promise<boolean> {
    if (checking.value || installing.value) return false
    checking.value = true
    if (!silent) error.value = null
    try {
      info.value = await updateApi.check()
      return info.value.available !== null
    } catch (err) {
      if (!silent) error.value = describeIpcError(normalizeIpcError(err))
      return false
    } finally {
      checking.value = false
    }
  }

  async function install(): Promise<void> {
    if (installing.value) return
    error.value = null
    installing.value = true
    downloaded.value = 0
    total.value = null
    finished.value = false
    try {
      await updateApi.install()
      // 正常情况下走不到这里：Windows 进程已退出，macOS/Linux 正在重启
    } catch (err) {
      error.value = describeIpcError(normalizeIpcError(err))
      installing.value = false
    }
  }

  function onProgress(payload: UpdateProgress): void {
    installing.value = true
    downloaded.value = payload.downloaded
    if (payload.total !== null) total.value = payload.total
    finished.value = payload.finished
  }

  function requestAbout(): void {
    aboutRequest.value += 1
    aboutPending.value = true
  }

  /** 消费一次「打开关于」请求；返回是否消费到了。 */
  function takeAbout(): boolean {
    if (!aboutPending.value) return false
    aboutPending.value = false
    return true
  }

  return {
    version,
    checking,
    installing,
    info,
    downloaded,
    total,
    finished,
    error,
    aboutRequest,
    available,
    percent,
    loadVersion,
    check,
    install,
    onProgress,
    requestAbout,
    takeAbout,
  }
})