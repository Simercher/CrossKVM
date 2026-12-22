import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { afterEach, describe, expect, it } from 'vitest'
import { EdgeLockCard } from '../src/components/EdgeLockCard'
import { SettingsPage } from '../src/components/SettingsPage'
import { setLocale } from '../src/i18n'
import { enMessages } from '../src/i18n/en'
import { translateRuntimeMessage } from '../src/i18n/runtime-messages'
import { actionSchema } from '../src/shared/actions'
import { configSchema, defaultConfig } from '../src/shared/config'
import type { Config, Snapshot } from '../src/shared/types'

function snapshot(config: Partial<Config> = {}, extra: Partial<Snapshot> = {}) {
  return {
    config: { ...defaultConfig('desktop'), ...config },
    platform: 'darwin',
    running: false,
    connected: false,
    engine: 'stopped',
    edgeLocked: false,
    peer: null,
    cursorDisplays: [],
    sessionLayout: null,
    dependencies: { deskflow: true, displayControl: true, accessibility: true },
    diagnostics: { directory: '', error: null },
    logs: [],
    preview: false,
    ...extra,
  } as unknown as Snapshot
}

const renderCard = (state: Snapshot) =>
  renderToStaticMarkup(createElement(EdgeLockCard, { state, busy: false, onAction: () => {} }))

const renderSettings = (state: Snapshot) =>
  renderToStaticMarkup(
    createElement(SettingsPage, {
      state,
      busy: false,
      tab: 'general',
      onTabChange: () => {},
      checkingAccessibility: false,
      execute: async () => true,
      onAction: () => {},
    }),
  )

const toggle = (html: string) => html.match(/<button[^>]*role="switch"[^>]*>/)?.[0]
const lockShortcutSelect = (html: string) =>
  html.split(/边界锁定快捷键|Edge lock hotkey/)[1]?.match(/<button[^>]*role="combobox"[^>]*>/)?.[0]

describe('edge lock', () => {
  afterEach(() => setLocale('zh-CN'))

  it('defaults to Control+Option+L, including for settings saved without the field', () => {
    const config = defaultConfig('desktop')
    const { lockShortcut: _, ...legacy } = config
    expect(config.lockShortcut).toBe('control+alt+L')
    expect(configSchema.parse(legacy).lockShortcut).toBe('control+alt+L')
  })

  it('accepts letters and function keys and rejects other hotkeys', () => {
    const config = defaultConfig('desktop')
    for (const lockShortcut of ['control+alt+K', 'control+alt+shift+K', 'control+alt+F8'])
      expect(configSchema.safeParse({ ...config, lockShortcut }).success).toBe(true)
    for (const lockShortcut of ['', 'L', 'alt+L', 'control+alt+l', 'control+alt+F20'])
      expect(configSchema.safeParse({ ...config, lockShortcut }).success).toBe(false)
  })

  it('rejects a hotkey that is already used on the provider, in both languages', () => {
    const conflict = { ...defaultConfig('desktop'), lockShortcut: 'control+alt+F10' }
    const messages = (config: Config) =>
      configSchema.safeParse(config).error?.issues.map((issue) => issue.message)
    expect(messages(conflict)).toContain('边界锁定快捷键与切换快捷键相同，请选择其他组合')
    expect(
      configSchema.safeParse({ ...conflict, lockShortcut: 'control+alt+shift+L' }).success,
    ).toBe(false)
    expect(configSchema.safeParse({ ...conflict, role: 'client' }).success).toBe(true)
    for (const lockShortcut of [conflict.shortcut, 'control+alt+shift+L'])
      expect(
        configSchema.safeParse({ ...conflict, mode: 'display-only', lockShortcut }).success,
      ).toBe(true)
    setLocale('en')
    expect(messages(conflict)).toContain(
      'The edge lock hotkey is the same as the switch hotkey. Choose another combination',
    )
  })

  it('accepts only an explicit target state', () => {
    expect(actionSchema.parse({ type: 'setEdgeLock', locked: true })).toEqual({
      type: 'setEdgeLock',
      locked: true,
    })
    expect(actionSchema.safeParse({ type: 'setEdgeLock' }).success).toBe(false)
  })

  it('shows the state reported by the backend, while stopped and while sharing', () => {
    for (const running of [false, true]) {
      expect(toggle(renderCard(snapshot({}, { running })))).toContain('aria-checked="false"')
      const locked = toggle(renderCard(snapshot({}, { running, edgeLocked: true })))
      expect(locked).toContain('aria-checked="true"')
      expect(locked).not.toContain('disabled=""')
    }
  })

  it('leaves the switch to the provider on a receiver', () => {
    const html = renderCard(snapshot({ role: 'client' }, { edgeLocked: true }))
    expect(toggle(html)).toContain('disabled=""')
    expect(toggle(html)).toContain('aria-checked="false"')
    expect(html).toContain('由键鼠提供端控制')
  })

  it('labels the switch and the hotkey in both languages', () => {
    expect(renderCard(snapshot())).toContain('边界锁定')
    expect(renderSettings(snapshot())).toContain('边界锁定快捷键')
    setLocale('en')
    for (const html of [renderCard(snapshot()), renderCard(snapshot({ role: 'client' }))]) {
      expect(html).toContain('Edge Lock')
      expect(html).not.toMatch(/[\u4e00-\u9fff]/)
    }
    expect(renderSettings(snapshot())).toContain('Edge lock hotkey')
  })

  it('edits the hotkey only on the provider while sharing is stopped', () => {
    expect(lockShortcutSelect(renderSettings(snapshot()))).not.toContain('disabled=""')
    expect(lockShortcutSelect(renderSettings(snapshot({}, { running: true })))).toContain(
      'disabled=""',
    )
    expect(lockShortcutSelect(renderSettings(snapshot({ role: 'client' })))).toContain(
      'disabled=""',
    )
  })

  it('explains a conflicting hotkey in the settings', () => {
    const conflict = '边界锁定快捷键与切换快捷键相同'
    expect(renderSettings(snapshot())).not.toContain(conflict)
    expect(renderSettings(snapshot({ lockShortcut: 'control+alt+F10' }))).toContain(conflict)
  })

  it('translates every string of the new card and the backend messages', () => {
    const source = readFileSync(resolve('src/components/EdgeLockCard.tsx'), 'utf8')
    const keys = [...source.matchAll(/\bt\(\s*'([^']+)'/g)].map((match) => match[1])
    expect(keys.length).toBeGreaterThan(0)
    for (const key of keys) expect(enMessages[key], key).toBeTruthy()
    setLocale('en')
    for (const message of [
      '边界锁定快捷键格式无效',
      '边界锁定快捷键与切换快捷键相同，请选择其他组合',
      '边界锁定快捷键与锁定 Windows 接收端的快捷键相同，请选择其他组合',
      '键鼠引擎没有确认边界锁定的更改，边界可能仍被锁定；请重试，若仍失败请重新开始共享',
      '共享运行时，当前系统只能用快捷键更改边界锁定',
      '保存边界锁定状态失败：磁盘已满',
      '边界锁定快捷键注册失败，将自动重试：占用',
    ])
      expect(translateRuntimeMessage(message), message).not.toBe(message)
  })
})
