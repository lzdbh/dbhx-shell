import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'

/** `mcp.json` 里适配器需要的字段子集（权限配置由 Rust 主进程判定）。 */
export interface AdapterConfig {
  enabled: boolean
  autoLaunch: boolean
  token: string
  globalMode?: string
}

export interface AdapterEnv {
  platform?: NodeJS.Platform
  env?: NodeJS.ProcessEnv
  execPath?: string
}

/**
 * 与 Rust `dbhx-ipc/src/mcp/config.rs` 的 `data_dir()` 保持同一套规则：
 * 适配器无法使用 Tauri 的路径 API，必须自己算出一模一样的数据目录。
 */
export function resolveDataDir(input: AdapterEnv = {}): string {
  const platform = input.platform ?? process.platform
  const env = input.env ?? process.env
  const override = env.DBHX_MCP_DATA_DIR?.trim()
  if (override) return override
  if (platform === 'win32') {
    const appdata = env.APPDATA?.trim()
    if (appdata) return path.win32.join(appdata, 'com.dbhx.shell')
    const profile = env.USERPROFILE?.trim()
    if (profile) return path.win32.join(profile, 'AppData', 'Roaming', 'com.dbhx.shell')
  } else if (platform === 'darwin') {
    const home = env.HOME?.trim()
    if (home) return path.posix.join(home, 'Library', 'Application Support', 'com.dbhx.shell')
  } else {
    const xdg = env.XDG_CONFIG_HOME?.trim()
    if (xdg) return path.posix.join(xdg, 'com.dbhx.shell')
    const home = env.HOME?.trim()
    if (home) return path.posix.join(home, '.config', 'com.dbhx.shell')
  }
  return path.join(os.tmpdir(), 'com.dbhx.shell')
}

/**
 * 与 Rust `config::pipe_name()` / `socket_path()` 对齐：
 * Windows 固定命名管道（可用 DBHX_MCP_ENDPOINT 覆盖），Unix 为数据目录下的 mcp.sock。
 */
export function resolveEndpoint(input: AdapterEnv = {}): string {
  const platform = input.platform ?? process.platform
  const env = input.env ?? process.env
  const override = env.DBHX_MCP_ENDPOINT?.trim()
  if (override) return override
  if (platform === 'win32') return '\\\\.\\pipe\\dbhx-shell-mcp'
  const dir = resolveDataDir({ platform, env }).replace(/\\/g, '/')
  return path.posix.join(dir, 'mcp.sock')
}

/** 主程序（GUI）可执行文件：与适配器同目录；dev/测试可用 DBHX_MAIN_EXE 覆盖。 */
export function resolveMainExe(input: AdapterEnv = {}): string {
  const env = input.env ?? process.env
  const override = env.DBHX_MAIN_EXE?.trim()
  if (override) return override
  const platform = input.platform ?? process.platform
  const execPath = input.execPath ?? process.execPath
  const dir = platform === 'win32' ? path.win32.dirname(execPath) : path.posix.dirname(execPath)
  return platform === 'win32'
    ? path.win32.join(dir, 'dbhx-shell.exe')
    : path.posix.join(dir, 'dbhx-shell')
}

/** 读 mcp.json；文件缺失或损坏一律按「未开启」处理（与 Rust 侧默认一致）。 */
export function loadConfig(dataDir: string): AdapterConfig {
  const cfg: AdapterConfig = { enabled: false, autoLaunch: true, token: '' }
  try {
    const raw = fs.readFileSync(path.join(dataDir, 'mcp.json'), 'utf8')
    const parsed = JSON.parse(raw) as Record<string, unknown>
    cfg.enabled = parsed.enabled === true
    cfg.autoLaunch = parsed.auto_launch !== false
    cfg.token = typeof parsed.token === 'string' ? parsed.token : ''
    if (typeof parsed.global_mode === 'string') cfg.globalMode = parsed.global_mode
  } catch {
    // 缺失/坏 JSON → 默认关闭
  }
  return cfg
}
