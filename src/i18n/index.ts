import { useSyncExternalStore } from 'react'
import { invoke } from '@tauri-apps/api/core'
import { listen } from '@tauri-apps/api/event'
import { enMessages } from './en'
import { zhTwMessages } from './zh-tw'

export type Locale = 'zh-CN' | 'zh-TW' | 'en'

const translations: Partial<Record<Locale, Record<string, string>>> = {
  'zh-TW': zhTwMessages,
  en: enMessages,
}
const STORAGE_KEY = 'deskflow-ddc.locale'
const DOCUMENT_LANG: Record<Locale, string> = {
  'zh-CN': 'zh-Hans',
  'zh-TW': 'zh-Hant',
  en: 'en',
}
const listeners = new Set<() => void>()

function isTauriRuntime() {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window
}

function isLocale(value: string | null): value is Locale {
  return value !== null && value in DOCUMENT_LANG
}

/** 系统语言 → 界面语言。与 src-tauri/src/i18n.rs 的 locale_for_system 规则相同。 */
export function localeForSystem(tag: string): Locale {
  const [language, ...subtags] = tag.toLowerCase().split(/[-_.@]/)
  if (language !== 'zh') return 'en'
  if (subtags.includes('hans')) return 'zh-CN'
  return subtags.some((subtag) => ['hant', 'tw', 'hk', 'mo'].includes(subtag)) ? 'zh-TW' : 'zh-CN'
}

export function detectInitialLocale(): Locale {
  if (typeof window !== 'undefined') {
    try {
      const saved = window.localStorage.getItem(STORAGE_KEY)
      if (isLocale(saved)) return saved
    } catch {
      // Ignore restricted storage environments.
    }
    const navLang =
      typeof navigator !== 'undefined'
        ? navigator.language || navigator.languages?.[0] || ''
        : ''
    if (navLang) {
      return localeForSystem(navLang)
    }
  }
  return 'zh-CN'
}

let currentLocale: Locale = detectInitialLocale()

function notifyListeners() {
  for (const listener of listeners) listener()
}

export function subscribeLocale(listener: () => void) {
  listeners.add(listener)
  return () => {
    listeners.delete(listener)
  }
}

export function getLocale(): Locale {
  return currentLocale
}

export function useLocale(): Locale {
  return useSyncExternalStore(subscribeLocale, getLocale, getLocale)
}

export const locale = {
  get value(): Locale {
    return currentLocale
  },
  set value(next: Locale) {
    setLocale(next)
  },
}

export const isEnglish = {
  get value(): boolean {
    return currentLocale === 'en'
  },
}

function applyDocumentLang(next: Locale) {
  if (typeof document !== 'undefined') {
    document.documentElement.lang = DOCUMENT_LANG[next]
  }
}

export async function syncBackendLocale(next: Locale = currentLocale) {
  applyDocumentLang(next)
  if (!isTauriRuntime()) return
  try {
    await invoke('set_locale', { locale: next })
  } catch {
    // Non-fatal in preview or older desktop host.
  }
}

export function setLocale(next: Locale) {
  if (currentLocale !== next) {
    currentLocale = next
    notifyListeners()
  }
  if (typeof window !== 'undefined') {
    try {
      window.localStorage.setItem(STORAGE_KEY, next)
    } catch {
      // Ignore storage errors.
    }
  }
  void syncBackendLocale(next)
}

/** The send panel is a window of its own, so it hears of a language change from the backend. */
export async function followBackendLocale(): Promise<void> {
  if (!isTauriRuntime()) return
  try {
    await listen<string>(
      'locale-changed',
      ({ payload }) => {
        if (!isLocale(payload) || payload === currentLocale) return
        currentLocale = payload
        applyDocumentLang(payload)
        notifyListeners()
      },
      { target: 'file-send' },
    )
  } catch {
    // Non-fatal: the panel keeps the language it was opened with.
  }
}

export function toggleLocale() {
  setLocale(currentLocale === 'en' ? 'zh-CN' : 'en')
}

export function t(zhText: string, params?: Record<string, string | number>): string {
  const template = translations[currentLocale]?.[zhText] ?? zhText
  if (!params) return template
  return template.replace(/\{(\w+)\}/g, (_, key: string) =>
    key in params ? String(params[key]) : `{${key}}`,
  )
}
