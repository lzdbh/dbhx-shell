import { describe, expect, it } from 'vitest'

import { matchFileKey, type FileKeyEvent } from './fileShortcuts'

function key(over: Partial<FileKeyEvent>): FileKeyEvent {
  return {
    key: '',
    ctrlKey: false,
    altKey: false,
    shiftKey: false,
    metaKey: false,
    ...over,
  }
}

describe('文件面板快捷键判定', () => {
  it('Ctrl 与 Cmd 视为同一个修饰键', () => {
    expect(matchFileKey(key({ key: 'c', ctrlKey: true, shiftKey: true }))).toBe('copy-path')
    expect(matchFileKey(key({ key: 'c', metaKey: true, shiftKey: true }))).toBe('copy-path')
  })

  it('新建文件夹与新建文件分开，不抢 Ctrl+N', () => {
    expect(matchFileKey(key({ key: 'N', ctrlKey: true, shiftKey: true }))).toBe('new-dir')
    expect(matchFileKey(key({ key: 'n', ctrlKey: true, altKey: true }))).toBe('new-file')
    expect(matchFileKey(key({ key: 'n', ctrlKey: true }))).toBeNull()
  })

  it('单键操作用资源管理器的习惯键位', () => {
    expect(matchFileKey(key({ key: 'F2' }))).toBe('rename')
    expect(matchFileKey(key({ key: 'Delete' }))).toBe('remove')
    expect(matchFileKey(key({ key: 'F5' }))).toBe('refresh')
    expect(matchFileKey(key({ key: 'Enter' }))).toBe('open')
    expect(matchFileKey(key({ key: 'Backspace' }))).toBe('up')
    expect(matchFileKey(key({ key: 'ArrowUp', altKey: true }))).toBe('up')
    expect(matchFileKey(key({ key: 'Enter', altKey: true }))).toBe('chmod')
  })

  it('方向键与取消选择保持原样', () => {
    expect(matchFileKey(key({ key: 'ArrowDown' }))).toBe('next')
    expect(matchFileKey(key({ key: 'ArrowUp' }))).toBe('prev')
    expect(matchFileKey(key({ key: 'Escape' }))).toBe('clear')
    expect(matchFileKey(key({ key: 'a', ctrlKey: true }))).toBe('select-all')
  })

  it('传到对侧是 Ctrl/Cmd+Shift+T', () => {
    expect(matchFileKey(key({ key: 'T', ctrlKey: true, shiftKey: true }))).toBe('transfer')
    expect(matchFileKey(key({ key: 't', ctrlKey: true }))).toBeNull()
  })

  it('带无关修饰键的组合不抢', () => {
    expect(matchFileKey(key({ key: 'F2', ctrlKey: true }))).toBeNull()
    expect(matchFileKey(key({ key: 'ArrowUp', ctrlKey: true }))).toBeNull()
    expect(matchFileKey(key({ key: 'Enter', ctrlKey: true }))).toBeNull()
  })
})
