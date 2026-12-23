import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { createElement, isValidElement, type ReactNode } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest'
import { DashboardPage } from '../src/components/DashboardPage'
import { GameModeCard } from '../src/components/GameModeCard'
import { SettingsPage } from '../src/components/SettingsPage'
import { setLocale } from '../src/i18n'
import { enMessages } from '../src/i18n/en'
import { translateRuntimeMessage } from '../src/i18n/runtime-messages'
import { actionSchema } from '../src/shared/actions'
import { configSchema, defaultConfig, GAME_SHORTCUTS } from '../src/shared/config'
import type { Action, Config, Snapshot } from '../src/shared/types'

interface SelectProps {
  value: string
  disabled?: boolean
  onValueChange: (value: string) => void
  options: { value: string; label: string; disabled?: boolean }[]
}
interface ButtonProps {
  children?: ReactNode
  disabled?: boolean
  onClick?: () => void
}

// Static rendering has no events, so the controls hand their props to the test.
const rendered = vi.hoisted(() => ({
  selects: [] as unknown[],
  buttons: [] as unknown[],
  draft: {} as unknown,
  patch: vi.fn(),
}))

vi.mock('../src/components/ui/primitives', async (importOriginal) => ({
  ...(await importOriginal<object>()),
  FlatSelect: (props: unknown) => {
    rendered.selects.push(props)
    return null
  },
  Button: (props: unknown) => {
    rendered.buttons.push(props)
    return null
  },
}))

vi.mock('../src/hooks/useConfigDraft', () => ({
  useConfigDraft: () => ({
    draft: rendered.draft,
    patch: rendered.patch,
    value: () => rendered.draft,
    reset: () => {},
    dirty: true,
  }),
}))

function snapshot(config: Partial<Config> = {}, extra: Partial<Snapshot> = {}) {
  return {
    config: { ...defaultConfig('desktop'), ...config },
    platform: 'darwin',
    running: true,
    connected: true,
    engine: 'ready',
    edgeLocked: false,
    gameMode: false,
    peer: null,
    monitors: [],
    cursorDisplays: [],
    sessionLayout: null,
    dependencies: { deskflow: true, displayControl: true, accessibility: true },
    diagnostics: { directory: '', error: null },
    logs: [],
    preview: false,
    ...extra,
  } as unknown as Snapshot
}

const renderCard = (state: Snapshot, busy = false) =>
  renderToStaticMarkup(createElement(GameModeCard, { state, busy, onAction: () => {} }))
const toggle = (html: string) => html.match(/<button[^>]*role="switch"[^>]*>/)?.[0]

function findSwitch(node: ReactNode): ((on: boolean) => void) | undefined {
  if (Array.isArray(node)) return node.map(findSwitch).find(Boolean)
  if (!isValidElement<{ children?: ReactNode; onCheckedChange?: (on: boolean) => void }>(node))
    return undefined
  return node.props.onCheckedChange ?? findSwitch(node.props.children)
}

function openSettings(config: Partial<Config> = {}, extra: Partial<Snapshot> = {}) {
  rendered.selects.length = 0
  rendered.buttons.length = 0
  const onAction = vi.fn<(action: Action) => void>()
  const state = snapshot(config, { running: false, engine: 'stopped', ...extra })
  rendered.draft = state.config
  const html = renderToStaticMarkup(
    createElement(SettingsPage, {
      state,
      busy: false,
      tab: 'general',
      onTabChange: () => {},
      checkingAccessibility: false,
      execute: async () => true,
      onAction,
    }),
  )
  const having = (shortcut: string) =>
    (rendered.selects as SelectProps[]).find((s) => s.options.some((o) => o.value === shortcut))
  const save = (rendered.buttons as ButtonProps[]).find((b) => b.children === '保存共享设置')
  return {
    html,
    onAction,
    save,
    lock: having('control+alt+L'),
    game: having('control+alt+shift+G'),
  }
}

