/** Local-first Portable App & Reader Settings Store.
 *
 * SSOT for defaults/bounds/enums: `src/api/generated/settings-meta.ts`.
 * Synchronizes CSS custom properties and `<html>` data attributes on every update.
 */

import { create } from 'zustand'
import {
  HEX_COLOR_PATTERN,
  NUMERIC_RANGES,
  PORTABLE_DEFAULTS,
  SETTING_ENUMS,
} from '../api/generated/settings-meta'

export const SETTINGS_STORAGE_KEY = 'lumirss-settings'

const HEX_RE = new RegExp(HEX_COLOR_PATTERN)

export type ThemeMode = (typeof SETTING_ENUMS.themeMode)[number]
export type UiFontStack = (typeof SETTING_ENUMS.uiFontStack)[number]
export type UiFontSize = (typeof SETTING_ENUMS.uiFontSize)[number]
export type GlassEffect = (typeof SETTING_ENUMS.glassEffect)[number]
export type ReaderFontFamily = (typeof SETTING_ENUMS.readerFontFamily)[number]
export type ReaderBackground = (typeof SETTING_ENUMS.readerBackground)[number]
export type ReaderImageMode = (typeof SETTING_ENUMS.readerImageMode)[number]
export type ReaderTextIndent = (typeof SETTING_ENUMS.readerTextIndent)[number]
export type ReaderChineseConversion = (typeof SETTING_ENUMS.readerChineseConversion)[number]
export type ReaderCodeHighlight = (typeof SETTING_ENUMS.readerCodeHighlight)[number]
export type ReaderCodeTheme = (typeof SETTING_ENUMS.readerCodeTheme)[number]
export type ListDensity = (typeof SETTING_ENUMS.listDensity)[number]
export type ListTimeFormat = (typeof SETTING_ENUMS.listTimeFormat)[number]
export type TimelineOrder = (typeof SETTING_ENUMS.timelineOrder)[number]
export type ReadLaterSort = (typeof SETTING_ENUMS.readLaterSort)[number]

export interface AppSettings {
  themeMode: ThemeMode
  accentColor: string
  uiFontStack: UiFontStack
  uiFontSize: UiFontSize
  reduceMotion: boolean
  glassEffect: GlassEffect

  readerFontFamily: ReaderFontFamily
  readerFontSize: number
  readerLineHeight: number
  readerParagraphSpacing: number
  readerContentWidth: number
  readerPageMargin: number
  readerBackground: ReaderBackground
  readerBackgroundCustom: string
  readerJustify: boolean
  readerImageMode: ReaderImageMode
  readerTextIndent: ReaderTextIndent
  readerChineseConversion: ReaderChineseConversion
  readerShowReadingTime: boolean
  readerShowReadingProgress: boolean
  readerCodeHighlight: ReaderCodeHighlight
  readerCodeTheme: ReaderCodeTheme
  readerCodeWrap: boolean
  readerAutoMarkRead: boolean
  scrollMarkUnread: boolean
  translationLinkedScroll: boolean

  listDensity: ListDensity
  listShowSnippet: boolean
  listShowCover: boolean
  listTimeFormat: ListTimeFormat
  dimRead: boolean
  groupByDate: boolean
  unreadOnly: boolean
  timelineOrder: TimelineOrder
  readLaterSort: ReadLaterSort
  searchHighlightMatches: boolean

  sidebarWidth: number
  sidebarCollapsed: boolean
  timelineWidth: number
  timelineCollapsed: boolean
}

export const DEFAULT_APP_SETTINGS: AppSettings = { ...PORTABLE_DEFAULTS }

export const ACCENT_PRESETS = [
  { id: 'folo-orange', label: 'Folo 活力橙', hex: '#ff5c00' },
  { id: 'lumi-indigo', label: '流光靛紫', hex: '#5e6ad2' },
  { id: 'ocean-blue', label: '深海湛蓝', hex: '#2563eb' },
  { id: 'forest-emerald', label: '松林翠绿', hex: '#059669' },
  { id: 'berry-rose', label: '浆果绯红', hex: '#e11d48' },
] as const

