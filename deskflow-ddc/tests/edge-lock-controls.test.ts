import { createElement, isValidElement, type ReactElement, type ReactNode } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import { DashboardPage } from '../src/components/DashboardPage'
import { EdgeLockCard } from '../src/components/EdgeLockCard'
import { SettingsPage } from '../src/components/SettingsPage'
import { defaultConfig } from '../src/shared/config'
import type { Action, Config, Snapshot } from '../src/shared/types'

interface SelectProps {
  value: string
  onValueChange: (value: string) => void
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
    logs: [],
    preview: false,
    ...extra,
  } as unknown as Snapshot
}

function findSwitch(node: ReactNode): ReactElement<{ onCheckedChange: (on: boolean) => void }> {
  const search = (current: ReactNode): ReactNode => {
    if (Array.isArray(current)) return current.map(search).find(Boolean)
    if (!isValidElement<{ children?: ReactNode; onCheckedChange?: unknown }>(current)) return null
    return current.props.onCheckedChange ? current : search(current.props.children)
  }
  return search(node) as ReturnType<typeof findSwitch>
}

function openSettings(lockShortcut: string) {
  const onAction = vi.fn<(action: Action) => void>()
  const draft = { ...defaultConfig('desktop'), lockShortcut }
  rendered.draft = draft
  renderToStaticMarkup(
    createElement(SettingsPage, {
      state: snapshot(),
      busy: false,
      tab: 'general',
      onTabChange: () => {},
      checkingAccessibility: false,
      execute: async () => true,
      onAction,
    }),
  )
  const select = (rendered.selects as SelectProps[]).find((props) => props.value === lockShortcut)
  const save = (rendered.buttons as ButtonProps[]).find(
    (props) => props.children === '保存共享设置',
  )
  return { draft, onAction, select, save }
}

describe('edge lock controls', () => {
  beforeEach(() => {
    rendered.selects.length = 0
    rendered.buttons.length = 0
    rendered.patch.mockClear()
  })

  it('sends the state the user chose with the window switch', () => {
    for (const locked of [true, false]) {
      const onAction = vi.fn<(action: Action) => void>()
      const card = EdgeLockCard({
        state: snapshot({}, { edgeLocked: !locked }),
        busy: false,
        onAction,
      })
      findSwitch(card).props.onCheckedChange(locked)
      expect(onAction.mock.calls).toEqual([[{ type: 'setEdgeLock', locked }]])
    }
  })

  it('shows the switch in the main window', () => {
    const dashboard = (edgeLocked: boolean) =>
      renderToStaticMarkup(
        createElement(DashboardPage, {
          state: snapshot({}, { edgeLocked }),
          busy: false,
          displayConfigured: true,
          onAction: () => {},
          onNavigate: () => {},
          onOpenDisplayPreset: () => {},
          onSwitch: () => {},
          onLockPeer: () => {},
        }),
      ).match(/<button[^>]*aria-label="边界锁定"[^>]*>/)?.[0]
    expect(dashboard(false)).toContain('aria-checked="false"')
    expect(dashboard(true)).toContain('aria-checked="true"')
  })

  it('puts the selected hotkey into the settings to be saved', () => {
    const { select } = openSettings('control+alt+L')
    select?.onValueChange('control+alt+K')
    expect(rendered.patch.mock.calls).toEqual([[{ lockShortcut: 'control+alt+K' }]])
  })

  it('saves a valid hotkey', () => {
    const { draft, onAction, save } = openSettings('control+alt+K')
    expect(save?.disabled).toBe(false)
    save?.onClick?.()
    expect(onAction.mock.calls).toEqual([[{ type: 'save', config: draft }]])
  })

  it('does not save a hotkey that is already used', () => {
    const { onAction, save } = openSettings(defaultConfig('desktop').shortcut)
    expect(save?.disabled).toBe(true)
    save?.onClick?.()
    expect(onAction).not.toHaveBeenCalled()
  })
})
