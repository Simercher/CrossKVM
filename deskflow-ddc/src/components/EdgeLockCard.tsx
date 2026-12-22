import type { Action, Snapshot } from '../shared/types'
import { t } from '../i18n'
import { Card, SettingRow, Switch } from './ui/primitives'

interface EdgeLockCardProps {
  state: Snapshot
  busy: boolean
  onAction: (action: Action) => void
}

export function EdgeLockCard({ state, busy, onAction }: EdgeLockCardProps) {
  const isHost = state.config.role === 'host'
  return (
    <Card>
      <SettingRow
        title={t('边界锁定')}
        meta={
          isHost
            ? t('锁定后，鼠标到达屏幕边缘不会切换电脑；按钮和切换快捷键不受影响。')
            : t('边界锁定由键鼠提供端控制。')
        }
      >
        <Switch
          checked={isHost && state.edgeLocked}
          disabled={busy || !isHost || state.preview}
          aria-label={t('边界锁定')}
          onCheckedChange={(locked) => onAction({ type: 'setEdgeLock', locked })}
        />
      </SettingRow>
    </Card>
  )
}