const UI_FONT_MAP: Record<UiFontStack, string> = {
  default: 'var(--lumi-font-sans)',
  sans: 'var(--lumi-font-sans)',
  serif: "'Noto Serif CJK SC', 'Source Han Serif SC', 'Songti SC', Georgia, serif",
  mono: "ui-monospace, SFMono-Regular, Menlo, Consolas, 'Noto Sans Mono CJK SC', monospace",
}

export const READER_FONT_CSS_MAP: Record<ReaderFontFamily, string> = {
  system: 'var(--lumi-font-sans)',
  sans: 'var(--lumi-font-sans)',
  serif: "'Noto Serif CJK SC', 'Source Han Serif SC', 'Songti SC', Georgia, serif",
  mono: "ui-monospace, SFMono-Regular, Menlo, Consolas, monospace",
  'source-han-sans': "'Source Han Sans SC', var(--lumi-font-sans)",
  'source-han-serif': "'Source Han Serif SC', Georgia, serif",
  'lxgw-wenkai': "'LXGW WenKai', var(--lumi-font-sans)",
  'zhuque-fangsong': "'Zhuque Fangsong', Georgia, serif",
  'zcool-xiaowei': "'ZCOOL XiaoWei', Georgia, serif",
  'ma-shan-zheng': "'Ma Shan Zheng', cursive, serif",
  'source-sans-3': "'Source Sans 3', var(--lumi-font-sans)",
  'source-serif-4': "'Source Serif 4', Georgia, serif",
}

const READER_BG_PRESETS: Record<
  Exclude<ReaderBackground, 'follow' | 'custom'>,
  { bg: string; text: string }
> = {
  sepia: { bg: '#f6efe2', text: '#3b3228' },
  warm: { bg: '#faf5ec', text: '#2f2923' },
  paper: { bg: '#fffefb', text: '#222222' },
  mint: { bg: '#edf6ee', text: '#223327' },
}

export function resolveEffectiveTheme(mode: ThemeMode): 'light' | 'dark' {
  if (mode === 'light' || mode === 'dark') return mode
  if (typeof window !== 'undefined' && typeof window.matchMedia === 'function') {
    return window.matchMedia('(prefers-color-scheme: dark)').matches ? 'dark' : 'light'
  }
  return 'light'
}

function normalizeNumber(
  raw: unknown,
  range: { min: number; max: number; step: number; default: number },
): number {
  if (typeof raw !== 'number' || !Number.isFinite(raw)) return range.default
  const clamped = Math.min(range.max, Math.max(range.min, raw))
  const steps = Math.round((clamped - range.min) / range.step)
  return Number(Math.min(range.max, Math.max(range.min, range.min + steps * range.step)).toFixed(3))
}

function normalizeInt(raw: unknown, min: number, max: number, fallback: number): number {
  if (typeof raw !== 'number' || !Number.isFinite(raw)) return fallback
  return Math.min(max, Math.max(min, Math.round(raw)))
}

function normalizeEnum<T extends string | number>(
  raw: unknown,
  allowed: readonly T[],
  fallback: T,
): T {
  return (allowed as readonly unknown[]).includes(raw) ? (raw as T) : fallback
}

