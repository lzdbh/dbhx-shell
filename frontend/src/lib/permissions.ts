import type { FileKind } from './ipc/bindings'

/**
 * 权限位的展示格式。
 *
 * `FileEntry.mode` 只带低 12 位（owner/group/other 各三位，加 setuid/setgid/sticky），
 * 类型位在传输时被刻意剥掉了，所以首字符从 `kind` 取，而不是从 mode 的高位猜。
 * 纯函数放在这里，FilePane 只负责画，不负责算。
 */
export function formatMode(mode: number | null, kind: FileKind): string {
  const type = kind === 'dir' ? 'd' : kind === 'symlink' ? 'l' : '-'
  if (mode === null) return '—'
  const value = mode & 0o7777
  const chars: string[] = []
  for (const shift of [6, 3, 0]) {
    const bits = (value >> shift) & 0o7
    chars.push(bits & 0o4 ? 'r' : '-', bits & 0o2 ? 'w' : '-', bits & 0o1 ? 'x' : '-')
  }
  // setuid/setgid/sticky 占用对应组的 x 位：可执行时写小写，不可执行时写大写。
  if (value & 0o4000) chars[2] = chars[2] === 'x' ? 's' : 'S'
  if (value & 0o2000) chars[5] = chars[5] === 'x' ? 's' : 'S'
  if (value & 0o1000) chars[8] = chars[8] === 'x' ? 't' : 'T'
  return type + chars.join('')
}

/** 八进制权限（`644`、`4755`）。空 mode 显示破折号，不编一个 000。 */
export function formatOctal(mode: number | null): string {
  return mode === null ? '—' : (mode & 0o7777).toString(8).padStart(3, '0')
}

/** 用户名/组名的显示：解析失败时回落到数字 id，两者都没有才显示破折号。 */
export function formatId(name: string | null, id: number | null): string {
  if (name !== null && name !== '') return name
  return id === null ? '—' : String(id)
}