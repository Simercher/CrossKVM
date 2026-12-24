import { createElement, type ComponentType, type ReactNode } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { afterEach, describe, expect, it, vi } from 'vitest'
import { DashboardPage } from '../src/components/DashboardPage'
import { DisplayPage } from '../src/components/DisplayPage'
import { FileSendStatus } from '../src/components/FileSendPanel'
import { FileTransferPage } from '../src/components/FileTransferPage'
import { DisplaySourcePicker } from '../src/components/DisplaySourcePicker'
import { MonitorTopology } from '../src/components/MonitorTopology'
import { PairingPage } from '../src/components/PairingPage'
import { RuntimeError } from '../src/components/RuntimeError'
import { SettingsPage } from '../src/components/SettingsPage'
import { AboutPage } from '../src/components/AboutPage'
import { previewSnapshot } from '../src/hooks/useBridge'
import { setLocale, type Locale } from '../src/i18n'
import type { Snapshot } from '../src/shared/types'
import { HAN } from './support/source-strings'

// Static markup leaves out closed selects and help popovers; write their content in place.
vi.mock('../src/components/ui/primitives', async (importOriginal) => ({
  ...(await importOriginal<object>()),
  FlatSelect: ({ options }: { options: { value: string; label: string; title?: string }[] }) =>
    createElement(
      'ul',
      null,
      options.map(({ value, label, title }) => createElement('li', { key: value, title }, label)),
    ),
}))
vi.mock('@radix-ui/react-popover', async (importOriginal) => {
  const inPlace = ({ children }: { children?: ReactNode }) => createElement('div', null, children)
  return { ...(await importOriginal<object>()), Portal: inPlace, Content: inPlace }
})

const output = {
  id: 'out',
  name: '外接屏幕 2',
  internal: false,
  unavailableReason: '键鼠引擎未运行',
  bounds: { x: 0, y: 0, width: 1920, height: 1080 },
}

/** A state in which every text that the backend can supply is present, in its source language. */
function state(): Snapshot {
  const base = previewSnapshot()
  return {
    ...base,
    platform: 'darwin',
    preview: false,
    running: true,
    connected: true,
    engine: 'ready',
    config: { ...base.config, deviceName: 'Mac', displayId: 'm', localInput: 15, peerInput: 17 },
    monitors: [{ id: 'm', name: '外接屏幕 1', readable: false }],
    outputDisplays: [output],
    outputCheck: { id: '', detail: '键鼠引擎未运行' },
    cursorDisplays: [output],
    displaySource: { kind: 'unknown', reason: '读到的输入源 9 与两台电脑的设置都不符' },
    clipboardSync: {
      kind: 'failed',
      label: 'a.txt',
      bytes: 1,
      percent: null,
      message: '剪贴板文件「a.txt 等 3 个项目」同步失败，请重试或改用文件发送',
    },
    discoveredDevices: [
      { id: 'd', name: '附近的电脑', hostname: 'pc.local', addresses: ['10.0.0.2'] },
    ],
    diagnostics: { directory: '', error: '原子保存配置失败：disk full' },
    logs: [{ id: '1', at: '2026-01-01T00:00:00Z', level: 'error', message: '键鼠引擎未运行' }],
    lastError: '键鼠引擎未运行',
    peer: {
      id: 'win',
      name: 'PC',
      platform: 'win32',
      fingerprint: '',
      inputConfigured: true,
      modifierMapping: 'original',
    },
  } as unknown as Snapshot
}

// The components get the same props as from App; unused callbacks do nothing.
const callbacks = new Proxy({} as Record<string, unknown>, {
  get: (_, name) => (String(name).startsWith('on') ? vi.fn() : undefined),
})
function markup(component: unknown, props: Record<string, unknown>): string {
  const names = ['onAction', 'onNavigate', 'onSwitch', 'onRetry', 'onTabChange', 'onClearPreset']
  const handlers = Object.fromEntries(names.map((name) => [name, callbacks[name]]))
  return renderToStaticMarkup(
    createElement(component as ComponentType<Record<string, unknown>>, { ...handlers, ...props }),
  )
}