export function sanitizeSettings(raw: Partial<Record<keyof AppSettings, unknown>> | null | undefined): AppSettings {
  const src = raw ?? {}
  const hex = (val: unknown, fb: string) =>
    typeof val === 'string' && HEX_RE.test(val) ? val.toLowerCase() : fb

  return {
    themeMode: normalizeEnum(src.themeMode, SETTING_ENUMS.themeMode, DEFAULT_APP_SETTINGS.themeMode),
    accentColor: hex(src.accentColor, DEFAULT_APP_SETTINGS.accentColor),
    uiFontStack: normalizeEnum(src.uiFontStack, SETTING_ENUMS.uiFontStack, DEFAULT_APP_SETTINGS.uiFontStack),
    uiFontSize: normalizeEnum(src.uiFontSize, SETTING_ENUMS.uiFontSize, DEFAULT_APP_SETTINGS.uiFontSize),
    reduceMotion: typeof src.reduceMotion === 'boolean' ? src.reduceMotion : DEFAULT_APP_SETTINGS.reduceMotion,
    glassEffect: normalizeEnum(src.glassEffect, SETTING_ENUMS.glassEffect, DEFAULT_APP_SETTINGS.glassEffect),

    readerFontFamily: normalizeEnum(src.readerFontFamily, SETTING_ENUMS.readerFontFamily, DEFAULT_APP_SETTINGS.readerFontFamily),
    readerFontSize: normalizeNumber(src.readerFontSize, NUMERIC_RANGES.readerFontSize),
    readerLineHeight: normalizeNumber(src.readerLineHeight, NUMERIC_RANGES.readerLineHeight),
    readerParagraphSpacing: normalizeNumber(src.readerParagraphSpacing, NUMERIC_RANGES.readerParagraphSpacing),
    readerContentWidth: normalizeNumber(src.readerContentWidth, NUMERIC_RANGES.readerContentWidth),
    readerPageMargin: normalizeNumber(src.readerPageMargin, NUMERIC_RANGES.readerPageMargin),
    readerBackground: normalizeEnum(src.readerBackground, SETTING_ENUMS.readerBackground, DEFAULT_APP_SETTINGS.readerBackground),
    readerBackgroundCustom: hex(src.readerBackgroundCustom, DEFAULT_APP_SETTINGS.readerBackgroundCustom),
    readerJustify: typeof src.readerJustify === 'boolean' ? src.readerJustify : DEFAULT_APP_SETTINGS.readerJustify,
    readerImageMode: normalizeEnum(src.readerImageMode, SETTING_ENUMS.readerImageMode, DEFAULT_APP_SETTINGS.readerImageMode),
    readerTextIndent: normalizeEnum(src.readerTextIndent, SETTING_ENUMS.readerTextIndent, DEFAULT_APP_SETTINGS.readerTextIndent),
    readerChineseConversion: normalizeEnum(src.readerChineseConversion, SETTING_ENUMS.readerChineseConversion, DEFAULT_APP_SETTINGS.readerChineseConversion),
    readerShowReadingTime: typeof src.readerShowReadingTime === 'boolean' ? src.readerShowReadingTime : DEFAULT_APP_SETTINGS.readerShowReadingTime,
    readerShowReadingProgress: typeof src.readerShowReadingProgress === 'boolean' ? src.readerShowReadingProgress : DEFAULT_APP_SETTINGS.readerShowReadingProgress,
    readerCodeHighlight: normalizeEnum(src.readerCodeHighlight, SETTING_ENUMS.readerCodeHighlight, DEFAULT_APP_SETTINGS.readerCodeHighlight),
    readerCodeTheme: normalizeEnum(src.readerCodeTheme, SETTING_ENUMS.readerCodeTheme, DEFAULT_APP_SETTINGS.readerCodeTheme),
    readerCodeWrap: typeof src.readerCodeWrap === 'boolean' ? src.readerCodeWrap : DEFAULT_APP_SETTINGS.readerCodeWrap,
    readerAutoMarkRead: typeof src.readerAutoMarkRead === 'boolean' ? src.readerAutoMarkRead : DEFAULT_APP_SETTINGS.readerAutoMarkRead,
    scrollMarkUnread: typeof src.scrollMarkUnread === 'boolean' ? src.scrollMarkUnread : DEFAULT_APP_SETTINGS.scrollMarkUnread,
    translationLinkedScroll: typeof src.translationLinkedScroll === 'boolean' ? src.translationLinkedScroll : DEFAULT_APP_SETTINGS.translationLinkedScroll,

    listDensity: normalizeEnum(src.listDensity, SETTING_ENUMS.listDensity, DEFAULT_APP_SETTINGS.listDensity),
    listShowSnippet: typeof src.listShowSnippet === 'boolean' ? src.listShowSnippet : DEFAULT_APP_SETTINGS.listShowSnippet,
    listShowCover: typeof src.listShowCover === 'boolean' ? src.listShowCover : DEFAULT_APP_SETTINGS.listShowCover,
    listTimeFormat: normalizeEnum(src.listTimeFormat, SETTING_ENUMS.listTimeFormat, DEFAULT_APP_SETTINGS.listTimeFormat),
    dimRead: typeof src.dimRead === 'boolean' ? src.dimRead : DEFAULT_APP_SETTINGS.dimRead,
    groupByDate: typeof src.groupByDate === 'boolean' ? src.groupByDate : DEFAULT_APP_SETTINGS.groupByDate,
    unreadOnly: typeof src.unreadOnly === 'boolean' ? src.unreadOnly : DEFAULT_APP_SETTINGS.unreadOnly,
    timelineOrder: normalizeEnum(src.timelineOrder, SETTING_ENUMS.timelineOrder, DEFAULT_APP_SETTINGS.timelineOrder),
    readLaterSort: normalizeEnum(src.readLaterSort, SETTING_ENUMS.readLaterSort, DEFAULT_APP_SETTINGS.readLaterSort),
    searchHighlightMatches: typeof src.searchHighlightMatches === 'boolean' ? src.searchHighlightMatches : DEFAULT_APP_SETTINGS.searchHighlightMatches,

    sidebarWidth: normalizeInt(src.sidebarWidth, 200, 340, DEFAULT_APP_SETTINGS.sidebarWidth),
    sidebarCollapsed: typeof src.sidebarCollapsed === 'boolean' ? src.sidebarCollapsed : DEFAULT_APP_SETTINGS.sidebarCollapsed,
    timelineWidth: normalizeInt(src.timelineWidth, 320, 520, DEFAULT_APP_SETTINGS.timelineWidth),
    timelineCollapsed: typeof src.timelineCollapsed === 'boolean' ? src.timelineCollapsed : DEFAULT_APP_SETTINGS.timelineCollapsed,
  }
}

