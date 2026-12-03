export interface HostDragPayload {
  hostId: string
}

export function isHostDragPayload(value: unknown): value is HostDragPayload {
  return typeof value === 'object' && value !== null
    && typeof (value as Partial<HostDragPayload>).hostId === 'string'
    && (value as Partial<HostDragPayload>).hostId !== ''
}
