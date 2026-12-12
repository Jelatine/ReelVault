import { Button, Menu } from '@mantine/core'
import { notifications } from '@mantine/notifications'
import { useQuery } from '@tanstack/react-query'
import { useTranslation } from 'react-i18next'
import { api, errorText } from '../lib/api'
import { tr } from '../lib/i18n'
import type { Video } from '../lib/types'

export default function LocalPlay({ video, menu = false }: { video: Video; menu?: boolean }) {
  useTranslation()
  const eligible = ['localhost', '127.0.0.1', '[::1]'].includes(window.location.hostname)
    && video.status === 'ready' && !video.deleted_at
  const capability = useQuery({
    queryKey: ['local-play'],
    queryFn: () => api.get<boolean>('/api/local-play'),
    enabled: eligible,
    retry: false,
  })
  if (!eligible || capability.data !== true) return null
  const open = async () => {
    try {
      await api.post(`/api/videos/${video.id}/local-play`)
    } catch (error) {
      notifications.show({ color: 'red', message: errorText(error instanceof Error ? error : String(error)) })
    }
  }
  const label = tr('用本地播放器打开')
  return menu ? <Menu.Item onClick={open}>{label}</Menu.Item>
    : <Button variant="light" onClick={open}>{label}</Button>
}
