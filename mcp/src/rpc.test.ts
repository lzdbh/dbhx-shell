import { afterEach, describe, expect, test } from 'bun:test'
import fs from 'node:fs'
import net from 'node:net'
import os from 'node:os'
import path from 'node:path'

import { RpcClient, RpcTransportError } from './rpc'

let counter = 0

function uniqueEndpoint(): string {
  counter += 1
  const tag = `dbhx-mcp-rpc-test-${process.pid}-${Date.now()}-${counter}`
  if (process.platform === 'win32') return `\\\\.\\pipe\\${tag}`
  return path.join(os.tmpdir(), `${tag}.sock`)
}

interface MockServer {
  endpoint: string
  close: () => Promise<void>
  received: string[]
}

function startMockServer(token: string): Promise<MockServer> {
  const endpoint = uniqueEndpoint()
  if (process.platform !== 'win32') {
    try {
      fs.unlinkSync(endpoint)
    } catch {
      // 不存在
    }
  }
  const received: string[] = []
  const sockets = new Set<net.Socket>()
  const server = net.createServer(socket => {
    sockets.add(socket)
    let buffer = ''
    let authed = false
    socket.setEncoding('utf8')
    socket.on('data', (chunk: string) => {
      buffer += chunk
      let idx = buffer.indexOf('\n')
      while (idx >= 0) {
        const line = buffer.slice(0, idx).trim()
        buffer = buffer.slice(idx + 1)
        if (line.length > 0) handle(line)
        idx = buffer.indexOf('\n')
      }
    })
    socket.on('close', () => sockets.delete(socket))

    function handle(line: string): void {
      if (!authed) {
        const msg = JSON.parse(line) as { method?: string; params?: { token?: string } }
        if (msg.method !== 'hello' || msg.params?.token !== token) {
          socket.write('{"ok":false,"error":"unauthorized"}\n')
          socket.end()
          return
        }
        authed = true
        socket.write('{"ok":true}\n')
        return
      }
      received.push(line)
      const msg = JSON.parse(line) as { id?: number; method?: string; params?: unknown }
      if (typeof msg.id !== 'number') return
      if (msg.method === 'tools/list') {
        socket.write(
          `${JSON.stringify({
            jsonrpc: '2.0',
            id: msg.id,
            result: { tools: [{ name: 'dbhx_status', description: 'x', inputSchema: { type: 'object', properties: {} } }] },
          })}\n`,
        )
        return
      }
      if (msg.method === 'tools/call') {
        socket.write(
          `${JSON.stringify({
            jsonrpc: '2.0',
            id: msg.id,
            result: { content: [{ type: 'text', text: JSON.stringify(msg.params) }], isError: false },
          })}\n`,
        )
        return
      }
      socket.write(`${JSON.stringify({ jsonrpc: '2.0', id: msg.id, error: { code: -32601, message: '未知方法' } })}\n`)
    }
  })
  return new Promise((resolve, reject) => {
    server.once('error', reject)
    server.listen(endpoint, () => {
      resolve({
        endpoint,
        received,
        close: () =>
          new Promise<void>(res => {
            for (const socket of sockets) socket.destroy()
            server.close(() => {
              if (process.platform !== 'win32') {
                try {
                  fs.unlinkSync(endpoint)
                } catch {
                  // 忽略
                }
              }
              res()
            })
          }),
      })
    })
  })
}

describe('RpcClient', () => {
  let mock: MockServer | null = null

  afterEach(async () => {
    if (mock) {
      await mock.close()
      mock = null
    }
  })

  test('handshake, tools/list and tools/call round trip', async () => {
    mock = await startMockServer('secret-token')
    const client = new RpcClient(mock.endpoint, 'secret-token')
    await client.connect(1500)
    const listed = await client.request<{ tools: { name: string }[] }>('tools/list', {})
    expect(listed.tools[0].name).toBe('dbhx_status')
    const call = await client.request<{ content: { text: string }[]; isError: boolean }>('tools/call', {
      name: 'dbhx_status',
      arguments: { a: 1 },
      clientInfo: { name: 'qoder-test', version: '1.0' },
    })
    expect(call.isError).toBe(false)
    expect(JSON.parse(call.content[0].text)).toEqual({
      name: 'dbhx_status',
      arguments: { a: 1 },
      clientInfo: { name: 'qoder-test', version: '1.0' },
    })
    expect(mock.received.some(line => line.includes('qoder-test'))).toBe(true)
    client.close()
  })

  test('wrong token is rejected', async () => {
    mock = await startMockServer('secret-token')
    const client = new RpcClient(mock.endpoint, 'wrong')
    await expect(client.connect(1500)).rejects.toThrow('令牌无效')
  })

  test('unknown method surfaces an RPC error', async () => {
    mock = await startMockServer('t')
    const client = new RpcClient(mock.endpoint, 't')
    await client.connect(1500)
    await expect(client.request('nope', {})).rejects.toBeInstanceOf(RpcTransportError)
    client.close()
  })
})
