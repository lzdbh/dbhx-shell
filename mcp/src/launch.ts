import { spawn } from 'node:child_process'

import { RpcClient } from './rpc'

export interface LaunchOptions {
  endpoint: string
  token: string
  autoLaunch: boolean
  mainExe: string
  log?: (message: string) => void
}

function sleep(ms: number): Promise<void> {
  return new Promise(resolve => setTimeout(resolve, ms))
}

async function tryConnect(endpoint: string, token: string, timeoutMs: number): Promise<RpcClient> {
  const client = new RpcClient(endpoint, token)
  await client.connect(timeoutMs)
  return client
}

/**
 * 连接主进程；连不上且允许自动拉起时启动同目录的 dbhx shell 并轮询等待端点就绪（上限 20 秒）。
 */
export async function connectWithLaunch(opts: LaunchOptions): Promise<RpcClient> {
  let lastErr: unknown
  try {
    return await tryConnect(opts.endpoint, opts.token, 1200)
  } catch (err) {
    lastErr = err
  }
  if (!opts.autoLaunch) throw lastErr

  opts.log?.(`未连接到本地端点，自动启动 dbhx shell：${opts.mainExe}`)
  try {
    const child = spawn(opts.mainExe, [], { detached: true, stdio: 'ignore', windowsHide: false })
    child.unref()
  } catch (err) {
    throw new Error(`无法启动 dbhx shell：${(err as Error).message}`)
  }

  const deadline = Date.now() + 20_000
  while (Date.now() < deadline) {
    await sleep(300)
    try {
      return await tryConnect(opts.endpoint, opts.token, 1200)
    } catch (err) {
      lastErr = err
    }
  }
  throw new Error(`已尝试启动 dbhx shell，但等待本地端点超时：${(lastErr as Error)?.message ?? ''}`)
}
