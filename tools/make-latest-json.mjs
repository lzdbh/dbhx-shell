#!/usr/bin/env node
// 由 release 产物生成 Tauri updater 的 latest.json。
//
// 平台键与 Tauri 的默认 `$target-$arch` 对齐；macOS 的 universal 包同时挂到
// darwin-x86_64 与 darwin-aarch64 两个键上。签名直接读 `.sig` 文件内容，
// 不是路径——updater 只认签名正文。
//
// 用法：
//   node tools/make-latest-json.mjs --dir dist-artifacts --version 0.3.0 \
//     --tag v0.3.0 --repo lzdbh/dbhx-shell [--notes-file notes.md] [--out latest.json]

import { existsSync, readFileSync, readdirSync, statSync, writeFileSync } from 'node:fs'
import { join, resolve } from 'node:path'

function fail(message) {
  console.error(`make-latest-json: ${message}`)
  process.exit(1)
}

function parseArgs(argv) {
  const out = {}
  for (let i = 0; i < argv.length; i += 1) {
    const key = argv[i]
    if (!key.startsWith('--')) fail(`无法识别的参数 ${key}`)
    const value = argv[i + 1]
    if (value === undefined || value.startsWith('--')) fail(`${key} 缺少值`)
    out[key.slice(2)] = value
    i += 1
  }
  return out
}

function walk(dir) {
  const found = []
  for (const name of readdirSync(dir)) {
    const path = join(dir, name)
    if (statSync(path).isDirectory()) found.push(...walk(path))
    else found.push({ name, path })
  }
  return found
}

const args = parseArgs(process.argv.slice(2))
for (const key of ['dir', 'version', 'tag', 'repo']) {
  if (!args[key]) fail(`缺少 --${key}`)
}

const dir = resolve(args.dir)
if (!existsSync(dir)) fail(`产物目录不存在：${dir}`)

const files = walk(dir)

/** 同一平台只接受恰好一个文件；多了说明打包配置出了问题，宁可失败也别猜。 */
function pick(label, patterns) {
  for (const pattern of patterns) {
    const hits = files.filter(f => !f.name.endsWith('.sig') && pattern.test(f.name))
    if (hits.length === 1) return hits[0]
    if (hits.length > 1) {
      fail(`${label} 匹配到多个文件：${hits.map(f => f.name).join('、')}`)
    }
  }
  return null
}

const winX64 = pick('Windows x64', [/[_-]x64-setup\.exe$/, /[_-]x86_64-setup\.exe$/])
const winArm64 = pick('Windows arm64', [/[_-]arm64-setup\.exe$/, /[_-]aarch64-setup\.exe$/])
const mac = pick('macOS', [/\.app\.tar\.gz$/])
// v2 模式的 updater 直接复用 AppImage 本体（v1Compatible 才是 .AppImage.tar.gz）
const linuxX64 = pick('Linux x86_64', [/[_-]amd64\.AppImage$/, /[_-]x86_64\.AppImage$/])
const linuxArm64 = pick('Linux aarch64', [/[_-]aarch64\.AppImage$/, /[_-]arm64\.AppImage$/])

const missing = [
  ['Windows x64', winX64],
  ['macOS universal', mac],
  ['Linux x86_64', linuxX64],
  ['Linux aarch64', linuxArm64],
].filter(([, f]) => f === null)
if (missing.length > 0) {
  fail(`缺少以下平台的更新包：${missing.map(([label]) => label).join('、')}`)
}

function entry(file) {
  const sigPath = `${file.path}.sig`
  if (!existsSync(sigPath)) fail(`${file.name} 没有对应的 .sig，无法生成 latest.json`)
  return {
    signature: readFileSync(sigPath, 'utf8').trim(),
    url: `https://github.com/${args.repo}/releases/download/${encodeURIComponent(args.tag)}/${encodeURIComponent(file.name)}`,
  }
}

const platforms = {
  'windows-x86_64': entry(winX64),
  'darwin-x86_64': entry(mac),
  'darwin-aarch64': entry(mac),
  'linux-x86_64': entry(linuxX64),
  'linux-aarch64': entry(linuxArm64),
}
// 0.7.0 起不再发行 windows-arm64；有产物时仍兼容收录
if (winArm64) platforms['windows-aarch64'] = entry(winArm64)

const latest = {
  version: args.version.replace(/^v/, ''),
  pub_date: new Date().toISOString(),
  platforms,
}

if (args['notes-file']) {
  const notesPath = resolve(args['notes-file'])
  if (existsSync(notesPath)) {
    const notes = readFileSync(notesPath, 'utf8').trim()
    if (notes !== '') latest.notes = notes
  }
}

const out = resolve(args.out ?? join(dir, 'latest.json'))
writeFileSync(out, `${JSON.stringify(latest, null, 2)}\n`)
console.log(`wrote ${out} (${Object.keys(platforms).length} platforms)`)