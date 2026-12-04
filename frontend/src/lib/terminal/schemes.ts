/**
 * 终端配色方案。
 *
 * 这是**纯数据**：不碰 store、不碰 xterm。每套方案自带 16 色 ANSI 调色板与
 * 前景/光标/选区色，`stores/theme.ts` 负责按当前深浅模式挑一套并补上底色。
 *
 * `background` 为 null 表示「跟随界面表面」（`--pane-bg`）：默认那两套就是这种，
 * 终端格子与界面同色，切换深浅模式时不会露出一圈色差缝。其余方案自带底色，
 * 由终端格子的 `.screen` 承担，状态栏与命令栏仍是界面表面。
 */
export type AnsiPalette = [
  string, string, string, string, string, string, string, string,
  string, string, string, string, string, string, string, string,
]

export interface TerminalScheme {
  id: string
  label: string
  /** 只用于筛选：深色方案给深色界面，浅色方案给浅色界面。 */
  appearance: 'dark' | 'light'
  /** null = 跟随界面 `--pane-bg`。 */
  background: string | null
  foreground: string
  cursor: string
  /** null = 用底色，光标块上的字就看不见，所以默认取背景色。 */
  cursorAccent: string | null
  selectionBackground: string
  ansi: AnsiPalette
}

export const SCHEMES: TerminalScheme[] = [
  {
    id: 'dbhx-dark',
    label: 'DBHX 深色（跟随界面）',
    appearance: 'dark',
    background: null,
    foreground: '#dfe5ec',
    cursor: '#7cc4ff',
    cursorAccent: null,
    selectionBackground: '#243240',
    ansi: [
      '#1b2128', '#d05a53', '#6fbf73', '#d9b457', '#5b9dd9', '#b07ad0', '#56b6c2', '#c8cfd6',
      '#5b6773', '#ff6b61', '#77d77b', '#ffd97a', '#7cc4ff', '#d79bff', '#7adfee', '#f2f5f8',
    ],
  },
  {
    id: 'xshell-dark',
    label: 'Xshell 经典',
    appearance: 'dark',
    background: '#000000',
    foreground: '#cccccc',
    cursor: '#cccccc',
    cursorAccent: null,
    selectionBackground: '#264f78',
    ansi: [
      '#000000', '#cd0000', '#00cd00', '#cdcd00', '#0000cd', '#cd00cd', '#00cdcd', '#e5e5e5',
      '#7f7f7f', '#ff0000', '#00ff00', '#ffff00', '#5c5cff', '#ff00ff', '#00ffff', '#ffffff',
    ],
  },
  {
    id: 'solarized-dark',
    label: 'Solarized Dark',
    appearance: 'dark',
    background: '#002b36',
    foreground: '#839496',
    cursor: '#93a1a1',
    cursorAccent: '#002b36',
    selectionBackground: '#073642',
    ansi: [
      '#073642', '#dc322f', '#859900', '#b58900', '#268bd2', '#d33682', '#2aa198', '#eee8d5',
      '#002b36', '#cb4b16', '#586e75', '#657b83', '#839496', '#6c71c4', '#93a1a1', '#fdf6e3',
    ],
  },
  {
    id: 'dracula',
    label: 'Dracula',
    appearance: 'dark',
    background: '#282a36',
    foreground: '#f8f8f2',
    cursor: '#f8f8f2',
    cursorAccent: '#282a36',
    selectionBackground: '#44475a',
    ansi: [
      '#21222c', '#ff5555', '#50fa7b', '#f1fa8c', '#bd93f9', '#ff79c6', '#8be9fd', '#f8f8f2',
      '#6272a4', '#ff6e6e', '#69ff94', '#ffffa5', '#d6acff', '#ff92df', '#a4ffff', '#ffffff',
    ],
  },
  {
    id: 'one-dark',
    label: 'One Dark',
    appearance: 'dark',
    background: '#282c34',
    foreground: '#abb2bf',
    cursor: '#528bff',
    cursorAccent: '#282c34',
    selectionBackground: '#3e4451',
    ansi: [
      '#282c34', '#e06c75', '#98c379', '#e5c07b', '#61afef', '#c678dd', '#56b6c2', '#abb2bf',
      '#5c6370', '#e06c75', '#98c379', '#e5c07b', '#61afef', '#c678dd', '#56b6c2', '#ffffff',
    ],
  },
  {
    id: 'nord',
    label: 'Nord',
    appearance: 'dark',
    background: '#2e3440',
    foreground: '#d8dee9',
    cursor: '#d8dee9',
    cursorAccent: '#2e3440',
    selectionBackground: '#434c5e',
    ansi: [
      '#3b4252', '#bf616a', '#a3be8c', '#ebcb8b', '#81a1c1', '#b48ead', '#88c0d0', '#e5e9f0',
      '#4c566a', '#bf616a', '#a3be8c', '#ebcb8b', '#81a1c1', '#b48ead', '#8fbcbb', '#eceff4',
    ],
  },
  {
    id: 'gruvbox-dark',
    label: 'Gruvbox Dark',
    appearance: 'dark',
    background: '#282828',
    foreground: '#ebdbb2',
    cursor: '#ebdbb2',
    cursorAccent: '#282828',
    selectionBackground: '#504945',
    ansi: [
      '#282828', '#cc241d', '#98971a', '#d79921', '#458588', '#b16286', '#689d6a', '#a89984',
      '#928374', '#fb4934', '#b8bb26', '#fabd2f', '#83a598', '#d3869b', '#8ec07c', '#ebdbb2',
    ],
  },
  {
    id: 'dbhx-light',
    label: 'DBHX 浅色（跟随界面）',
    appearance: 'light',
    background: null,
    foreground: '#1f2933',
    cursor: '#1677ff',
    cursorAccent: null,
    selectionBackground: '#d6e6fb',
    ansi: [
      '#22303c', '#c43c31', '#3f9c46', '#a67c0d', '#1677ff', '#8f4bb0', '#1f8c9c', '#6b7a89',
      '#5b6773', '#e05247', '#54b45c', '#c99a17', '#3d8fe8', '#a866c9', '#3aa7b8', '#33414f',
    ],
  },
  {
    id: 'solarized-light',
    label: 'Solarized Light',
    appearance: 'light',
    background: '#fdf6e3',
    foreground: '#657b83',
    cursor: '#586e75',
    cursorAccent: '#fdf6e3',
    selectionBackground: '#eee8d5',
    ansi: [
      '#073642', '#dc322f', '#859900', '#b58900', '#268bd2', '#d33682', '#2aa198', '#eee8d5',
      '#002b36', '#cb4b16', '#586e75', '#657b83', '#839496', '#6c71c4', '#93a1a1', '#fdf6e3',
    ],
  },
  {
    id: 'tango-light',
    label: 'Tango Light',
    appearance: 'light',
    background: '#ffffff',
    foreground: '#2e3436',
    cursor: '#2e3436',
    cursorAccent: '#ffffff',
    selectionBackground: '#cfe4ff',
    ansi: [
      '#2e3436', '#cc0000', '#4e9a06', '#c4a000', '#3465a4', '#75507b', '#06989a', '#d3d7cf',
      '#555753', '#ef2929', '#8ae234', '#fce94f', '#729fcf', '#ad7fa8', '#34e2e2', '#eeeeec',
    ],
  },
]

export const DEFAULT_SCHEME_ID: Record<'dark' | 'light', string> = {
  dark: 'dbhx-dark',
  light: 'dbhx-light',
}

export function schemesFor(appearance: 'dark' | 'light'): TerminalScheme[] {
  return SCHEMES.filter(item => item.appearance === appearance)
}

/** 找不到（旧版本写坏、手工改过 localStorage）就返回 undefined，由调用方回落到默认。 */
export function findScheme(id: string, appearance: 'dark' | 'light'): TerminalScheme | undefined {
  return SCHEMES.find(item => item.id === id && item.appearance === appearance)
}