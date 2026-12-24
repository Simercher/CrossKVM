// @vitest-environment happy-dom
import { createElement } from 'react'
import { afterEach, beforeEach, expect, it, vi } from 'vitest'

const bridge = vi.hoisted(() => ({
  tauri: false,
  invoke: vi.fn(),
  listeners: new Map<string, (event: { payload: unknown }) => void>(),
}))
vi.mock('@tauri-apps/api/core', () => ({ isTauri: () => bridge.tauri, invoke: bridge.invoke }))
vi.mock('@tauri-apps/api/event', () => ({
  listen: async (name: string, listener: (event: { payload: unknown }) => void) => {
    bridge.listeners.set(name, listener)
    return () => bridge.listeners.delete(name)
  },
}))

interface SelectProps {
  value: string
  onValueChange: (value: string) => void
  options: { value: string; label: string }[]
}
// The popup of the real select needs layout, which this environment does not have.
vi.mock('../src/components/ui/primitives', async (importOriginal) => ({
  ...(await importOriginal<object>()),
  FlatSelect: ({ value, onValueChange, options }: SelectProps) =>
    createElement(
      'div',
      { 'data-value': value },
      options.map((option) =>
        createElement(
          'button',
          { key: option.value, type: 'button', onClick: () => onValueChange(option.value) },
          option.label,
        ),
      ),
    ),
}))

// Node defines its own unusable localStorage, which hides the one of happy-dom.
const saved = new Map<string, string>()
vi.stubGlobal('localStorage', {
  getItem: (key: string) => saved.get(key) ?? null,
  setItem: (key: string, value: string) => void saved.set(key, value),
  removeItem: (key: string) => void saved.delete(key),
})

const text = () => document.body.textContent ?? ''
const toast = () => document.querySelector('.fixed[role=status]')?.textContent
const settle = () => new Promise((resolve) => setTimeout(resolve, 30))
const languages = () =>
  bridge.invoke.mock.calls.filter(([name]) => name === 'set_locale').map(([, args]) => args.locale)

async function click(label: string) {
  const button = [...document.querySelectorAll('button')].find((b) => b.textContent === label)
  expect(button, label).toBeDefined()
  button!.click()
  await settle()
}

/** Starts the real entry point, as opening the window or the send panel does. */
async function open(search = '') {
  vi.resetModules()
  window.history.replaceState(null, '', `/${search}`)
  document.body.innerHTML = '<div id="app"></div>'
  await import('../src/main')
  await vi.waitFor(() => expect(text()).toContain('Deskflow DDC'), { timeout: 5000 })
  await settle()
}

const panelView = {
  revision: 1,
  peerName: 'PC',
  peerId: 'p',
  disabledReason: null,
  busy: false,
  message: '请选择要发送的文件或目录',
  error: false,
  dragging: false,
  scannedEntries: null,
  activity: null,
}

beforeEach(() => {
  Object.assign(window, { __TAURI_INTERNALS__: {} })
  saved.clear()
  saved.set('deskflow-ddc.locale', 'en')
  bridge.tauri = false
  bridge.invoke.mockImplementation(async (name: string) =>
    name === 'file_send_snapshot' ? panelView : undefined,
  )
})
afterEach(() => {
  document.body.innerHTML = ''
  bridge.listeners.clear()
  bridge.invoke.mockReset()
})

it('switches the open window, tells the backend and keeps the choice for the next start', async () => {
  await open()
  expect(languages()).toEqual(['en'])
  await click('Preferences')
  await click('繁體中文')

  expect(document.documentElement.lang).toBe('zh-Hant')
  expect(text()).toContain('介面語言')
  expect(text()).not.toContain('Language')
  expect(languages()).toEqual(['en', 'zh-TW'])
  expect(saved.get('deskflow-ddc.locale')).toBe('zh-TW')

  await open()
  expect(languages().at(-1)).toBe('zh-TW')
  expect(text()).toContain('控制中心')
})

it('shows notices in the language, also when it changes while one is visible', async () => {
  await open()
  await click('Preferences')
  const mode = [...document.querySelectorAll('button')].find((b) =>
    b.textContent?.startsWith('Display Only'),
  )
  mode!.click()
  await settle()
  expect(toast()).toBe('Preview config updated. Use the desktop app for hardware features.')
  await click('繁體中文')
  expect(toast()).toBe('已更新預覽設定。硬體功能請在桌面 App 中使用。')
})

it('lets the open send panel follow a change made in the main window', async () => {
  bridge.tauri = true
  await open('?panel=file-send')
  expect(text()).toContain('Send Files')
  const before = languages().length
  bridge.listeners.get('locale-changed')!({ payload: 'zh-TW' })
  await settle()
  expect(text()).toContain('傳送檔案')
  expect(text()).toContain('請選擇要傳送的檔案或資料夾')
  expect(document.documentElement.lang).toBe('zh-Hant')
  // It only follows; reporting back could undo a newer choice.
  expect(languages()).toHaveLength(before)
  bridge.listeners.get('locale-changed')!({ payload: 'unknown' })
  await settle()
  expect(text()).toContain('傳送檔案')
})