export function applySettingsToDom(settings: AppSettings): void {
  if (typeof document === 'undefined') return
  const html = document.documentElement
  const effectiveTheme = resolveEffectiveTheme(settings.themeMode)
  html.setAttribute('data-theme', effectiveTheme)
  html.setAttribute('data-motion-reduce', settings.reduceMotion ? 'true' : 'false')
  html.setAttribute('data-glass', settings.glassEffect)
  html.setAttribute('data-reader-images', settings.readerImageMode)
  html.setAttribute('data-code-wrap', settings.readerCodeWrap ? 'on' : 'off')

  // Accent tokens via CSS color-mix for crisp light & dark contrast
  const accent = settings.accentColor
  html.style.setProperty('--lumi-accent', accent)
  html.style.setProperty(
    '--lumi-accent-hover',
    effectiveTheme === 'dark'
      ? `color-mix(in srgb, ${accent} 85%, white)`
      : `color-mix(in srgb, ${accent} 88%, black)`,
  )
  html.style.setProperty(
    '--lumi-accent-pressed',
    `color-mix(in srgb, ${accent} 78%, black)`,
  )
  html.style.setProperty(
    '--lumi-accent-soft',
    effectiveTheme === 'dark'
      ? `color-mix(in srgb, ${accent} 16%, transparent)`
      : `color-mix(in srgb, ${accent} 11%, transparent)`,
  )
  html.style.setProperty(
    '--lumi-accent-text',
    effectiveTheme === 'dark'
      ? `color-mix(in srgb, ${accent} 82%, white)`
      : `color-mix(in srgb, ${accent} 88%, black)`,
  )
  html.style.setProperty(
    '--lumi-focus-ring',
    `color-mix(in srgb, ${accent} 42%, transparent)`,
  )
  html.style.setProperty('--lumi-accent-contrast', '#ffffff')

  // UI font & scale
  html.style.fontSize = `${settings.uiFontSize}px`
  document.body?.style.setProperty('font-family', UI_FONT_MAP[settings.uiFontStack])

  // Reader typography variables
  html.style.setProperty('--lumi-reader-font-family', READER_FONT_CSS_MAP[settings.readerFontFamily])
  html.style.setProperty('--lumi-reader-font-size', `${settings.readerFontSize}px`)
  html.style.setProperty('--lumi-reader-line-height', String(settings.readerLineHeight))
  html.style.setProperty('--lumi-reader-paragraph-spacing', `${settings.readerParagraphSpacing}em`)
  html.style.setProperty('--lumi-reader-content-width', `${settings.readerContentWidth}px`)
  html.style.setProperty('--lumi-reader-page-margin', `${settings.readerPageMargin}px`)
  html.style.setProperty('--lumi-reader-text-align', settings.readerJustify ? 'justify' : 'start')
  html.style.setProperty('--lumi-reader-text-indent', settings.readerTextIndent === '2em' ? '2em' : '0')

  if (settings.readerBackground === 'follow') {
    html.removeAttribute('data-reader')
    html.style.removeProperty('--lumi-reader-bg')
    html.style.removeProperty('--lumi-reader-text')
  } else if (settings.readerBackground === 'custom') {
    html.setAttribute('data-reader', 'custom')
    html.style.setProperty('--lumi-reader-bg', settings.readerBackgroundCustom)
    html.style.removeProperty('--lumi-reader-text')
  } else {
    const preset = READER_BG_PRESETS[settings.readerBackground]
    html.setAttribute('data-reader', settings.readerBackground)
    html.style.setProperty('--lumi-reader-bg', preset.bg)
    html.style.setProperty('--lumi-reader-text', preset.text)
  }
}

