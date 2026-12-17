/**
 * 文件面板的键盘快捷键判定。
 *
 * 和 `shortcuts.ts` 一样只做「按键 ⇒ 动作」的判定，不碰组件状态，
 * 这样单测不需要挂 Vue；动作在当前栏里能不能执行（有没有选中、是不是远端）
 * 仍由 `FilePane.vue` 按当下上下文决定。
 *
 * 选键对齐 Windows 资源管理器与 VS Code 的习惯，冲突时优先保住终端和输入框
 * 已在用的组合：所以「新建文件夹」用 Ctrl+Shift+N（Explorer 的标准），
 * 新建文件没有公认键位，放到 Ctrl+Alt+N，把 Ctrl+N 留给「新窗口」的惯例。
 */

export type FileKeyAction =
  | 'prev'
  | 'next'
  | 'open'
  | 'clear'
  | 'up'
  | 'refresh'
  | 'new-dir'
  | 'new-file'
  | 'rename'
  | 'remove'
  | 'copy-path'
  | 'transfer'
  | 'chmod'
  | 'select-all'

export interface FileKeyEvent {
  key: string
  ctrlKey: boolean
  altKey: boolean
  shiftKey: boolean
  metaKey: boolean
}

export function matchFileKey(event: FileKeyEvent): FileKeyAction | null {
  const mod = event.ctrlKey || event.metaKey
  const key = event.key
  const lower = key.toLowerCase()

  if (mod) {
    if (!event.altKey) {
      if (!event.shiftKey && lower === 'a') return 'select-all'
      if (event.shiftKey) {
        if (lower === 'c') return 'copy-path'
        if (lower === 'n') return 'new-dir'
        if (lower === 't') return 'transfer'
      }
      return null
    }
    // Ctrl/Cmd+Alt+N：新建空文件
    if (!event.shiftKey && lower === 'n') return 'new-file'
    return null
  }

  if (event.altKey) {
    if (!event.shiftKey && key === 'ArrowUp') return 'up'
    // 远端的「属性」就是权限，Alt+Enter 和资源管理器打开属性面板同一个直觉
    if (!event.shiftKey && key === 'Enter') return 'chmod'
    return null
  }

  switch (key) {
    case 'ArrowUp': return 'prev'
    case 'ArrowDown': return 'next'
    case 'Enter': return 'open'
    case 'Escape': return 'clear'
    // Backspace 是「上一级」、Delete 是「删除」，和资源管理器一致
    case 'Backspace': return 'up'
    case 'Delete': return 'remove'
    case 'F2': return 'rename'
    case 'F5': return 'refresh'
    default: return null
  }
}
