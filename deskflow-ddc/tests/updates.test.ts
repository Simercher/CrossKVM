import { readdirSync, readFileSync } from 'node:fs'
import { join } from 'node:path'
import { describe, expect, it } from 'vitest'
import config from '../src-tauri/tauri.conf.json'

// CrossKVM must never fetch or install upstream builds, which would overwrite the
// patched app (docs/adr/0004-build-on-deskflow-ddc.md).
const forbidden =
  /api\.github\.com|latest\.json|releases\/latest|tauri[-_]plugin[-_]updater|plugin:updater|updater:|check_app_update|install_app_update|createUpdaterArtifacts|TAURI_SIGNING/

const read = (path: string) => readFileSync(path, 'utf8')

function filesUnder(dir: string): string[] {
  return readdirSync(dir, { withFileTypes: true }).flatMap((entry) => {
    const full = join(dir, entry.name)
    return entry.isDirectory() ? filesUnder(full) : [full]
  })
}

describe('no in-app updater', () => {
  it('has no updater plugin configuration', () => {
    expect(config).not.toHaveProperty('plugins.updater')
  })

  it('lets the webview connect to the Tauri IPC bridge only', () => {
    const connect = config.app.security.csp
      .split(';')
      .find((value) => value.trim().startsWith('connect-src'))!
    expect(connect.trim().split(/\s+/)).toEqual(['connect-src', 'ipc:', 'http://ipc.localhost'])
  })

  it('references no update endpoint, plugin or command', () => {
    const files = [
      ...filesUnder('src'),
      ...filesUnder('src-tauri/src'),
      ...filesUnder('src-tauri/capabilities'),
      ...filesUnder('scripts'),
      ...filesUnder('.github/workflows'),
      'src-tauri/Cargo.toml',
      'src-tauri/Cargo.lock',
      'src-tauri/tauri.conf.json',
      'package.json',
    ]
    expect(files.filter((file) => forbidden.test(read(file)))).toEqual([])
  })
})
