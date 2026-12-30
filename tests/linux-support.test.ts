import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { afterEach, describe, expect, it } from 'vitest'
import { SettingsPage } from '../src/components/SettingsPage'
import catalog from '../src/i18n/backend-messages.json'
import { enMessages } from '../src/i18n/en'
import { setLocale, type Locale } from '../src/i18n'
import { translateRuntimeMessage } from '../src/i18n/runtime-messages'
import { zhTwMessages } from '../src/i18n/zh-tw'
import { defaultConfig } from '../src/shared/config'
import { errorGuidance } from '../src/shared/error-guidance'
import { platformLabel } from '../src/shared/workspace'
import type { Snapshot } from '../src/shared/types'
import { frontendStrings } from './support/source-strings'

function renderSettings(state: Snapshot) {
  return renderToStaticMarkup(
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
}

function linuxState(accessibility: boolean) {
  return {
    config: defaultConfig('ubuntu'),
    platform: 'linux',
    dependencies: { deskflow: true, accessibility, displayControl: true },
    cursorDisplays: [],
    diagnostics: { directory: '', error: null },
    logs: [],
    running: false,
    connected: false,
    preview: false,
  } as unknown as Snapshot
}

const WAYLAND_HOST_ERROR =
  'Wayland 会话只支持由另一台电脑控制；请将本机改为键鼠接收端，或改用 X11 会话'
const PERMISSION_DENIED =
  '已拒绝远程控制权限，共享已停止；如需使用，请重新开始共享并在系统弹窗中选择允许'
const NO_SESSION_ERROR = '未检测到图形会话，无法启动键鼠共享；请登录 Ubuntu 桌面后重试'

describe('Ubuntu compatibility', () => {
  afterEach(() => setLocale('zh-CN'))

  it('labels Linux separately from Windows and browser preview', () => {
    expect(platformLabel('linux')).toBe('Ubuntu / Linux')
    expect(platformLabel('win32')).toBe('Windows')
    expect(platformLabel('browser')).toBe('浏览器预览')
  })

  it.each<[Locale, string, string, string, string]>([
    [
      'zh-CN',
      '键鼠控制',
      'X11 会话可控制另一台电脑，也可被控制；Wayland 会话只支持由另一台电脑控制。',
      '键鼠共享可用',
      '键鼠共享不可用',
    ],
    [
      'zh-TW',
      '鍵鼠控制',
      'X11 工作階段可控制另一台電腦，也可被控制；Wayland 工作階段只支援由另一台電腦控制。',
      '鍵鼠共享可用',
      '鍵鼠共享無法使用',
    ],
    [
      'en',
      'Keyboard &amp; Mouse Control',
      'X11 sessions can control the other computer or be controlled by it. Wayland sessions can only be controlled by the other computer.',
      'Input sharing available',
      'Input sharing unavailable',
    ],
  ])('shows the input sharing status on Linux in %s', (language, title, meta, ready, blocked) => {
    setLocale(language)
    const available = renderSettings(linuxState(true))
    const unavailable = renderSettings(linuxState(false))
    for (const html of [available, unavailable]) {
      expect(html).toContain(`>${title}<`)
      expect(html).toContain(meta)
      expect(html).toContain('Linux ddcutil')
    }
    expect(available).toContain(ready)
    expect(available).not.toContain(blocked)
    expect(unavailable).toContain(blocked)
    expect(unavailable).not.toContain(`${ready}<`)
  })

  // The help is in a tooltip, which static rendering leaves out.
  it('says in every language that a locked or idle screen pauses sharing', () => {
    const help = frontendStrings()
      .map(({ text }) => text)
      .find((text) => text.includes('屏幕锁定或因闲置关闭时，共享会暂停'))
    expect(help).toContain('Wayland')
    expect(zhTwMessages[help!]).toContain('螢幕鎖定或因閒置關閉時，共享會暫停')
    expect(enMessages[help!]).toContain(
      'Sharing pauses while the screen is locked or turned off after being idle',
    )
  })

  it('never tells people to select the removed Ubuntu on Xorg session', () => {
    const texts = JSON.stringify([
      enMessages,
      zhTwMessages,
      catalog,
      frontendStrings().map(({ text }) => text),
    ])
    expect(texts).not.toContain('Ubuntu on Xorg')
  })

  it.each<[Locale, string]>([
    ['zh-CN', '连接在另一台电脑'],
    ['zh-TW', '接在另一台電腦'],
    ['en', 'Connected to the other computer'],
  ])('points the Wayland host error to the role setting in %s', (language, option) => {
    setLocale(language)
    const guidance = errorGuidance({ action: 'start', message: WAYLAND_HOST_ERROR })
    expect(guidance.summary).toBe(translateRuntimeMessage(WAYLAND_HOST_ERROR))
    expect(guidance.destination).toBe('pairing')
    expect(guidance.advice).toContain(option)
  })

  it.each([
    'Wayland 会话不允许应用读取鼠标位置',
    'Wayland does not allow input control through X11',
  ])('does not blame permissions or the network for: %s', (message) => {
    const wayland = errorGuidance({ action: 'start', message: WAYLAND_HOST_ERROR })
    expect(errorGuidance({ action: 'start', message }).advice).toBe(wayland.advice)
  })

  it('asks for a desktop login when there is no graphical session', () => {
    const guidance = errorGuidance({ action: 'start', message: NO_SESSION_ERROR })
    expect(guidance.advice).toBe('请先登录 Ubuntu 桌面，再重新开始共享。')
    expect(guidance.destination).toBe('activity')
  })

  it.each<[Locale, string, string]>([
    ['zh-CN', '开始共享', '允许'],
    ['zh-TW', '開始共享', '允許'],
    ['en', 'Start Sharing', 'allow'],
  ])('asks to start again and allow after a denied permission in %s', (language, start, allow) => {
    setLocale(language)
    const guidance = errorGuidance({ action: 'runtime', message: PERMISSION_DENIED })
    expect(guidance.summary).toBe(translateRuntimeMessage(PERMISSION_DENIED))
    expect(guidance.advice).toContain(start)
    expect(guidance.advice).toContain(allow)
    expect(guidance.destination).toBe('pairing')
    const accessibility = errorGuidance({ action: 'start', message: '请授予辅助功能权限' })
    expect(guidance.advice).not.toBe(accessibility.advice)
  })

  it('does not show the Linux input sharing card on macOS', () => {
    const state = {
      config: defaultConfig('mac'),
      platform: 'darwin',
      dependencies: { deskflow: true, accessibility: true, displayControl: true },
      cursorDisplays: [],
      diagnostics: { directory: '', error: null },
      logs: [],
      running: false,
      connected: false,
      preview: false,
    } as unknown as Snapshot
    const html = renderSettings(state)
    expect(html).not.toContain('Wayland')
    expect(html).not.toContain('键鼠共享可用')
  })
})
