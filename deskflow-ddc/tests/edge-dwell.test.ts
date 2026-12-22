import { createElement } from 'react'
import { renderToStaticMarkup } from 'react-dom/server'
import { afterEach, describe, expect, it } from 'vitest'
import { SettingsPage } from '../src/components/SettingsPage'
import { setLocale } from '../src/i18n'
import { actionSchema } from '../src/shared/actions'
import { configSchema, defaultConfig } from '../src/shared/config'
import type { Config, Snapshot } from '../src/shared/types'

function renderPointer(config: Partial<Config>, running = false) {
  const state = {
    config: { ...defaultConfig('desktop'), ...config },
    platform: 'darwin',
    running,
    connected: false,
    peer: null,
    cursorDisplays: [],
    sessionLayout: null,
    dependencies: { deskflow: true, displayControl: true, accessibility: true },
    diagnostics: { directory: '', error: null },
    logs: [],
    preview: false,
  } as unknown as Snapshot
  return renderToStaticMarkup(
    createElement(SettingsPage, {
      state,
      busy: false,
      tab: 'pointer',
      onTabChange: () => {},
      checkingAccessibility: false,
      execute: async () => true,
      onAction: () => {},
    }),
  )
}

const control = (html: string) =>
  html.split(/边缘停留时间|Edge dwell time/)[1]?.match(/<button[^>]*role="combobox"[^>]*>/)?.[0]

describe('edge dwell time', () => {
  afterEach(() => setLocale('zh-CN'))

  it('defaults to 300 ms, including for settings saved without the field', () => {
    const config = defaultConfig('desktop')
    const { switchDelayMs: _, ...legacy } = config
    expect(config.switchDelayMs).toBe(300)
    expect(configSchema.parse(legacy).switchDelayMs).toBe(300)
  })

  it('accepts 0 to 2000 whole milliseconds', () => {
    const config = defaultConfig('desktop')
    for (const switchDelayMs of [0, 100, 2000]) {
      const action = actionSchema.parse({ type: 'save', config: { ...config, switchDelayMs } })
      expect(action.type === 'save' && action.config.switchDelayMs).toBe(switchDelayMs)
    }
    for (const switchDelayMs of [-1, 2001, 0.5, '300'])
      expect(configSchema.safeParse({ ...config, switchDelayMs }).success).toBe(false)
  })

  it('is editable on the provider only while sharing is stopped', () => {
    expect(control(renderPointer({ role: 'host' }))).not.toContain('disabled=""')
    expect(control(renderPointer({ role: 'host' }, true))).toContain('disabled=""')
    expect(control(renderPointer({ role: 'client' }))).toContain('disabled=""')
  })

  it('explains that zero switches immediately, in both languages', () => {
    expect(renderPointer({})).toContain('0 秒为立即切换')
    setLocale('en')
    expect(renderPointer({})).toContain('0 seconds switches immediately')
    for (const retainedDisplayId of ['', 'internal'])
      expect(renderPointer({ retainedDisplayId })).not.toContain('停留')
  })

  it('says when the current video mode cannot apply it', () => {
    const notice = '停留时间不生效'
    for (const crossScreenVideo of ['manual', 'keep'] as const)
      expect(renderPointer({ retainedDisplayId: 'internal', crossScreenVideo })).toContain(notice)
    expect(
      renderPointer({ retainedDisplayId: 'internal', crossScreenVideo: 'follow' }),
    ).not.toContain(notice)
    expect(renderPointer({ retainedDisplayId: '' })).not.toContain(notice)
  })
})
