import { readFileSync } from 'node:fs'
import { join } from 'node:path'
import { describe, expect, it } from 'vitest'
import catalog from '../src/i18n/backend-messages.json'
import peerCatalog from '../src/i18n/peer-messages.json'
import { enMessages } from '../src/i18n/en'
import { zhTwMessages } from '../src/i18n/zh-tw'
import {
  HAN,
  frontendStrings,
  nativeEnglishErrors,
  nativeStrings,
  placeholders,
  projectRoot,
  rustStrings,
  skeleton,
  sourceFiles,
  type SourceString,
} from './support/source-strings'

interface BackendTranslation {
  en: string
  'zh-TW': string
  'zh-CN'?: string
}
const backend: Record<string, BackendTranslation> = { ...catalog, ...peerCatalog }
const backendSkeletons = new Set(Object.keys(backend).map(skeleton))
const place = ({ file, line, text }: SourceString) => `${file}:${line} ${text}`

// Strings that are never shown as they stand.
const BACKEND_INTERNAL = new Set([
  // The Windows service manager stores this name; the app does not show it.
  'Deskflow DDC 安全桌面 ({})',
  // `<stage>失败`: the catalog holds one entry for each stage.
  '{}失败',
])
const FRONTEND_INTERNAL = new Set([
  // Each language is listed under its own name.
  '简体中文',
  '繁體中文',
  // Device names are compared with these words, not labelled with them.
  '笔记本',
  '台式',
  // Earlier messages of the other computer that the guidance still recognizes.
  '非活动输入口代理切屏失败',
  '不支持从非活动口接收 DDC',
  '仍停留在原画面',
  '已与 ',
])

// Simplified forms that Traditional Chinese text never contains.
const SIMPLIFIED_ONLY =
  /[设显输连换请启务应过还这进远机检测状态项页键盘标对话时间无续终断线边缘认证码钥长选择说错误级权辅记录动内户导传贴发统计仅让见开关闭运亲门问图层电脑网络构]/u

describe('translation dictionaries', () => {
  it('translates every UI message into both languages with the same placeholders', () => {
    const keys = new Set([...Object.keys(enMessages), ...Object.keys(zhTwMessages)])
    const bad = [...keys].filter((key) =>
      [enMessages[key], zhTwMessages[key]].some(
        (text) => !text?.trim() || `${placeholders(text)}` !== `${placeholders(key)}`,
      ),
    )
    expect(bad).toEqual([])
  })

  it('translates every backend message into both languages with the same placeholders', () => {
    // The wording of PowerShell around an error names an argument count that nobody needs.
    const wrapped = (key: string) =>
      key.includes('{value2}') && /argument\(s\)|个参数调用/.test(key)
    const entries = Object.entries(backend).filter(([key]) => !wrapped(key))
    const bad = entries.filter(([key, entry]) =>
      [entry.en, entry['zh-TW'], entry['zh-CN'] ?? key].some(
        (text) => !text?.trim() || `${placeholders(text)}` !== `${placeholders(key)}`,
      ),
    )
    expect(bad).toEqual([])
    expect(backendSkeletons.size).toBe(Object.keys(backend).length)
  })

  it('keeps Chinese out of the English texts', () => {
    const texts = [...Object.values(enMessages), ...Object.values(backend).map((entry) => entry.en)]
    expect(texts.filter((text) => HAN.test(text))).toEqual([])
  })

  it('keeps Simplified characters out of the Traditional texts', () => {
    const texts = [
      ...Object.values(zhTwMessages),
      ...Object.values(backend).map((entry) => entry['zh-TW']),
    ]
    expect(texts.filter((text) => SIMPLIFIED_ONLY.test(text))).toEqual([])
  })
})

