import { describe, expect, test } from 'bun:test'
import fs from 'node:fs'
import os from 'node:os'
import path from 'node:path'

import { loadConfig, resolveDataDir, resolveEndpoint, resolveMainExe } from './config'
import { VERSION } from './version'

describe('config', () => {
  test('data dir mirrors Rust on each platform', () => {
    expect(resolveDataDir({ platform: 'win32', env: { APPDATA: 'C:\\Users\\me\\AppData\\Roaming' } })).toBe(
      'C:\\Users\\me\\AppData\\Roaming\\com.dbhx.shell',
    )
    expect(resolveDataDir({ platform: 'darwin', env: { HOME: '/Users/me' } })).toBe(
      '/Users/me/Library/Application Support/com.dbhx.shell',
    )
    expect(resolveDataDir({ platform: 'linux', env: { HOME: '/home/me' } })).toBe('/home/me/.config/com.dbhx.shell')
    expect(resolveDataDir({ platform: 'linux', env: { HOME: '/home/me', XDG_CONFIG_HOME: '/x' } })).toBe(
      '/x/com.dbhx.shell',
    )
    expect(resolveDataDir({ platform: 'linux', env: { DBHX_MCP_DATA_DIR: 'C:/tmp/mcp' } })).toBe('C:/tmp/mcp')
  })

  test('endpoint mirrors Rust and supports override', () => {
    expect(resolveEndpoint({ platform: 'win32', env: {} })).toBe('\\\\.\\pipe\\dbhx-shell-mcp')
    expect(resolveEndpoint({ platform: 'linux', env: { HOME: '/home/me' } })).toBe('/home/me/.config/com.dbhx.shell/mcp.sock')
    expect(resolveEndpoint({ platform: 'win32', env: { DBHX_MCP_ENDPOINT: '\\\\.\\pipe\\custom' } })).toBe(
      '\\\\.\\pipe\\custom',
    )
  })

  test('main exe is sibling of adapter and overridable', () => {
    expect(resolveMainExe({ platform: 'win32', env: {}, execPath: 'C:\\Program Files\\DbhxShell\\dbhx-mcp-adapter.exe' })).toBe(
      'C:\\Program Files\\DbhxShell\\dbhx-shell.exe',
    )
    expect(resolveMainExe({ platform: 'linux', env: {}, execPath: '/usr/bin/dbhx-mcp-adapter' })).toBe('/usr/bin/dbhx-shell')
    expect(resolveMainExe({ platform: 'linux', env: { DBHX_MAIN_EXE: '/opt/dbhx-shell' }, execPath: '/usr/bin/x' })).toBe(
      '/opt/dbhx-shell',
    )
  })

  test('loadConfig reads mcp.json and defaults safely', () => {
    const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'dbhx-mcp-cfg-'))
    try {
      expect(loadConfig(dir)).toEqual({ enabled: false, autoLaunch: true, token: '' })
      fs.writeFileSync(
        path.join(dir, 'mcp.json'),
        JSON.stringify({ enabled: true, global_mode: 'readonly', auto_launch: false, token: 'tok', hosts: {} }),
      )
      expect(loadConfig(dir)).toEqual({ enabled: true, autoLaunch: false, token: 'tok', globalMode: 'readonly' })
      fs.writeFileSync(path.join(dir, 'mcp.json'), '{bad json')
      expect(loadConfig(dir).enabled).toBe(false)
    } finally {
      fs.rmSync(dir, { recursive: true, force: true })
    }
  })

  test('adapter version stays in sync with package.json', () => {
    const pkg = JSON.parse(fs.readFileSync(path.join(import.meta.dir, '..', 'package.json'), 'utf8')) as { version: string }
    expect(VERSION).toBe(pkg.version)
  })
})
