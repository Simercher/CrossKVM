import type { Action, Snapshot } from '../shared/types'
import { t } from '../i18n'
import { Card, SettingRow, Switch } from './ui/primitives'

interface GameModeCardProps {
  state: Snapshot
  busy: boolean
  onAction: (action: Action) => void
}

/** Game Mode exists only on a Mac that controls the other computer. */
export function GameModeCard({ state, busy, onAction }: GameModeCardProps) {
  if (state.platform !== 'darwin' || state.config.role !== 'host') return null
  const external = state.config.deskflowPath !== ''
  const available = !external && (state.engine === 'ready' || state.gameMode)
  const meta = external
    ? t('外部引擎不支持游戏模式，请改用内置引擎')
    : available
      ? t('用于会锁定鼠标的游戏。开启时边界也会锁定；鼠标回到这台 Mac 时自动关闭。')
      : t('开始共享并连接后才能开启游戏模式。')
  return (
    <Card>
      <SettingRow title={t('游戏模式')} meta={meta}>
        <Switch
          checked={state.gameMode}
          disabled={busy || !available || state.preview}
          aria-label={t('游戏模式')}
          onCheckedChange={(enabled) => onAction({ type: 'setGameMode', enabled })}
        />
      </SettingRow>
    </Card>
  )
}
