import { afterEach, describe, expect, it, vi } from 'vitest'

import { beginPointerDrag, cancelPointerDrag, finishPointerDrag, pointerDragActive, pointerDragOverTarget, registerPointerDropTarget, setPointerDragLabel } from './pointerDrag'

function pointer(type: string, x: number, y: number, pointerId = 1): PointerEvent {
  const event = new PointerEvent(type, { button: 0, buttons: 1, clientX: x, clientY: y })
  Object.defineProperty(event, 'pointerId', { value: pointerId })
  return event
}

function ghost(): HTMLElement {
  const element = document.createElement('div')
  element.className = 'pointer-drag-ghost'
  return element
}

afterEach(() => {
  cancelPointerDrag()
  document.querySelectorAll('.pointer-drag-ghost').forEach(element => element.remove())
  vi.restoreAllMocks()
})

describe('pointer drag', () => {
  it('超过阈值才显示 ghost，并在目标上松开时回调', () => {
    const source = document.createElement('div')
    const target = document.createElement('div')
    document.body.append(source, target)
    source.addEventListener('pointerdown', event => {
      beginPointerDrag(event, { data: 'file', ghost })
    })
    vi.spyOn(document, 'elementFromPoint').mockReturnValue(target)
    const onDrop = vi.fn()
    const unregister = registerPointerDropTarget({ element: target, accepts: () => true, onDrop })

    source.dispatchEvent(pointer('pointerdown', 10, 10))
    window.dispatchEvent(pointer('pointermove', 12, 10))
    expect(document.querySelector('.pointer-drag-ghost')).toBeNull()
    window.dispatchEvent(pointer('pointermove', 30, 10))
    expect(document.querySelector('.pointer-drag-ghost')).not.toBeNull()
    window.dispatchEvent(pointer('pointerup', 30, 10))
    expect(onDrop).toHaveBeenCalledWith('file')

    unregister()
    source.remove()
    target.remove()
  })

  it('Escape 取消拖拽并清理 ghost', () => {
    const source = document.createElement('div')
    document.body.append(source)
    source.addEventListener('pointerdown', event => {
      beginPointerDrag(event, { data: 'file', ghost })
    })
    source.dispatchEvent(pointer('pointerdown', 10, 10))
    window.dispatchEvent(pointer('pointermove', 30, 10))
    window.dispatchEvent(new KeyboardEvent('keydown', { key: 'Escape' }))
    expect(document.querySelector('.pointer-drag-ghost')).toBeNull()
    source.remove()
  })

  it('自定义目标命中时也会回调', () => {
    const source = document.createElement('div')
    const target = { element: document.createElement('div'), accepts: () => true, onDrop: vi.fn() }
    document.body.append(source)
    source.addEventListener('pointerdown', event => {
      beginPointerDrag(event, { data: 3, ghost, targetAt: () => target })
    })
    source.dispatchEvent(pointer('pointerdown', 10, 10))
    window.dispatchEvent(pointer('pointermove', 30, 10))
    window.dispatchEvent(pointer('pointerup', 30, 10))
    expect(target.onDrop).toHaveBeenCalledWith(3)
    source.remove()
  })

  it('系统拖拽接管前可读取状态、更新文案并移除内部拖拽', () => {
    const source = document.createElement('div')
    const target = { element: document.createElement('div'), accepts: () => true, onDrop: vi.fn() }
    document.body.append(source)
    source.addEventListener('pointerdown', event => {
      beginPointerDrag(event, { data: 'file', ghost, targetAt: () => target })
    })
    source.dispatchEvent(pointer('pointerdown', 10, 10))
    window.dispatchEvent(pointer('pointermove', 30, 10))
    expect(pointerDragActive()).toBe(true)
    expect(pointerDragOverTarget()).toBe(true)
    setPointerDragLabel('正在准备')
    expect(document.querySelector('.pointer-drag-ghost')?.textContent).toBe('正在准备')
    finishPointerDrag()
    expect(pointerDragActive()).toBe(false)
    expect(document.querySelector('.pointer-drag-ghost')).toBeNull()
    window.dispatchEvent(pointer('pointerup', 30, 10))
    expect(target.onDrop).not.toHaveBeenCalled()
    source.remove()
  })

  it('拖拽只吞掉本次点击，不吞掉下一次正常点击', () => {
    const source = document.createElement('div')
    document.body.append(source)
    source.addEventListener('pointerdown', event => {
      beginPointerDrag(event, { data: 'file', ghost, targetAt: () => null })
    })
    const onClick = vi.fn()
    source.addEventListener('click', onClick)

    source.dispatchEvent(pointer('pointerdown', 10, 10))
    window.dispatchEvent(pointer('pointermove', 30, 10))
    window.dispatchEvent(pointer('pointerup', 30, 10))
    source.dispatchEvent(new MouseEvent('click', { bubbles: true }))
    expect(onClick).not.toHaveBeenCalled()

    source.dispatchEvent(pointer('pointerdown', 10, 10))
    window.dispatchEvent(pointer('pointerup', 10, 10))
    source.dispatchEvent(new MouseEvent('click', { bubbles: true }))
    expect(onClick).toHaveBeenCalledTimes(1)
    source.remove()
  })
})
