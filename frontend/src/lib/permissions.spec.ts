import { describe, expect, it } from 'vitest'

import { formatId, formatMode, formatOctal } from './permissions'

describe('permissions', () => {
  it('普通文件与目录按 ls -l 的十字符格式输出', () => {
    expect(formatMode(0o644, 'file')).toBe('-rw-r--r--')
    expect(formatMode(0o755, 'dir')).toBe('drwxr-xr-x')
    expect(formatMode(0o777, 'symlink')).toBe('lrwxrwxrwx')
  })

  it('setuid/setgid/sticky 占对应的 x 位', () => {
    expect(formatMode(0o4755, 'file')).toBe('-rwsr-xr-x')
    expect(formatMode(0o2644, 'file')).toBe('-rw-r-Sr--')
    expect(formatMode(0o1777, 'dir')).toBe('drwxrwxrwt')
  })

  it('缺 mode 显示破折号，不假装是 000', () => {
    expect(formatMode(null, 'file')).toBe('—')
  })

  it('八进制不丢 setuid，也不补成四位', () => {
    expect(formatOctal(0o644)).toBe('644')
    expect(formatOctal(0o4755)).toBe('4755')
    expect(formatOctal(null)).toBe('—')
  })

  it('名字优先，缺失时回落到数字 id', () => {
    expect(formatId('root', 0)).toBe('root')
    expect(formatId(null, 1000)).toBe('1000')
    expect(formatId('', 0)).toBe('0')
    expect(formatId(null, null)).toBe('—')
  })
})