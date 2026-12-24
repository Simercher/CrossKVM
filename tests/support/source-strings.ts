import { readdirSync, readFileSync } from 'node:fs'
import { join, relative, resolve } from 'node:path'
import ts from 'typescript'

export const projectRoot = resolve(__dirname, '../..')
export const HAN = /\p{Script=Han}/u

/** Text of a Chinese screen: Han characters or their full-width punctuation. */
const CHINESE_TEXT = /[\p{Script=Han}\u3000-\u303f\uff00-\uffef]/u

/** Path below the project root with `/` on every platform. */
export const projectPath = (file: string) => relative(projectRoot, file).replaceAll('\\', '/')

/** File content with LF line ends, whichever ones the checkout wrote. */
export const readSource = (file: string) => readFileSync(file, 'utf8').replace(/\r\n/g, '\n')

export interface SourceString {
  file: string
  line: number
  text: string
  /** Source before the literal in the same statement. */
  before: string
}

export function sourceFiles(directory: string, extension: RegExp): string[] {
  return readdirSync(join(projectRoot, directory), { recursive: true, encoding: 'utf8' })
    .filter((name) => extension.test(name))
    .map((name) => join(projectRoot, directory, name))
    .sort()
}

/** Reduces every kind of placeholder to `{}` so a source literal and a catalog key compare equal. */
export function skeleton(text: string): string {
  return text.replace(/\{[^{}]*\}/g, '{}').trim()
}

export function placeholders(text: string): string[] {
  return [...text.matchAll(/\{(\w+)\}/g)].map((match) => match[1]).sort()
}

const lineOf = (source: string, offset: number) => source.slice(0, offset).split('\n').length

function unescape(text: string): string {
  return text
    .replace(/\\\r?\n\s*/g, '')
    .replace(/\\n/g, '\n')
    .replace(/\\(["\\])/g, '$1')
}

/** Skips comments and character literals; returns the string literals with their offsets. */
function lexStrings(source: string): { at: number; text: string }[] {
  const token =
    /\/\/[^\n]*|\/\*[\s\S]*?\*\/|\bb?r(#*)"([\s\S]*?)"\1|"((?:\\[\s\S]|[^"\\])*)"|'(?:\\[^\n]{1,9}?|[^\\'\n])'/g
  return [...source.matchAll(token)].flatMap((match) => {
    const text = match[2] ?? (match[3] === undefined ? undefined : unescape(match[3]))
    return text === undefined ? [] : [{ at: match.index, text }]
  })
}

function collect(file: string, source: string, normalize: (text: string) => string) {
  return lexStrings(source)
    .filter(({ text }) => HAN.test(text))
    .map(({ at, text }): SourceString => {
      const before = source.slice(0, at)
      return {
        file: projectPath(file),
        line: lineOf(source, at),
        text: normalize(text),
        before: before.slice(before.lastIndexOf(';') + 1),
      }
    })
}

const TEST_MODULE =
  /\n#\[cfg\((?:all\()?test\b[^\n]*\]\n(?:#\[[^\n]*\n)*(?:pub(?:\([^)]*\))? )?mod \w+ \{[\s\S]*?\n\}/g

/** Chinese string literals of the Rust backend, without its tests. */
export function rustStrings(directory = 'src-tauri/src'): SourceString[] {
  return sourceFiles(directory, /\.rs$/)
    .filter((file) => !/tests?(\.rs$|\/)/.test(projectPath(file)))
    .flatMap((file) => {
      // Blank test modules but keep their newlines, so line numbers stay right.
      const source = readSource(file).replace(TEST_MODULE, (block) => block.replace(/[^\n]/g, ''))
      return collect(file, source, (text) => text)
    })
}

/** Chinese string literals of the native helpers (Swift, Objective-C, C, PowerShell). */
export function nativeStrings(): SourceString[] {
  return sourceFiles('native', /\.(swift|m|h|c|ps1)$/)
    .filter((file) => !projectPath(file).startsWith('native/tests/'))
    .flatMap((file) => {
      const source = readSource(file)
      if (file.endsWith('.ps1')) {
        const code = source.replace(/^\s*#.*$/gm, '').replace(/'([^'\n]*)'/g, '"$1"')
        return collect(file, code, (text) => text.replace(/\$\(?[\w.]+\)?/g, '{}'))
      }
      // Swift interpolation may hold quotes; hide it before the literals are read.
      const code = source.replace(/\\\((?:[^()]|\([^()]*\))*\)/g, '{}')
      return collect(file, code, (text) => text.replace(/%(?:@|s|0?\d*x)/g, '{}'))
    })
}

export interface FrontendString extends SourceString {
  kind: 'string' | 'template' | 'jsx'
}

/** Chinese text in the React sources: literals, templates and raw JSX text. */
export function frontendStrings(): FrontendString[] {
  return sourceFiles('src', /\.tsx?$/)
    .filter((file) => !projectPath(file).startsWith('src/i18n/'))
    .flatMap((file) => {
      const source = readSource(file)
      const tree = ts.createSourceFile(file, source, ts.ScriptTarget.Latest, true)
      const found: FrontendString[] = []
      const add = (node: ts.Node, kind: FrontendString['kind'], text: string) => {
        if (!CHINESE_TEXT.test(text)) return
        found.push({
          file: projectPath(file),
          line: lineOf(source, node.getStart()),
          text,
          before: node.parent.getText(),
          kind,
        })
      }
      const visit = (node: ts.Node) => {
        if (ts.isJsxText(node)) add(node, 'jsx', node.text.trim())
        else if (ts.isStringLiteral(node) || ts.isNoSubstitutionTemplateLiteral(node))
          add(node, ts.isJsxAttribute(node.parent) ? 'jsx' : 'string', node.text)
        else if (ts.isTemplateExpression(node)) {
          const parts = node.templateSpans.map((span) => `{}${span.literal.text}`)
          add(node, 'template', node.head.text + parts.join(''))
        }
        ts.forEachChild(node, visit)
      }
      visit(tree)
      return found
    })
}

/** English error texts that the native helpers of this project write. */
export function nativeEnglishErrors(): string[] {
  const read = (file: string) => readSource(join(projectRoot, 'native', file))
  const script = read('windows/monitor.ps1')
  const monitor = [...script.matchAll(/throw new \w+\((?:error,)?"(.*?)\);/g)].map(
    ([, expression]) => expression.replace(/"\+[\w.]+(?:\+"|$)/g, '{}').replace(/"$/, ''),
  )
  const powershell = [...script.matchAll(/throw '([^']+)'/g)].map((m) => m[1])
  const printed = ['linux/input.c', 'mac-hotkey.swift'].flatMap((file) =>
    [...read(file).matchAll(/fputs\("([^"]+?)(?:\\n)?", *stderr\)/g)].map((match) => match[1]),
  )
  return [...monitor, ...powershell, ...printed].filter((text) => !HAN.test(text))
}
