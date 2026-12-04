import { computed, ref, watch } from 'vue'

import { defineStore } from 'pinia'

import { applyThemeVars, DARK as DARK_SURFACE, LIGHT as LIGHT_SURFACE } from '../styles/palette'
import { DEFAULT_SCHEME_ID, findScheme, schemesFor, type AnsiPalette, type TerminalScheme } from '../lib/terminal/schemes'

/** 终端调色板：与 xterm.js 的具体形状解耦，ansi 按 0..15 顺序。 */
export interface TerminalTheme {
  id: string
  background: string
  foreground: string
  cursor: string
  cursorAccent: string
  selectionBackground: string
  ansi: AnsiPalette
}

/**
 * 一套方案 ⇒ 一份可直接喂给 xterm 的主题。
 *
 * 默认那两套（`dbhx-dark` / `dbhx-light`）的 `background` 是 null，表示跟随当前
 * 界面的 `--pane-bg`：终端格子与界面同色，切换深浅模式时不会露出一圈色差缝。
 * 其余方案自带底色，终端格子会把它画在屏幕上（见 TerminalPane 的 `.screen`）。
 */
function resolve(scheme: TerminalScheme): TerminalTheme {
  const surface = scheme.appearance === 'dark' ? DARK_SURFACE : LIGHT_SURFACE
  const background = scheme.background ?? surface.paneBg
  return {
    id: scheme.id,
    background,
    foreground: scheme.foreground,
    cursor: scheme.cursor,
    cursorAccent: scheme.cursorAccent ?? background,
    selectionBackground: scheme.selectionBackground,
    ansi: scheme.ansi,
  }
}

/**
 * 主题存在哪：`localStorage`，不是 vault。
 *
 * 它是「这台机器上看着顺不顺眼」的偏好，与凭据无关；更关键的是**多个窗口共用同一份**——
 * 文件管理窗口是独立 webview、独立 Pinia，不共享的话它永远从默认深色起步，
 * 主窗口切成浅色它也不动。
 */
const KEY = 'dbhx:theme'

interface PersistedTheme {
  dark: boolean
  colorPrimary: string
  schemeDark: string
  schemeLight: string
}

/** 没存过（或存坏了）时的起步值：深色系 + 默认蓝，和 Xshell 用户的直觉一致。 */
const DEFAULTS: PersistedTheme = {
  dark: true,
  colorPrimary: '#1677ff',
  schemeDark: DEFAULT_SCHEME_ID.dark,
  schemeLight: DEFAULT_SCHEME_ID.light,
}

/** 方案 id 必须是当前模式下真实存在的；旧版本/手改出来的陌生 id 一律回落默认。 */
function schemeOr(id: unknown, appearance: 'dark' | 'light'): string {
  return typeof id === 'string' && findScheme(id, appearance) ? id : DEFAULT_SCHEME_ID[appearance]
}

/** 读磁盘上的偏好。形状不对就当没存过，绝不拿半个坏值去渲染。 */
function readTheme(): PersistedTheme | null {
  try {
    const raw = localStorage.getItem(KEY)
    if (!raw) return null
    const saved = JSON.parse(raw) as Partial<PersistedTheme>
    if (typeof saved.dark !== 'boolean' || typeof saved.colorPrimary !== 'string') return null
    return {
      dark: saved.dark,
      colorPrimary: saved.colorPrimary,
      schemeDark: schemeOr(saved.schemeDark, 'dark'),
      schemeLight: schemeOr(saved.schemeLight, 'light'),
    }
  } catch {
    return null
  }
}

/**
 * 挂载前先把变量写上。
 *
 * 这一步不能等 store 建好：`main.ts` 里两个窗口根组件的 `<style>` 一挂上去就要读
 * `var(--bg-app)`，晚一步第一帧就是 WebView2 的白底，深色主题下看得见闪一下。
 */
export function applyStoredTheme(): void {
  const stored = readTheme() ?? DEFAULTS
  applyThemeVars(stored.dark, stored.colorPrimary)
}

/**
 * 两层主题的单一来源：
 * - `terminalTheme` 喂 xterm.js 的 ITheme（M1 在 TerminalRuntime 里做 ansi→具名字段映射）
 * - `dark` / `colorPrimary` 由 `styles/antd.ts` 组合成 ConfigProvider 的 theme
 *   （AntDV 走 cssinjs token，不是 CSS 变量，所以 store 不掺组件库的具体形状）
 *
 * 两者必须由同一份状态派生，切主题时才不会半深半浅。
 *
 * 终端配色按深浅模式各记一套：`schemeDark` / `schemeLight`。用户在深色下挑了
 * Dracula，切到浅色仍然是他上次挑的浅色方案，不会被顺手改回默认。
 */
export const useThemeStore = defineStore('theme', () => {
  const stored = readTheme()
  const dark = ref(stored?.dark ?? DEFAULTS.dark)
  const colorPrimary = ref(stored?.colorPrimary ?? DEFAULTS.colorPrimary)
  const schemeDark = ref(stored?.schemeDark ?? DEFAULTS.schemeDark)
  const schemeLight = ref(stored?.schemeLight ?? DEFAULTS.schemeLight)

  const appearance = computed<'dark' | 'light'>(() => (dark.value ? 'dark' : 'light'))

  const terminalTheme = computed<TerminalTheme>(() => {
    const scheme = findScheme(dark.value ? schemeDark.value : schemeLight.value, appearance.value)
      ?? findScheme(DEFAULT_SCHEME_ID[appearance.value], appearance.value)
    // findScheme 的第二个兜底一定存在；真被删光了也不该在这里抛，退回第一套
    return resolve(scheme ?? schemesFor(appearance.value)[0]!)
  })

  /** 设置页那一列可选项：只列和当前深浅模式同向的方案。 */
  const availableSchemes = computed(() => schemesFor(appearance.value).map(item => ({ value: item.id, label: item.label })))

  const terminalSchemeId = computed(() => (dark.value ? schemeDark.value : schemeLight.value))

  function setTerminalScheme(id: string): void {
    if (!findScheme(id, appearance.value)) return
    if (dark.value) schemeDark.value = id
    else schemeLight.value = id
  }

  function toggleDark() {
    dark.value = !dark.value
  }

  watch([dark, colorPrimary, schemeDark, schemeLight], ([nextDark, nextPrimary, nextSchemeDark, nextSchemeLight]) => {
    applyThemeVars(nextDark, nextPrimary)
    localStorage.setItem(KEY, JSON.stringify({
      dark: nextDark,
      colorPrimary: nextPrimary,
      schemeDark: nextSchemeDark,
      schemeLight: nextSchemeLight,
    } satisfies PersistedTheme))
  })

  // `storage` 事件只在**别的**文档里触发，所以本窗口写自己那份不会绕回来抖一遍；
  // 主窗口一切换，已经开着的文件窗口立刻跟着变。
  window.addEventListener('storage', (event) => {
    if (event.key !== KEY) return
    const next = readTheme()
    if (!next) return
    dark.value = next.dark
    colorPrimary.value = next.colorPrimary
    schemeDark.value = next.schemeDark
    schemeLight.value = next.schemeLight
  })

  return { dark, colorPrimary, terminalTheme, availableSchemes, terminalSchemeId, setTerminalScheme, toggleDark }
})