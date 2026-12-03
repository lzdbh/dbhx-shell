import { Channel, invoke } from '@tauri-apps/api/core'

interface DragCallback {
  result: 'Dropped' | 'Cancel'
  cursorPos: { x: number, y: number }
}

export async function startNativeDrag(paths: string[], icon: string): Promise<void> {
  const onEvent = new Channel<DragCallback>()
  await invoke('plugin:drag|start_drag', {
    item: paths,
    image: icon,
    options: { mode: 'copy' },
    onEvent,
  })
}
