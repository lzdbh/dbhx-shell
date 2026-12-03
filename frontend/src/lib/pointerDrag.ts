export interface PointerDragTarget {
  element: HTMLElement
  accepts: (data: unknown) => boolean
  onOver?: () => void
  onLeave?: () => void
  onDrop: (data: unknown) => void
}

export interface PointerDragOptions {
  data: unknown
  ghost: () => HTMLElement
  targetAt?: (x: number, y: number) => PointerDragTarget | null
  onStart?: () => void
  onEnd?: () => void
}

interface DragSession extends PointerDragOptions {
  pointerId: number
  startX: number
  startY: number
  source: HTMLElement
}

const targets = new Set<PointerDragTarget>()
let pending: DragSession | null = null
let active: DragSession | null = null
let ghost: HTMLElement | null = null
let over: PointerDragTarget | null = null
let suppressClickUntil = 0

export function dragGhost(label: string): HTMLElement {
  const element = document.createElement('div')
  element.className = 'pointer-drag-ghost'
  element.textContent = label
  return element
}

export function pointerDragActive(): boolean {
  return active !== null
}

export function pointerDragOverTarget(): boolean {
  return over !== null
}

export function setPointerDragLabel(label: string): void {
  if (ghost !== null) ghost.textContent = label
}

/** 系统拖拽接管前移除 webview 的指针捕获与 ghost，但不投递内部 drop。 */
export function finishPointerDrag(): void {
  suppressClickUntil = Date.now() + 400
  cleanup()
}

export function registerPointerDropTarget(target: PointerDragTarget): () => void {
  targets.add(target)
  return () => {
    targets.delete(target)
    if (over === target) {
      over = null
      target.onLeave?.()
    }
  }
}

function registeredTargetAt(x: number, y: number, data: unknown): PointerDragTarget | null {
  const hit = document.elementFromPoint(x, y)
  if (hit === null) return null
  for (const target of targets) {
    if ((target.element === hit || target.element.contains(hit)) && target.accepts(data)) return target
  }
  return null
}

function targetAt(session: DragSession, x: number, y: number): PointerDragTarget | null {
  return session.targetAt?.(x, y) ?? registeredTargetAt(x, y, session.data)
}

function moveGhost(x: number, y: number): void {
  if (ghost === null) return
  ghost.style.left = `${x}px`
  ghost.style.top = `${y}px`
}

function setOver(next: PointerDragTarget | null): void {
  if (over === next) return
  over?.onLeave?.()
  over = next
  over?.onOver?.()
}

function startDrag(): void {
  if (pending === null) return
  active = pending
  pending = null
  try {
    active.source.setPointerCapture(active.pointerId)
  }
  catch {
    // 指针已释放时不需要再做捕获。
  }
  document.body.classList.add('pointer-dragging')
  ghost = active.ghost()
  document.body.append(ghost)
  moveGhost(active.startX, active.startY)
  suppressClickUntil = Date.now() + 400
  active.onStart?.()
}

function onPointerMove(event: PointerEvent): void {
  if (pending !== null && event.pointerId === pending.pointerId) {
    if (Math.hypot(event.clientX - pending.startX, event.clientY - pending.startY) < 4) return
    startDrag()
  }
  if (active === null || event.pointerId !== active.pointerId) return
  event.preventDefault()
  moveGhost(event.clientX, event.clientY)
  setOver(targetAt(active, event.clientX, event.clientY))
}

function cleanup(): void {
  window.removeEventListener('pointermove', onPointerMove, true)
  window.removeEventListener('pointerup', onPointerUp, true)
  window.removeEventListener('pointercancel', onPointerCancel, true)
  window.removeEventListener('keydown', onKeyDown, true)
  if (active !== null) {
    try {
      if (active.source.hasPointerCapture(active.pointerId)) active.source.releasePointerCapture(active.pointerId)
    }
    catch {
      // 捕获可能已随指针取消失效。
    }
  }
  setOver(null)
  ghost?.remove()
  ghost = null
  document.body.classList.remove('pointer-dragging')
  active?.onEnd?.()
  active = null
  pending = null
}

function onPointerUp(event: PointerEvent): void {
  if (active === null || event.pointerId !== active.pointerId) {
    cleanup()
    return
  }
  const target = over
  const data = active.data
  cleanup()
  if (target !== null) target.onDrop(data)
}

function onPointerCancel(event: PointerEvent): void {
  if (active === null || event.pointerId === active.pointerId) cleanup()
}

function onKeyDown(event: KeyboardEvent): void {
  if (event.key === 'Escape') cleanup()
}

function onClickCapture(event: MouseEvent): void {
  if (Date.now() >= suppressClickUntil) return
  suppressClickUntil = 0
  event.preventDefault()
  event.stopImmediatePropagation()
}

window.addEventListener('click', onClickCapture, true)

export function beginPointerDrag(event: PointerEvent, options: PointerDragOptions): void {
  if (event.button !== 0 || pending !== null || active !== null) return
  const source = event.currentTarget
  if (!(source instanceof HTMLElement)) return
  suppressClickUntil = 0
  pending = {
    ...options,
    pointerId: event.pointerId,
    startX: event.clientX,
    startY: event.clientY,
    source,
  }
  window.addEventListener('pointermove', onPointerMove, { capture: true, passive: false })
  window.addEventListener('pointerup', onPointerUp, true)
  window.addEventListener('pointercancel', onPointerCancel, true)
  window.addEventListener('keydown', onKeyDown, true)
}

export function cancelPointerDrag(): void {
  cleanup()
}
