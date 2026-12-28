import net from 'node:net'

/** 内部 Tool RPC 的传输错误（连接/握手/超时），与工具业务错误区分。 */
export class RpcTransportError extends Error {
  constructor(message: string) {
    super(message)
    this.name = 'RpcTransportError'
  }
}

interface Pending {
  resolve: (value: unknown) => void
  reject: (err: Error) => void
  timer: NodeJS.Timeout
}

const REQUEST_TIMEOUT_MS = 660_000

/**
 * 连接 Rust 主进程的本地 Tool RPC：
 * - 首行 `{"method":"hello","params":{"token":"..."}}` 握手，回 `{"ok":true}`；
 * - 之后每行是 `{jsonrpc:"2.0", id, method, params}` 请求，响应按 id 配对（可乱序）。
 */
export class RpcClient {
  private socket: net.Socket | null = null
  private buffer = ''
  private nextId = 1
  private handshake = true
  private closed = true
  private lineQueue: string[] = []
  private lineWaiters: Array<(line: string) => void> = []
  private pending = new Map<number, Pending>()

  constructor(
    private readonly endpoint: string,
    private readonly token: string,
  ) {}

  async connect(timeoutMs = 1500): Promise<void> {
    await new Promise<void>((resolve, reject) => {
      const socket = net.createConnection(this.endpoint)
      const timer = setTimeout(() => {
        socket.destroy()
        reject(new RpcTransportError('连接本地端点超时'))
      }, timeoutMs)
      socket.once('connect', () => {
        clearTimeout(timer)
        this.socket = socket
        this.closed = false
        this.handshake = true
        this.buffer = ''
        this.lineQueue = []
        socket.setEncoding('utf8')
        socket.on('data', (chunk: string | Buffer) => this.onData(String(chunk)))
        socket.on('error', err => this.failAll(new RpcTransportError(`本地端点错误：${err.message}`)))
        socket.on('close', () => this.failAll(new RpcTransportError('本地端点连接已关闭')))
        resolve()
      })
      socket.once('error', err => {
        clearTimeout(timer)
        socket.destroy()
        reject(new RpcTransportError(`无法连接本地端点：${err.message}`))
      })
    })

    try {
      await this.writeLine(JSON.stringify({ method: 'hello', params: { token: this.token } }))
      const ackLine = await this.readLine(5000)
      let ack: unknown
      try {
        ack = JSON.parse(ackLine)
      } catch {
        throw new RpcTransportError('本地端点握手响应无法解析')
      }
      const ok = typeof ack === 'object' && ack !== null && (ack as { ok?: unknown }).ok === true
      if (!ok) throw new RpcTransportError('MCP 令牌无效或已在应用内重置')
      this.handshake = false
    } catch (err) {
      this.close()
      throw err
    }
  }

  async request<T = unknown>(method: string, params: unknown): Promise<T> {
    if (!this.socket || this.closed || this.handshake) {
      throw new RpcTransportError('未连接到 dbhx shell')
    }
    const id = this.nextId++
    const payload = JSON.stringify({ jsonrpc: '2.0', id, method, params })
    const promise = new Promise<unknown>((resolve, reject) => {
      const timer = setTimeout(() => {
        this.pending.delete(id)
        reject(new RpcTransportError(`等待 ${method} 响应超时`))
      }, REQUEST_TIMEOUT_MS)
      this.pending.set(id, { resolve, reject, timer })
    })
    try {
      await this.writeLine(payload)
    } catch (err) {
      const entry = this.pending.get(id)
      if (entry) {
        clearTimeout(entry.timer)
        this.pending.delete(id)
      }
      throw err
    }
    return promise as Promise<T>
  }

  close(): void {
    this.closed = true
    this.socket?.destroy()
    this.socket = null
    this.failAll(new RpcTransportError('连接已关闭'))
  }

  private onData(chunk: string): void {
    this.buffer += chunk
    let idx = this.buffer.indexOf('\n')
    while (idx >= 0) {
      const line = this.buffer.slice(0, idx).trim()
      this.buffer = this.buffer.slice(idx + 1)
      if (line.length > 0) this.onLine(line)
      idx = this.buffer.indexOf('\n')
    }
  }

  private onLine(line: string): void {
    if (this.handshake) {
      const waiter = this.lineWaiters.shift()
      if (waiter) waiter(line)
      else this.lineQueue.push(line)
      return
    }
    let msg: { id?: unknown; result?: unknown; error?: { code?: number; message?: string } }
    try {
      msg = JSON.parse(line)
    } catch {
      return
    }
    if (typeof msg.id !== 'number') return
    const entry = this.pending.get(msg.id)
    if (!entry) return
    this.pending.delete(msg.id)
    clearTimeout(entry.timer)
    if (msg.error) {
      entry.reject(new RpcTransportError(msg.error.message ?? `RPC 错误 ${msg.error.code ?? ''}`))
    } else {
      entry.resolve(msg.result)
    }
  }

  private readLine(timeoutMs: number): Promise<string> {
    const ready = this.lineQueue.shift()
    if (ready !== undefined) return Promise.resolve(ready)
    return new Promise<string>((resolve, reject) => {
      const timer = setTimeout(() => {
        const at = this.lineWaiters.indexOf(waiter)
        if (at >= 0) this.lineWaiters.splice(at, 1)
        reject(new RpcTransportError('等待握手响应超时'))
      }, timeoutMs)
      const waiter = (line: string) => {
        clearTimeout(timer)
        resolve(line)
      }
      this.lineWaiters.push(waiter)
    })
  }

  private async writeLine(line: string): Promise<void> {
    const socket = this.socket
    if (!socket || this.closed) throw new RpcTransportError('未连接到 dbhx shell')
    await new Promise<void>((resolve, reject) => {
      socket.write(`${line}\n`, err => (err ? reject(new RpcTransportError(`写入失败：${err.message}`)) : resolve()))
    })
  }

  private failAll(err: Error): void {
    this.closed = true
    for (const [id, entry] of this.pending) {
      clearTimeout(entry.timer)
      this.pending.delete(id)
      entry.reject(err)
    }
    for (const waiter of this.lineWaiters.splice(0)) {
      waiter('')
    }
  }
}
