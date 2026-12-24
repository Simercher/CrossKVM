import catalog from './backend-messages.json'
import { enMessages } from './en'
import { getLocale, type Locale } from './index'
import peerCatalog from './peer-messages.json'
import { zhTwMessages } from './zh-tw'

// 后端（Rust、Swift、PowerShell）一律产生固定原文，只在显示时翻译。原文多为简体；
// 少数原生工具写英文，这些条目另有 zh-CN。peer-messages.json 只收另一台电脑的
// v0.5.0 会传来、本版源码已经没有的句子。
// 同一份目录由 src-tauri/src/i18n.rs 编入桌面端，两边的规则必须相同，
// 由 tests/fixtures/backend-translations.json 同时检查。

type Translation = Record<'en' | 'zh-TW', string> & { 'zh-CN'?: string }
interface Template {
  pattern: RegExp
  names: string[]
  source: string
  chinese: boolean
  /** Ends with a nested message, which may itself be a chain of errors. */
  open: boolean
}

const messages: Record<string, Translation> = { ...peerCatalog, ...catalog }
const uiMessages: Record<Locale, Record<string, string>> = {
  'zh-CN': {},
  'zh-TW': zhTwMessages,
  en: enMessages,
}
const PLACEHOLDER = /\{(\w+)\}/g
const HAN = /\p{Script=Han}/u

const literalLength = (key: string) => key.replace(PLACEHOLDER, '').length

function compileTemplate(source: string): Template {
  const pattern = source
    .split(/\{\w+\}/)
    .map((part) => part.replace(/[.*+?^${}()|[\]\\]/g, '\\$&'))
    .join('([\\s\\S]+?)')
  return {
    pattern: new RegExp(`^${pattern}$`),
    names: [...source.matchAll(PLACEHOLDER)].map((match) => match[1]),
    source,
    chinese: HAN.test(source),
    open: /\{message\d*\}$/.test(source),
  }
}

// 固定文字越长越具体，先比对，避免被「文件传输：{message}」这类短模板抢走。
const templates = Object.keys(messages)
  .filter((key) => key.includes('{'))
  .sort((a, b) => literalLength(b) - literalLength(a) || (a < b ? -1 : 1))
  .map(compileTemplate)
const openTemplates = templates.filter((template) => template.open)

function translateExact(text: string, target: Locale): string | null {
  const entry = Object.hasOwn(messages, text) ? messages[text] : undefined
  if (entry) return entry[target] ?? text
  return Object.hasOwn(uiMessages[target], text) ? uiMessages[target][text] : null
}

function translateValue(name: string, value: string, target: Locale): string {
  if (name.startsWith('message')) return translate(value, target) ?? value
  if (name === 'label') return translateTemplate(value, target) ?? value
  return value
}

function translateTemplate(
  text: string,
  target: Locale,
  candidates: Template[] = templates,
): string | null {
  const chinese = HAN.test(text)
  for (const template of candidates) {
    if (template.chinese && !chinese) continue
    const match = text.match(template.pattern)
    if (!match) continue
    const values = new Map(
      template.names.map((name, index) => [name, translateValue(name, match[index + 1], target)]),
    )
    const translated = messages[template.source][target] ?? template.source
    return translated.replace(PLACEHOLDER, (_, name: string) => values.get(name) ?? '')
  }
  return null
}

// anyhow 的 `{:#}` 以「外层: 内层」串接错误；外层译得出来才拆，否则可能拆到路径。
// 从左找第一个译得出来的外层，它本身不会再是一串，所以这里不递归，成本不随冒号数暴增。
function translateChain(text: string, target: Locale): string | null {
  for (let at = text.indexOf(': '); at > 0; at = text.indexOf(': ', at + 1)) {
    const outer = text.slice(0, at)
    const head = translateExact(outer, target) ?? translateTemplate(outer, target)
    if (head === null) continue
    const tail = text.slice(at + 2)
    return `${head}: ${translate(tail, target) ?? tail}`
  }
  return null
}

function translateLines(text: string, target: Locale): string | null {
  if (!text.includes('\n')) return null
  const lines = text.split('\n').map((line) => ({ line, translated: translate(line, target) }))
  if (lines.every(({ translated }) => translated === null)) return null
  return lines.map(({ line, translated }) => translated ?? line).join('\n')
}

function translate(text: string, target: Locale): string | null {
  return (
    translateExact(text, target) ??
    translateTemplate(text, target, openTemplates) ??
    translateChain(text, target) ??
    translateTemplate(text, target) ??
    translateLines(text, target)
  )
}

export function translateRuntimeMessage(message: string): string {
  if (!message) return message
  return translate(message, getLocale()) ?? message
}

/** 文件标签：只翻译「等多个项目」这类包装，名称刚好等于某句提示的文件保持原名。 */
export function translateLabel(label: string): string {
  return translateTemplate(label, getLocale()) ?? label
}
