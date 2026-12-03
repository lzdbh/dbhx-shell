import type { OsType } from './ipc/bindings'

export function quoteDroppedPath(path: string, os: OsType): string {
  if (os === 'windows') return `"${path}"`
  return `'${path.replace(/'/g, "'\\''")}'`
}

export function formatDroppedPaths(paths: string[], os: OsType): string {
  return `${paths.map(path => quoteDroppedPath(path, os)).join(' ')} `
}