describe('game mode', () => {
  beforeEach(() => rendered.patch.mockClear())
  afterEach(() => setLocale('zh-CN'))

  it('defaults to Control+Option+G, including for settings saved without the field', () => {
    const { gameShortcut, ...legacy } = defaultConfig('desktop')
    expect(gameShortcut).toBe('control+alt+G')
    expect(configSchema.parse(legacy).gameShortcut).toBe('control+alt+G')
  })

  it('accepts only the listed hotkeys', () => {
    const config = defaultConfig('desktop')
    expect(GAME_SHORTCUTS).toHaveLength(6)
    for (const gameShortcut of GAME_SHORTCUTS)
      expect(configSchema.safeParse({ ...config, gameShortcut }).success).toBe(true)
    for (const gameShortcut of ['', 'G', 'control+alt+K', 'control+alt+F12'])
      expect(configSchema.safeParse({ ...config, gameShortcut }).success).toBe(false)
  })

  it('accepts only an explicit target state', () => {
    const action = { type: 'setGameMode', enabled: true }
    expect(actionSchema.parse(action)).toEqual(action)
    expect(actionSchema.safeParse({ type: 'setGameMode' }).success).toBe(false)
  })

  it('shows the state reported by the backend and sends the one the user chose', () => {
    for (const enabled of [true, false]) {
      const state = snapshot({}, { gameMode: !enabled })
      expect(toggle(renderCard(state))).toContain(`aria-checked="${!enabled}"`)
      expect(toggle(renderCard(state))).not.toContain('disabled=""')
      const onAction = vi.fn<(action: Action) => void>()
      findSwitch(GameModeCard({ state, busy: false, onAction }))?.(enabled)
      expect(onAction.mock.calls).toEqual([[{ type: 'setGameMode', enabled }]])
    }
  })

  it('exists only on a Mac that is the host', () => {
    const dashboard = (state: Snapshot) =>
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
    const label = 'aria-label="游戏模式"'
    expect(dashboard(snapshot())).toContain(label)
    for (const state of [
      snapshot({ role: 'client' }),
      snapshot({}, { platform: 'win32' }),
      snapshot({ mode: 'display-only' }),
    ])
      expect(dashboard(state)).not.toContain(label)
  })

  it('explains why it cannot be turned on', () => {
    for (const engine of ['stopped', 'starting', 'error'] as const) {
      const html = renderCard(snapshot({}, { engine }))
      expect(toggle(html)).toContain('disabled=""')
      expect(html).toContain('开始共享并连接后')
    }
    const external = renderCard(snapshot({ deskflowPath: '/opt/deskflow-core' }))
    expect(toggle(external)).toContain('disabled=""')
    expect(external).toContain('外部引擎不支持')
    expect(toggle(renderCard(snapshot(), true))).toContain('disabled=""')
    // It can still be turned off while the engine reconnects.
    const reconnecting = renderCard(snapshot({}, { engine: 'starting', gameMode: true }))
    expect(toggle(reconnecting)).not.toContain('disabled=""')
  })

  it('lists the hotkeys from the design and saves the selected one', () => {
    const { lock, game, save } = openSettings()
    expect(game?.options.map((o) => o.value)).toEqual([...GAME_SHORTCUTS])
    expect(lock?.options.map((o) => o.value)).toEqual(
      ['L', 'K', 'shift+K', 'F8', 'F9', 'F10', 'F11'].map((key) => `control+alt+${key}`),
    )
    expect([lock, game].flatMap((s) => s?.options).filter((o) => o?.disabled)).toEqual([])
    expect(save?.disabled).toBe(false)
    game?.onValueChange('control+alt+F9')
    expect(rendered.patch.mock.calls).toEqual([[{ gameShortcut: 'control+alt+F9' }]])
  })

  it('greys out and names a hotkey that the other feature uses, in both pickers', () => {
    setLocale('en')
    const { lock, game } = openSettings({
      lockShortcut: 'control+alt+F8',
      gameShortcut: 'control+alt+F10',
    })
    const disabled = (select?: SelectProps) => select?.options.filter((o) => o.disabled)
    expect(disabled(game)).toEqual([
      { value: 'control+alt+F8', label: 'Ctrl + Alt + F8 (Used by Edge Lock)', disabled: true },
    ])
    expect(disabled(lock)).toEqual([
      { value: 'control+alt+F10', label: 'Ctrl + Alt + F10 (Used by Game Mode)', disabled: true },
    ])
  })

  it('does not save the same hotkey for both, but ignores it where there is no game mode', () => {
    const same = { lockShortcut: 'control+alt+F8', gameShortcut: 'control+alt+F8' }
    const { html, save, onAction } = openSettings(same)
    expect(html).toContain('游戏模式和边界锁定的快捷键不能相同')
    expect(save?.disabled).toBe(true)
    save?.onClick?.()
    expect(onAction).not.toHaveBeenCalled()
    const windows = openSettings(same, { platform: 'win32' })
    expect(windows.save?.disabled).toBe(false)
    expect(windows.game).toBeUndefined()
    expect(windows.lock?.options.some((o) => o.disabled)).toBe(false)
  })

  it('changes the hotkey only while sharing is stopped', () => {
    expect(openSettings().game?.disabled).toBe(false)
    expect(openSettings({}, { running: true }).game?.disabled).toBe(true)
  })

  it('translates every new string and backend message', () => {
    const keys = ['GameModeCard', 'SettingsPage'].flatMap((name) => {
      const source = readFileSync(resolve(`src/components/${name}.tsx`), 'utf8')
      return [...source.matchAll(/\bt\(\s*'([^']*游戏[^']*|已用于[^']+)'/g)].map((m) => m[1]!)
    })
    expect(keys.length).toBeGreaterThan(6)
    for (const key of [...keys, '更改游戏模式']) expect(enMessages[key], key).toBeTruthy()
    setLocale('en')
    expect(renderCard(snapshot())).toContain('Game Mode')
    for (const engine of ['ready', 'stopped'] as const)
      expect(renderCard(snapshot({}, { engine }))).not.toMatch(/[\u4e00-\u9fff]/)
    for (const message of [
      '键鼠引擎没有确认游戏模式的更改，边界可能仍被锁定；请重试，若仍失败请重新开始共享',
      '只有作为键鼠提供端的 Mac 支持游戏模式',
      '只有 Mac 支持游戏模式',
      '外部引擎不支持游戏模式，请改用内置引擎',
      '请先开始共享，连接后再开启游戏模式',
      '游戏模式快捷键无效',
      '游戏模式和边界锁定的快捷键不能相同',
    ])
      expect(translateRuntimeMessage(message), message).not.toMatch(/[\u4e00-\u9fff]/)
  })
})
