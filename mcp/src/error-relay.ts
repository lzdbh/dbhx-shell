import { createInterface } from 'node:readline'

/**
 * 连不上/未开启时的兜底：继续按 MCP stdio 行协议读 stdin，对每条带 id 的请求回可读的
 * JSON-RPC error，让客户端 UI 能看到原因而不是一句「服务器启动失败」。
 */
export function runErrorRelay(message: string): Promise<void> {
  process.stderr.write(`dbhx-mcp-adapter: ${message}\n`)
  return new Promise<void>(resolve => {
    const rl = createInterface({ input: process.stdin })
    rl.on('line', line => {
      let parsed: { id?: unknown }
      try {
        parsed = JSON.parse(line) as { id?: unknown }
      } catch {
        return
      }
      if (parsed && typeof parsed === 'object' && 'id' in parsed && parsed.id !== null && parsed.id !== undefined) {
        process.stdout.write(
          `${JSON.stringify({ jsonrpc: '2.0', id: parsed.id, error: { code: -32000, message } })}\n`,
        )
      }
    })
    rl.on('close', () => resolve())
  })
}
