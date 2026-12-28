import { loadConfig, resolveDataDir, resolveEndpoint, resolveMainExe } from './config'
import { runErrorRelay } from './error-relay'
import { connectWithLaunch } from './launch'
import { runStdio } from './server'
import { VERSION } from './version'

async function main(): Promise<void> {
  const dataDir = resolveDataDir()
  const cfg = loadConfig(dataDir)
  if (!cfg.enabled) {
    await runErrorRelay(
      'dbhx shell 的 MCP 服务未开启：请在 dbhx shell 的 设置 → MCP 中开启服务并开通主机权限，然后重启此客户端。',
    )
    return
  }
  if (!cfg.token) {
    await runErrorRelay('dbhx shell 的 MCP 令牌缺失：请在 dbhx shell 设置 → MCP 中重置令牌。')
    return
  }

  const endpoint = resolveEndpoint()
  let rpc
  try {
    rpc = await connectWithLaunch({
      endpoint,
      token: cfg.token,
      autoLaunch: cfg.autoLaunch,
      mainExe: resolveMainExe(),
      log: message => process.stderr.write(`dbhx-mcp-adapter: ${message}\n`),
    })
  } catch (err) {
    await runErrorRelay(
      `无法连接 dbhx shell 的本地端点（${endpoint}）：${err instanceof Error ? err.message : String(err)}`,
    )
    return
  }

  process.stderr.write(`dbhx-mcp-adapter v${VERSION}: 已连接 ${endpoint}\n`)
  await runStdio(rpc, { name: 'dbhx-shell', version: VERSION })
}

main().catch(err => {
  process.stderr.write(`dbhx-mcp-adapter: 启动失败：${err instanceof Error ? (err.stack ?? err.message) : String(err)}\n`)
  process.exit(1)
})
