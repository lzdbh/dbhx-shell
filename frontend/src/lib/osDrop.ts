import { onBeforeUnmount, onMounted, ref } from 'vue'
import type { Ref } from 'vue'

interface DropZone {
  element: HTMLElement
  enabled: () => boolean
  hovered: Ref<boolean>
  onDrop: (paths: string[]) => void
}

const zones = new Set<DropZone>()
let draggedPaths: string[] = []
let hoveredZone: DropZone | null = null
let stopListening: (() => void) | null = null
let generation = 0

export function logicalPosition(position: { x: number, y: number }, scale = window.devicePixelRatio || 1): { x: number, y: number } {
  const ratio = scale > 0 ? scale : 1
  return { x: position.x / ratio, y: position.y / ratio }
}

function zoneAt(x: number, y: number): DropZone | null {
  const hit = document.elementFromPoint(x, y)
  if (hit === null) return null
  for (const zone of zones) {
    if ((zone.element === hit || zone.element.contains(hit)) && zone.enabled()) return zone
  }
  return null
}

function setHovered(zone: DropZone | null): void {
  if (hoveredZone === zone) return
  if (hoveredZone !== null) hoveredZone.hovered.value = false
  hoveredZone = zone
  if (zone !== null) zone.hovered.value = true
}

function clearHovered(): void {
  setHovered(null)
}

function onDragDropEvent({ payload: event }: { payload: { type: string, paths?: string[], position?: { x: number, y: number } } }): void {
  if (event.type === 'leave') {
    draggedPaths = []
    clearHovered()
    return
  }
  if (event.type === 'enter') draggedPaths = event.paths ?? []
  if (event.position === undefined) return
  const point = logicalPosition(event.position)
  if (event.type === 'drop') {
    const zone = zoneAt(point.x, point.y)
    const paths = draggedPaths.length > 0 ? draggedPaths : (event.paths ?? [])
    draggedPaths = []
    clearHovered()
    if (zone !== null && paths.length > 0) zone.onDrop([...paths])
    return
  }
  setHovered(zoneAt(point.x, point.y))
}

async function ensureListener(token: number): Promise<void> {
  try {
    const { getCurrentWebview } = await import('@tauri-apps/api/webview')
    const unlisten = await getCurrentWebview().onDragDropEvent(onDragDropEvent)
    if (token !== generation) {
      unlisten()
      return
    }
    stopListening = unlisten
  }
  catch {
    // 纯浏览器开发环境没有 Tauri 运行时。
  }
}

export function useOsDropListener(): void {
  onMounted(() => {
    const token = ++generation
    void ensureListener(token)
  })
  onBeforeUnmount(() => {
    generation++
    stopListening?.()
    stopListening = null
    draggedPaths = []
    clearHovered()
  })
}

export function useOsDropZone(element: Ref<HTMLElement | null>, options: { enabled?: () => boolean, onDrop: (paths: string[]) => void }): Ref<boolean> {
  const hovered = ref(false)
  let zone: DropZone | null = null

  onMounted(() => {
    const target = element.value
    if (target === null) return
    zone = { element: target, enabled: options.enabled ?? (() => true), hovered, onDrop: options.onDrop }
    zones.add(zone)
  })
  onBeforeUnmount(() => {
    if (zone === null) return
    zones.delete(zone)
    if (hoveredZone === zone) clearHovered()
    zone = null
  })

  return hovered
}
