import { describe, expect, it } from 'vitest'

import { formatDroppedPaths, quoteDroppedPath } from './shellQuote'

describe('quoteDroppedPath', () => {
  it('Windows 路径用双引号包住', () => {
    expect(quoteDroppedPath('C:\\Users\\dong\\a b.txt', 'windows')).toBe('"C:\\Users\\dong\\a b.txt"')
  })

  it('POSIX 路径用单引号并转义内部单引号', () => {
    expect(quoteDroppedPath("/tmp/it's here", 'linux')).toBe("'/tmp/it'\\''s here'")
  })

  it('未知远端系统按 POSIX 处理', () => {
    expect(quoteDroppedPath('/tmp/a b', 'unknown')).toBe("'/tmp/a b'")
  })
})

describe('formatDroppedPaths', () => {
  it('多个路径用空格连接并补一个尾随空格', () => {
    expect(formatDroppedPaths(['/tmp/a b', '/tmp/c'], 'mac')).toBe("'/tmp/a b' '/tmp/c' ")
  })
})