function pages(snapshot: Snapshot): Record<string, string> {
  const common = { state: snapshot, busy: false, preview: false }
  const signal = { ...snapshot.config, displayMethod: 'signal', crossScreenVideo: 'manual' }
  const job = {
    id: 'j',
    label: 'a.txt 等多个项目',
    direction: 'send',
    status: 'paused',
    peerName: 'PC',
    entries: 3,
    totalBytes: 9,
    completedBytes: 1,
    error: '剪贴板文件路径无效',
  }
  return {
    dashboard: markup(DashboardPage, common),
    topology: markup(MonitorTopology, common),
    picker: markup(DisplaySourcePicker, { ...common, expanded: true }),
    pairing: ['host', 'client']
      .map((role) => ({ ...snapshot, running: false, config: { ...snapshot.config, role } }))
      .map((state) => markup(PairingPage, { ...common, state }))
      .join(''),
    ddc: markup(DisplayPage, common),
    signal: markup(DisplayPage, {
      ...common,
      state: { ...snapshot, running: false, config: signal },
    }),
    settings: ['general', 'pointer', 'logs']
      .map((tab) => markup(SettingsPage, { ...common, tab }))
      .join(''),
    about: markup(AboutPage, common),
    error: markup(RuntimeError, {
      ...common,
      failure: { action: 'runtime', message: '启动检查：键鼠引擎未运行' },
    }),
    files: markup(FileTransferPage, {
      ...common,
      transfers: [job],
      error: '文件任务仍在运行',
      warnings: ['文件任务记录 1 无法加载，已保留原记录和接收缓存；其他任务仍可使用。'],
      speeds: {},
      connected: true,
      supported: true,
    }),
    sending: markup(FileSendStatus, {
      activity: { ...job, items: 1, bytesPerSecond: 0 },
      message: '',
      error: false,
      disabled: false,
    }),
  }
}

/** Visible text and attributes that still hold Chinese in English mode. */
const chinese = (html: string) =>
  html
    .split(/[<>"]/)
    .map((part) => part.trim())
    .filter((part) => HAN.test(part) || /[，。：；（）「」？]/.test(part))

describe('rendered pages', () => {
  afterEach(() => setLocale('zh-CN'))

  it('show no Chinese in English, backend texts included', () => {
    setLocale('en')
    for (const [page, html] of Object.entries(pages(state()))) {
      const allowed = ['简体中文', '繁體中文']
      expect(html.length, page).toBeGreaterThan(50)
      expect(
        chinese(html).filter((text) => !allowed.includes(text)),
        page,
      ).toEqual([])
    }
  })

  it('contain every backend text that the other tests look for', () => {
    const html = Object.values(pages(state())).join('')
    for (const text of [
      '外接屏幕 1',
      '外接屏幕 2',
      '键鼠引擎未运行',
      '读到的输入源 9',
      'a.txt 等 3 个项目',
      'a.txt 等多个项目',
      '附近的电脑',
      '原子保存配置失败',
      '剪贴板文件路径无效',
      '文件任务仍在运行',
      '无法加载',
    ])
      expect(html).toContain(text)
  })

  it('show no Simplified text in Traditional Chinese', () => {
    const texts = (locale: Locale) => {
      setLocale(locale)
      return Object.values(pages(state())).flatMap(chinese)
    }
    const simplified =
      /[显设输连认这进远机检测状态项页键盘标对话时间无续终断线边缘证码选择说错误级权辅记录动户导传贴发统计让见开关闭运亲门问图层电脑网络构]/u
    expect(texts('zh-CN').some((text) => simplified.test(text))).toBe(true)
    const left = texts('zh-TW').filter((text) => simplified.test(text) && text !== '简体中文')
    expect(left).toEqual([])
  })
})
