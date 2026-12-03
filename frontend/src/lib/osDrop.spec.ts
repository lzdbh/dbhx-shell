import { describe, expect, it } from 'vitest'

import { logicalPosition } from './osDrop'

describe('logicalPosition', () => {
  it('把物理像素换算成 CSS 像素', () => {
    expect(logicalPosition({ x: 300, y: 200 }, 1.5)).toEqual({ x: 200, y: 200 / 1.5 })
  })

  it('无效缩放比例回退到 1', () => {
    expect(logicalPosition({ x: 300, y: 200 }, 0)).toEqual({ x: 300, y: 200 })
  })
})
