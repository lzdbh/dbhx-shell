import { describe, expect, test } from 'bun:test'
import { Client } from '@modelcontextprotocol/sdk/client/index.js'
import { InMemoryTransport } from '@modelcontextprotocol/sdk/inMemory.js'
import type { CallToolResult, Tool } from '@modelcontextprotocol/sdk/types.js'

import type { RpcClient } from './rpc'
import { createMcpServer } from './server'

function mockRpc(options?: { rejectCall?: boolean }) {
  const calls: { method: string; params: unknown }[] = []
  const request = async <T = unknown>(method: string, params: unknown): Promise<T> => {
    calls.push({ method, params })
    if (method === 'tools/list') {
      const tools: Tool[] = [
        {
          name: 'dbhx_status',
          description: '状态',
          inputSchema: { type: 'object', properties: {} },
        },
      ]
      return { tools } as T
    }
    if (method === 'tools/call') {
      if (options?.rejectCall) throw new Error('连接已关闭')
      return {
        content: [{ type: 'text', text: JSON.stringify(params) }],
        isError: false,
      } as CallToolResult as T
    }
    throw new Error(`unknown ${method}`)
  }
  return { rpc: { request } as Pick<RpcClient, 'request'>, calls }
}

async function connected(rpc: Pick<RpcClient, 'request'>) {
  const server = createMcpServer(rpc, { name: 'dbhx-shell', version: 'test' })
  const client = new Client({ name: 'qoder-test', version: '1.0' })
  const [clientTransport, serverTransport] = InMemoryTransport.createLinkedPair()
  await Promise.all([server.connect(serverTransport), client.connect(clientTransport)])
  return { server, client }
}

describe('MCP adapter server', () => {
  test('forwards tools/list and tools/call with clientInfo', async () => {
    const { rpc, calls } = mockRpc()
    const { server, client } = await connected(rpc)
    try {
      const listed = await client.listTools()
      expect(listed.tools.map(t => t.name)).toEqual(['dbhx_status'])
      expect(calls[0].method).toBe('tools/list')

      const result = await client.callTool({ name: 'dbhx_status', arguments: { host_id: 'h1' } })
      expect(result.isError).toBe(false)
      expect(calls[1].method).toBe('tools/call')
      expect(calls[1].params).toEqual({
        name: 'dbhx_status',
        arguments: { host_id: 'h1' },
        clientInfo: { name: 'qoder-test', version: '1.0' },
      })
    } finally {
      await client.close()
      await server.close()
    }
  })

  test('transport failure maps to an isError tool result', async () => {
    const { rpc } = mockRpc({ rejectCall: true })
    const { server, client } = await connected(rpc)
    try {
      const result = await client.callTool({ name: 'dbhx_status', arguments: {} })
      expect(result.isError).toBe(true)
      const text = (result.content as { type: string; text?: string }[])[0]?.text ?? ''
      const payload = JSON.parse(text) as { error: { code: string; retryable: boolean } }
      expect(payload.error.code).toBe('transport')
      expect(payload.error.retryable).toBe(true)
    } finally {
      await client.close()
      await server.close()
    }
  })
})
