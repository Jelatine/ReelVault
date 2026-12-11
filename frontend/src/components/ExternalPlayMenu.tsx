import { Button, Menu } from '@mantine/core'
import { notifications } from '@mantine/notifications'
import { IconDeviceTv } from '@tabler/icons-react'
import { useTranslation } from 'react-i18next'
import { errorText } from '../lib/api'
import { openExternalPlay } from '../lib/external-play'
import { tr } from '../lib/i18n'
import type { Video } from '../lib/types'

async function run(video: Video, mode: 'vlc' | 'm3u') {
  try {
    await openExternalPlay(video.id, video.title, mode)
    return true
  } catch (error) {
    notifications.show({ color: 'red', message: errorText(error instanceof Error ? error : String(error)) })
    return false
  }
}

export function ExternalPlayMenuItems({ video, onDone }: { video: Video; onDone?: () => void }) {
  useTranslation()
  const ready = video.status === 'ready' && !video.deleted_at
  const open = (mode: 'vlc' | 'm3u') => {
    void run(video, mode).then((ok) => { if (ok) onDone?.() })
  }
  return <>
    <Menu.Item disabled={!ready} onClick={() => open('vlc')}>{tr('用 VLC 打开')}</Menu.Item>
    <Menu.Item disabled={!ready} onClick={() => open('m3u')}>{tr('下载播放列表 (.m3u)')}</Menu.Item>
  </>
}

export function ExternalPlayButton({ video }: { video: Video }) {
  useTranslation()
  if (video.deleted_at || video.status !== 'ready') return null
  return <Menu position="bottom-start" withinPortal>
    <Menu.Target>
      <Button variant="light" leftSection={<IconDeviceTv size={16} />}>{tr('用本地播放器打开')}</Button>
    </Menu.Target>
    <Menu.Dropdown>
      <ExternalPlayMenuItems video={video} />
    </Menu.Dropdown>
  </Menu>
}
