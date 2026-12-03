export type PaneSide = 'local' | 'remote'

export interface DragPayload {
  side: PaneSide
  paths: string[]
}

export function isDragPayload(value: unknown): value is DragPayload {
  if (typeof value !== 'object' || value === null) return false
  const payload = value as Partial<DragPayload>
  return (payload.side === 'local' || payload.side === 'remote')
    && Array.isArray(payload.paths)
    && payload.paths.length > 0
    && payload.paths.every(path => typeof path === 'string')
}
