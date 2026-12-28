import { Server } from '@modelcontextprotocol/sdk/server/index.js'
import { StdioServerTransport } from '@modelcontextprotocol/sdk/server/stdio.js'
import { CallToolRequestSchema, ListToolsRequestSchema } from '@modelcontextprotocol/sdk/types.js'
import type { CallToolResult, Tool } from '@modelcontextprotocol/sdk/types.js'

import type { RpcClient } from './rpc'

export interface ServerInfo {
  name: string
  version: string
}

const INSTRUCTIONS =
  'dbhx shell MCP：先调用 dbhx_hosts_list 获取已开通主机与 host_id。所有操作受应用锁与主机权限档位约束；危险操作与 sudo 提权可能在 dbhx shell 窗口内弹窗请求确认，请提示用户查看该窗口。'

/** 创建 MCP Server：协议（initialize/版本协商/通知）由官方 SDK 处理，工具目录与执行转发给 Rust RPC。 */
export function createMcpServer(rpc: Pick<RpcClient, 'request'>, info: ServerInfo): Server {
  const server = new Server(info, {
    capabilities: { tools: { listChanged: false } },
    instructions: INSTRUCTIONS,
  })

  server.setRequestHandler(ListToolsRequestSchema, async () => {
    const result = await rpc.request<{ tools: Tool[] }>('tools/list', {})
    return { tools: result.tools }
  })

  server.setRequestHandler(CallToolRequestSchema, async request => {
    const client = server.getClientVersion()
    try {
      const result = await rpc.request<CallToolResult>('tools/call', {
        name: request.params.name,
        arguments: request.params.arguments ?? {},
        clientInfo: client ? { name: client.name, version: client.version } : undefined,
      })
      return result
    } catch (err) {
      const message = err instanceof Error ? err.message : String(err)
      return {
        content: [
          {
            type: 'text',
            text: JSON.stringify({ error: { code: 'transport', message, retryable: true } }),
          },
        ],
        isError: true,
      }
    }
  })

  return server
}

/** 走 stdio 接入当前 MCP 客户端（stdout 只允许协议帧，日志一律 stderr）。 */
export async function runStdio(rpc: Pick<RpcClient, 'request'>, info: ServerInfo): Promise<void> {
  const server = createMcpServer(rpc, info)
  const transport = new StdioServerTransport()
  await server.connect(transport)
}
