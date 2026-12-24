import { z } from 'zod'
import type { Config } from './types.js'
import { t } from '../i18n/index.js'

export const DEFAULT_LOCK_SHORTCUT = 'control+alt+L'
export const DEFAULT_GAME_SHORTCUT = 'control+alt+G'
export const GAME_SHORTCUTS: readonly string[] = [
  DEFAULT_GAME_SHORTCUT,
  'control+alt+shift+G',
  'control+alt+F8',
  'control+alt+F9',
  'control+alt+F10',
  'control+alt+F11',
]
/** Fixed hotkey that locks the Windows receiver's session. */
const LOCK_PEER_SHORTCUT = 'control+alt+shift+L'

export function lockShortcutConflict(
  c: Pick<Config, 'mode' | 'role' | 'lockShortcut'>,
): string | null {
  // Only the provider of a full sharing session uses this hotkey.
  if (c.mode === 'display-only' || c.role !== 'host') return null
  if (c.lockShortcut === LOCK_PEER_SHORTCUT)
    return t('边界锁定快捷键与锁定 Windows 接收端的快捷键相同，请选择其他组合')
  return null
}

/** Whether this computer offers Game Mode, and with it the second hotkey. */
export function offersGameMode(c: Pick<Config, 'mode' | 'role'>, platform: string): boolean {
  return platform === 'darwin' && c.mode !== 'display-only' && c.role === 'host'
}

// Migrate the earlier Mac-only setting without changing its direction, and drop
// what older settings still contain: the switch hotkey and the `keep` choice.
export const configSchema = z.preprocess(
  (raw) => {
    if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return raw
    const { internalScreenSide, shortcut: _removed, ...config } = raw as Record<string, unknown>
    if (internalScreenSide !== undefined && config.layoutSide === undefined) {
      config.layoutSide = internalScreenSide
      if (internalScreenSide !== 'off') config.retainedDisplayId ??= 'internal'
    }
    if (config.crossScreenVideo === 'keep') config.crossScreenVideo = 'follow'
    // Signal Switch works only while edges hand over the input alone.
    if (config.displayMethod === 'signal') config.crossScreenVideo ??= 'manual'
    return config
  },
  z
    .object({
      displayMethod: z.enum(['ddc', 'signal', 'peer-ddc']).default('ddc'),
      outputId: z
        .string()
        .max(128)
        .refine((v) => !/[\r\n\0]/.test(v))
        .default(''),
      mode: z.enum(['sharing', 'display-only']).default('sharing'),
      deviceName: z
        .string()
        .trim()
        .min(1)
        .max(48)
        .refine((v) => !/[\r\n\0]/.test(v)),
      role: z.enum(['host', 'client']),
      peerAddress: z
        .string()
        .trim()
        .max(253)
        .refine((v) => !/[\r\n\0\s]/.test(v)),
      fallbackIps: z.array(z.string().ip()).max(8).optional(),
      controlPort: z.number().int().min(1024).max(65535),
      deskflowPort: z.number().int().min(1024).max(65535),
      deskflowPath: z
        .string()
        .max(4096)
        .refine((v) => !/[\r\n\0]/.test(v)),
      displayId: z
        .string()
        .max(512)
        .refine((v) => !/[\r\n\0]/.test(v)),
      localInput: z.number().int().min(0).max(65535).nullable(),
      ddcProtocol: z.enum(['auto', 'standard', 'input-alt']).default('auto'),
      ddcAutoProtocol: z.enum(['standard', 'input-alt']).default('standard'),
      peerInput: z.number().int().min(0).max(65535).nullable(),
      lockShortcut: z
        .string()
        .regex(/^control\+alt\+(shift\+)?([A-Z]|F([1-9]|1[0-7]))$/)
        .default(DEFAULT_LOCK_SHORTCUT),
      gameShortcut: z
        .string()
        .refine((v) => GAME_SHORTCUTS.includes(v))
        .default(DEFAULT_GAME_SHORTCUT),
      modifierMapping: z.enum(['original', 'common']).default('original'),
      windowsSecureInput: z.boolean().default(false),
      clipboard: z.boolean(),
      clipboardMegabytes: z.number().int().min(1).max(32),
      layoutSide: z.enum(['off', 'left', 'right', 'top', 'bottom']).default('off'),
      crossScreenVideo: z.enum(['follow', 'manual']).default('follow'),
      retainedDisplayId: z
        .string()
        .max(128)
        .regex(/^[a-zA-Z0-9_-]*$/)
        .default(''),
      switchDelayMs: z.number().int().min(0).max(2000).default(300),
    })
    .strict()
    .superRefine((c, ctx) => {
      if (c.displayMethod === 'signal' && (c.mode !== 'sharing' || c.crossScreenVideo !== 'manual'))
        ctx.addIssue({
          code: 'custom',
          message: t('自动选源兜底需要联网共享，画面仅由按钮或托盘菜单切换'),
        })
      if (c.displayMethod === 'peer-ddc' && c.mode !== 'sharing')
        ctx.addIssue({
          code: 'custom',
          message: t('由对端代理 DDC 切屏仅支持完整共享模式'),
        })
      if (c.controlPort === c.deskflowPort)
        ctx.addIssue({ code: 'custom', message: t('控制端口和键鼠端口必须不同') })
      if (c.displayMethod === 'ddc' && c.localInput !== null && c.localInput === c.peerInput)
        ctx.addIssue({ code: 'custom', message: t('两台电脑的输入源数值必须不同') })
      const conflict = lockShortcutConflict(c)
      if (conflict) ctx.addIssue({ code: 'custom', message: conflict })
    }),
)

/** Frontend-only initial state; the desktop backend supplies persisted settings. */
export function defaultConfig(deviceName: string): Config {
  return {
    displayMethod: 'ddc',
    outputId: '',
    mode: 'sharing',
    deviceName,
    role: 'host',
    peerAddress: '',
    fallbackIps: [],
    controlPort: 49729,
    deskflowPort: 24801,
    deskflowPath: '',
    displayId: '',
    ddcProtocol: 'auto',
    ddcAutoProtocol: 'standard',
    localInput: null,
    peerInput: null,
    lockShortcut: DEFAULT_LOCK_SHORTCUT,
    gameShortcut: DEFAULT_GAME_SHORTCUT,
    modifierMapping: 'original',
    windowsSecureInput: false,
    clipboard: true,
    clipboardMegabytes: 4,
    layoutSide: 'off',
    crossScreenVideo: 'follow',
    retainedDisplayId: '',
    switchDelayMs: 300,
  }
}