describe('source texts', () => {
  it('has a translation for every Chinese text of the window', () => {
    const known = new Set([
      ...Object.keys(enMessages),
      ...[...Object.keys(enMessages), ...Object.keys(backend)].map(skeleton),
    ])
    const missing = frontendStrings().filter(
      ({ kind, text }) =>
        !FRONTEND_INTERNAL.has(text) &&
        !(kind === 'template' ? known.has(skeleton(text)) : text in enMessages || text in backend),
    )
    expect(missing.map(place)).toEqual([])
  })

  it('never writes Chinese straight into the markup', () => {
    const raw = frontendStrings().filter(({ kind }) => kind === 'jsx')
    expect(raw.map(place)).toEqual([])
  })

  it('has a translation for every Chinese text of the backend and the native helpers', () => {
    const sources = [...rustStrings(), ...nativeStrings()]
    expect(sources.length).toBeGreaterThan(800)
    const missing = sources.filter(({ text }) => {
      const key = skeleton(text)
      return (
        !backendSkeletons.has(key) &&
        !backendSkeletons.has(`${key}{}`) &&
        !BACKEND_INTERNAL.has(key)
      )
    })
    expect(missing.map(place)).toEqual([])
  })

  it('translates the English errors of the native helpers into both Chinese scripts', () => {
    const errors = nativeEnglishErrors()
    expect(errors.length).toBeGreaterThanOrEqual(19)
    for (const text of [...errors, 'External display']) {
      const key = Object.keys(backend).find((source) =>
        [text, `${text}{}`].includes(skeleton(source)),
      )
      expect(key, text).toBeDefined()
      expect(HAN.test(backend[key!]['zh-CN'] ?? ''), text).toBe(true)
      expect(HAN.test(backend[key!]['zh-TW']), text).toBe(true)
    }
  })

  // Errors and log entries stay in the source language and are translated where they are shown.
  // The send panel translates its own view as well. Everything else in the desktop layer goes to
  // a menu, window or notice directly.
  it('translates the texts the desktop layer shows by itself', () => {
    const translated = /\btr(?:_label)?\(\s*(?:&?format!\(\s*)?$/
    const reported =
      /\b(?:anyhow!|bail!|ensure!|context|log|log_failure|Err|eprintln!|expect|with_context|map_err|publish_for)\(|\bview\.message = |\blet reason = if /
    const raw = rustStrings('src-tauri/src/desktop')
      .concat(
        rustStrings().filter(({ file }) => /src\/(desktop|runtime\/return_notice)\.rs$/.test(file)),
      )
      .filter(({ before }) => !translated.test(before) && !reported.test(before))
    expect(raw.map(place)).toEqual([])
  })

  // Needs a running app to check directly: what depends on the language is refreshed on a change,
  // and the language is known before the first text is shown.
  it('applies a language change to every part of the desktop layer', () => {
    const desktop = readFileSync(join(projectRoot, 'src-tauri/src/desktop.rs'), 'utf8')
    const command = desktop.match(/\nasync fn set_locale\([\s\S]*?\n\}/)![0]
    for (const call of [
      'i18n::set_locale(',
      'i18n::remember(',
      'controls.sync(',
      'sync_tray_tooltip(',
      'clipboard_notice::refresh_locale(',
      'file_send::refresh_locale(',
      'display_source::refresh_locale(',
      'install_app_menu(',
    ])
      expect(command).toContain(call)
    expect(desktop).toMatch(/generate_handler!\[[^\]]*\bset_locale\b/)
    const initialize = desktop.indexOf('i18n::initialize(')
    expect(initialize).toBeGreaterThan(0)
    expect(initialize).toBeLessThan(desktop.indexOf('Runtime::new('))
    const panel = readFileSync(join(projectRoot, 'src-tauri/src/desktop/file_send.rs'), 'utf8')
    expect(panel).toMatch(/emit_to\(LABEL, "locale-changed", crate::i18n::current\(\)\.name\(\)\)/)
  })

  it('leaves no Chinese in native windows, which get their texts from the backend', () => {
    const popover = nativeStrings().filter(({ file }) => file.endsWith('mac-source-popover.m'))
    expect(popover.map(place)).toEqual([])
  })

  it('gives macOS the network permission text in every language', () => {
    const config = JSON.parse(readFileSync(join(projectRoot, 'src-tauri/tauri.conf.json'), 'utf8'))
    const files: Record<string, string> = config.bundle.macOS.files
    for (const language of ['en', 'zh-Hans', 'zh-Hant']) {
      const file = files[`Resources/${language}.lproj/InfoPlist.strings`]
      const text = readFileSync(join(projectRoot, 'src-tauri', file), 'utf8')
      expect(text).toContain('"NSLocalNetworkUsageDescription" = ')
      expect(HAN.test(text)).toBe(language !== 'en')
    }
  })

  it('does not decide texts by comparing with one language', () => {
    const offenders = sourceFiles('src', /\.tsx$/).filter((file) =>
      /isEnglish|locale\.value ===|currentLocale === 'en'/.test(readFileSync(file, 'utf8')),
    )
    expect(offenders.map((file) => file.replace(join(projectRoot, '/'), ''))).toEqual([])
  })
})
