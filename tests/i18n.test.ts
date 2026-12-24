import { readFileSync } from 'node:fs'
import { resolve } from 'node:path'
import { afterEach, describe, expect, it, vi } from 'vitest'
import {
  detectInitialLocale,
  isEnglish,
  locale,
  localeForSystem,
  setLocale,
  t,
  toggleLocale,
} from '../src/i18n'
import { enMessages } from '../src/i18n/en'
import peerMessages from '../src/i18n/peer-messages.json'
import { translateLabel, translateRuntimeMessage } from '../src/i18n/runtime-messages'
import { zhTwMessages } from '../src/i18n/zh-tw'
import { diagnoseDdcIssue } from '../src/shared/ddc-diagnosis'
import { errorGuidance, isReturnReason } from '../src/shared/error-guidance'
import { stageLabels } from '../src/shared/switch-progress'
import { transferLabels } from '../src/shared/transfers'
import { actionLabels } from '../src/shared/workspace'
import backendTranslations from './fixtures/backend-translations.json'

describe('i18n', () => {
  afterEach(() => {
    setLocale('zh-CN')
  })

  it('defaults to zh-CN in Node/test environments and toggles cleanly', () => {
    expect(locale.value).toBe('zh-CN')
    expect(isEnglish.value).toBe(false)
    expect(t('工作台')).toBe('工作台')
    expect(t('输入源 {value}', { value: 17 })).toBe('输入源 17')

    toggleLocale()
    expect(locale.value).toBe('en')
    expect(isEnglish.value).toBe(true)
    expect(t('工作台')).toBe('Dashboard')
    expect(t('输入源 {value}', { value: 17 })).toBe('Input 17')

    toggleLocale()
    expect(locale.value).toBe('zh-CN')
  })

  it('translates DDC diagnosis and error guidance in English', () => {
    setLocale('en')
    const diagnosis = diagnoseDdcIssue({
      platform: 'win32',
      errorMessage: 'SetVCPFeature failed',
      localStatus: 'failed',
      peerStatus: 'idle',
    })
    expect(diagnosis?.title).toBe('Windows DDC command failed')
    expect(diagnosis?.steps.length).toBeGreaterThan(0)

    const guidance = errorGuidance({
      action: 'start',
      message: 'connection refused on TCP port',
    })
    expect(guidance.label).toBe('Check Connection')
  })

  it('translates the lookup maps into both languages', () => {
    for (const label of [stageLabels, transferLabels, actionLabels].flatMap(Object.values)) {
      expect(enMessages[label], label).toBeTruthy()
      expect(zhTwMessages[label], label).toBeTruthy()
    }
  })

  it('shows Traditional Chinese with Taiwan wording', () => {
    setLocale('zh-TW')
    expect(isEnglish.value).toBe(false)
    expect(t('显示器与输入')).toBe('螢幕與輸入')
    expect(t('输入源 {value}', { value: 17 })).toBe('輸入源 17')
  })

  it('selects the script from the system language', () => {
    for (const tag of ['zh-TW', 'zh-HK', 'zh-MO', 'zh-Hant', 'zh-Hant-HK', 'zh-Hant-CN'])
      expect(localeForSystem(tag), tag).toBe('zh-TW')
    for (const tag of ['zh', 'zh-CN', 'zh-SG', 'zh-Hans', 'zh-Hans-TW'])
      expect(localeForSystem(tag), tag).toBe('zh-CN')
    for (const tag of ['en-US', 'ja-JP', 'zha', '']) expect(localeForSystem(tag), tag).toBe('en')
  })

  it('keeps a saved choice and ignores the system language then', () => {
    const start = (saved: string | null, language: string) => {
      vi.stubGlobal('navigator', { language })
      vi.stubGlobal('window', { localStorage: { getItem: () => saved, setItem: () => {} } })
      return detectInitialLocale()
    }
    try {
      for (const saved of ['zh-CN', 'zh-TW', 'en']) expect(start(saved, 'ja')).toBe(saved)
      expect(start(null, 'zh-TW')).toBe('zh-TW')
      expect(start(null, 'zh-CN')).toBe('zh-CN')
      expect(start('unknown', 'fr')).toBe('en')
    } finally {
      vi.unstubAllGlobals()
    }
  })

  it('translates backend texts by the rules that the desktop backend shares', () => {
    for (const locale of ['en', 'zh-TW'] as const) {
      setLocale(locale)
      for (const message of backendTranslations.messages)
        expect(translateRuntimeMessage(message.source)).toBe(message[locale])
      for (const label of backendTranslations.labels)
        expect(translateLabel(label.source)).toBe(label[locale])
    }
    setLocale('zh-CN')
    for (const message of backendTranslations.messages)
      expect(translateRuntimeMessage(message.source)).toBe(message['zh-CN'] ?? message.source)
  })

  it('translates every text that only a version 0.5.0 computer sends', () => {
    for (const locale of ['en', 'zh-TW'] as const) {
      setLocale(locale)
      for (const [source, translation] of Object.entries(peerMessages))
        expect(translateRuntimeMessage(source.replace(/\{\w+\}/g, 'x'))).toBe(
          translation[locale].replace(/\{\w+\}/g, 'x'),
        )
    }
  })

  it('stays fast on a long chain of errors', () => {
    setLocale('en')
    const unknown = 'x: '.repeat(500)
    const started = performance.now()
    for (const text of [
      `启动检查：${unknown}`,
      `未知${unknown}`,
      `未知${unknown}共享中`,
      '启动检查：'.repeat(200),
      '共享中: '.repeat(300),
    ])
      translateRuntimeMessage(text)
    expect(performance.now() - started).toBeLessThan(2000)
  })

  it('translates backend runtime activity log messages in English mode', () => {
    setLocale('zh-CN')
    expect(translateRuntimeMessage('键鼠已切换')).toBe('键鼠已切换')

    setLocale('en')
    expect(translateRuntimeMessage('键鼠已切换')).toBe('Keyboard & mouse switched')
    expect(translateRuntimeMessage('共享已停止，已请求恢复显示输出；请以显示器实际画面为准')).toBe(
      'Sharing stopped and display output restore requested; check your actual monitor screen',
    )
    expect(translateRuntimeMessage('来自 192.168.17.144:61807 的连接结束：对端连接已断开')).toBe(
      'Connection from 192.168.17.144:61807 closed: Peer connection closed',
    )
    expect(
      translateRuntimeMessage(
        '已完成输出与键鼠切换，无需手动确认；若显示器未自动选源，可重试或恢复输出。软件无法直接读取实际输入源。',
      ),
    ).toContain('Output and keyboard/mouse switched')
    expect(translateRuntimeMessage('已与 DESKTOP-SQN5V9I 建立加密连接')).toBe(
      'Encrypted connection established with DESKTOP-SQN5V9I',
    )
    setLocale('zh-CN')
  })

  it('translates every return notice and points it to the matching settings', () => {
    const source = readFileSync(
      resolve(__dirname, '../src-tauri/src/runtime/display_return.rs'),
      'utf8',
    )
    const notices = [...source.matchAll(/^const (\w*RETURN\w*|DISCONNECT_\w+): &str =\s+"(.+)";/gm)]
    expect(notices).toHaveLength(7)
    for (const language of ['zh-TW', 'en'] as const)
      for (const [, name, message] of notices) {
        setLocale(language)
        expect(translateRuntimeMessage(message), name).not.toBe(message)
        expect(isReturnReason(message), name).toBe(true)
        expect(errorGuidance({ action: 'switch', message }).destination, name).toBe(
          ['INPUT_RETURN_UNCONFIRMED', 'DISCONNECT_INPUT_RETURNED'].includes(name)
            ? 'sharing'
            : 'display',
        )
      }
    const waiting = source.match(/^const WAITING_FOR_SCREEN: &str =\s+"(.+)";/m)![1]
    expect(translateRuntimeMessage(waiting)).toContain('no lit screen')
    expect(isReturnReason('对端连接已断开')).toBe(false)
    setLocale('zh-CN')
  })
})
