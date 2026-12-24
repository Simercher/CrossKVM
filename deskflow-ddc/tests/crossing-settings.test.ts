import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { DashboardPage } from '../src/components/DashboardPage'
import { MonitorTopology } from '../src/components/MonitorTopology'
import { SettingsPage } from '../src/components/SettingsPage'
import { setLocale } from '../src/i18n'
import { enMessages } from '../src/i18n/en'
import { zhTwMessages } from '../src/i18n/zh-tw'
import { configSchema, defaultConfig } from '../src/shared/config'
import { displayMappingValid } from '../src/shared/workspace'
import type { Config, Snapshot } from '../src/shared/types'

interface SelectProps {
  value: string
  disabled?: boolean
  options: { value: string; label: string }[]
}

// The options of a closed select are not in the static markup.
const selects = vi.hoisted(() => [] as unknown[])

vi.mock('../src/components/ui/primitives', async (importOriginal) => ({
  ...(await importOriginal<object>()),
  FlatSelect: (props: unknown) => {
    selects.push(props)
    return null
  },
}))

function snapshot(config: Partial<Config> = {}, extra: Partial<Snapshot> = {}) {
  return {
    config: { ...defaultConfig('desktop'), ...config },
    platform: 'darwin',
    running: false,
    connected: false,
    engine: 'stopped',
    edgeLocked: false,
    peer: null,
    monitors: [],
    cursorDisplays: [],
    sessionLayout: null,
    dependencies: { deskflow: true, displayControl: true, accessibility: true },
    diagnostics: { directory: '', error: null },
    clipboardSync: { kind: 'idle' },
    logs: [],
    preview: false,
    ...extra,
  } as unknown as Snapshot
}

const renderSettings = (state: Snapshot, tab: 'general' | 'pointer') =>
  renderToStaticMarkup(
    createElement(SettingsPage, {
      state,
      busy: false,
      tab,
      onTabChange: () => {},
      checkingAccessibility: false,
      execute: async () => true,
      onAction: () => {},
    }),
  )

const renderDashboard = (state: Snapshot) =>
  renderToStaticMarkup(
    createElement(DashboardPage, {
      state,
      busy: false,
      displayConfigured: true,
      onAction: () => {},
      onNavigate: () => {},
      onOpenDisplayPreset: () => {},
      onSwitch: () => {},
      onLockPeer: () => {},
    }),
  )

function crossingSelect(state: Snapshot) {
  selects.length = 0
  renderSettings(state, 'pointer')
  return (selects as SelectProps[]).find((props) =>
    props.options.some((option) => option.value === 'follow'),
  )
}

beforeEach(() => {
  selects.length = 0
})
afterEach(() => setLocale('zh-CN'))

describe('shared display behavior on mouse edge crossing', () => {
  it('offers switching together, as the recommended default, and input only', () => {
    setLocale('en')
    const select = crossingSelect(snapshot())
    expect(select?.value).toBe('follow')
    expect(select?.options.map((option) => option.value)).toEqual(['follow', 'manual'])
    expect(select?.options.map((option) => /recommended/i.test(option.label))).toEqual([
      true,
      false,
    ])
    for (const { label } of select!.options) expect(label).not.toMatch(/[\u4e00-\u9fff]/)
  })

  it('stays on input only for Signal Switch, old or new', () => {
    const { crossScreenVideo: _, ...unset } = {
      ...defaultConfig('desktop'),
      displayMethod: 'signal' as const,
      outputId: 'external',
    }
    const config = configSchema.parse(unset) as Config
    expect(config.crossScreenVideo).toBe('manual')
    expect(displayMappingValid(config)).toBe(true)
    const select = crossingSelect(snapshot(config))
    expect(select?.value).toBe('manual')
    expect(select?.disabled).toBe(true)
  })

  it('names the ways that still switch the picture', () => {
    const footer = (crossScreenVideo: Config['crossScreenVideo']) =>
      renderToStaticMarkup(
        createElement(MonitorTopology, {
          state: snapshot({ crossScreenVideo }, { connected: true, engine: 'ready' }),
          busy: false,
          onSwitch: () => {},
          onNavigate: () => {},
          onDetectSource: () => {},
          onConfirmSource: () => {},
        } as unknown as Parameters<typeof MonitorTopology>[0]),
      )
    expect(footer('manual')).toContain('边缘只转移键鼠，画面由按钮或托盘菜单切换')
    expect(footer('follow')).toContain('已启用鼠标跨屏时跟随切换画面')
  })
})

describe('no hotkey switches between the computers', () => {
  const modes = [{}, { role: 'client' }, { mode: 'display-only' }] as Partial<Config>[]

  it('shows none in the main window or the settings, in any mode', () => {
    for (const config of modes) {
      for (const html of [
        renderDashboard(snapshot(config)),
        renderSettings(snapshot(config), 'general'),
        renderSettings(snapshot(config), 'pointer'),
      ]) {
        expect(html).not.toContain('F10')
        expect(html).not.toContain('切换快捷键')
        expect(html).not.toContain('在两台电脑之间切换')
        expect(html).not.toContain('切换两个输入源')
      }
    }
  })

  it('keeps the emergency return and the edge lock hotkey with its choice of keys', () => {
    const html = renderSettings(snapshot(), 'general')
    expect(html).toContain('Ctrl + Alt + Esc')
    const lock = (selects as SelectProps[]).find((props) => props.value === 'control+alt+L')
    expect(lock?.options.length).toBeGreaterThan(1)
  })

  it('leaves no translation of a removed text and translates every new one', () => {
    const read = (file: string) => readFileSync(resolve('src/i18n', file), 'utf8')
    const removed = /F10|switch hotkey|切换快捷键|快捷键或按钮|按钮和快捷键/i
    for (const file of ['en.ts', 'zh-tw.ts']) expect(read(file), file).not.toMatch(removed)
    // Two messages of the Windows helper name its internal switch hotkey.
    expect(read('backend-messages.json')).not.toMatch(/F10|快捷键或按钮|按钮和快捷键/i)
    for (const key of [
      '允许边缘跟随键鼠切换画面（推荐）',
      '画面仅手动切换，边缘只转移键鼠',
      '边缘只转移键鼠，画面由按钮或托盘菜单切换',
    ])
      expect(enMessages[key] && zhTwMessages[key], key).toBeTruthy()
  })
})