function loadFromStorage(): AppSettings {
  if (typeof localStorage === 'undefined') return { ...DEFAULT_APP_SETTINGS }
  try {
    const raw = localStorage.getItem(SETTINGS_STORAGE_KEY)
    if (!raw) return { ...DEFAULT_APP_SETTINGS }
    const parsed = JSON.parse(raw) as Record<string, unknown>
    return sanitizeSettings(parsed)
  } catch {
    return { ...DEFAULT_APP_SETTINGS }
  }
}

function saveToStorage(settings: AppSettings): void {
  if (typeof localStorage === 'undefined') return
  try {
    localStorage.setItem(SETTINGS_STORAGE_KEY, JSON.stringify(settings))
  } catch {
    /* quota / private browsing */
  }
}

type LocalMutationListener = (patch: Partial<AppSettings>) => void
const mutationListeners = new Set<LocalMutationListener>()

export function onLocalSettingsMutated(listener: LocalMutationListener): () => void {
  mutationListeners.add(listener)
  return () => {
    mutationListeners.delete(listener)
  }
}

interface AppSettingsStoreState {
  settings: AppSettings
  resolvedTheme: 'light' | 'dark'
  updateSettings: (patch: Partial<AppSettings>, options?: { fromServer?: boolean }) => void
  resetSettings: (options?: { fromServer?: boolean }) => void
}

export const useAppSettings = create<AppSettingsStoreState>((set, get) => {
  const initial = loadFromStorage()
  return {
    settings: initial,
    resolvedTheme: resolveEffectiveTheme(initial.themeMode),

    updateSettings: (patch, options) => {
      const merged = sanitizeSettings({ ...get().settings, ...patch })
      saveToStorage(merged)
      applySettingsToDom(merged)
      set({
        settings: merged,
        resolvedTheme: resolveEffectiveTheme(merged.themeMode),
      })
      if (!options?.fromServer) {
        for (const fn of mutationListeners) fn(patch)
      }
    },

    resetSettings: (options) => {
      const fresh = { ...DEFAULT_APP_SETTINGS }
      saveToStorage(fresh)
      applySettingsToDom(fresh)
      set({
        settings: fresh,
        resolvedTheme: resolveEffectiveTheme(fresh.themeMode),
      })
      if (!options?.fromServer) {
        for (const fn of mutationListeners) fn(fresh)
      }
    },
  }
})

export function initAppSettings(): void {
  applySettingsToDom(useAppSettings.getState().settings)
}

export function watchSystemTheme(): () => void {
  if (typeof window === 'undefined' || typeof window.matchMedia !== 'function') {
    return () => {}
  }
  const mql = window.matchMedia('(prefers-color-scheme: dark)')
  const onChange = () => {
    const state = useAppSettings.getState()
    if (state.settings.themeMode === 'system') {
      applySettingsToDom(state.settings)
      useAppSettings.setState({
        resolvedTheme: resolveEffectiveTheme('system'),
      })
    }
  }
  mql.addEventListener('change', onChange)
  return () => mql.removeEventListener('change', onChange)
}
