import { describe, expect, it, vi } from 'vitest'

vi.mock('@tauri-apps/api/core', () => ({
  Channel: class {
    onmessage = null
  },
  invoke: vi.fn().mockResolvedValue(undefined),
}))

import { invoke } from '@tauri-apps/api/core'
import { startNativeDrag } from './nativeDrag'

describe('native drag', () => {
  it('把暂存路径与预览图标交给 drag 插件', async () => {
    await startNativeDrag(['C:\\cache\\a b.txt'], 'C:\\cache\\drag-icon.png')
    expect(invoke).toHaveBeenCalledWith('plugin:drag|start_drag', {
      item: ['C:\\cache\\a b.txt'],
      image: 'C:\\cache\\drag-icon.png',
      options: { mode: 'copy' },
      onEvent: expect.any(Object),
    })
  })
})
