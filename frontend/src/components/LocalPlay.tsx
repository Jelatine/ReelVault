import { ActionIcon, Button } from '@mantine/core'
import { notifications } from '@mantine/notifications'
import { IconPlayerPlayFilled } from '@tabler/icons-react'
import { useQuery } from '@tanstack/react-query'
import { useTranslation } from 'react-i18next'
import { api, errorText } from '../lib/api'
import { tr } from '../lib/i18n'
import type { Video } from '../lib/types'

export default function LocalPlay({ video, overlay = false }: { video: Video; overlay?: boolean }) {
  useTranslation()
  const eligible = ['localhost', '127.0.0.1', '[::1]'].includes(window.location.hostname)
    && video.status === 'ready' && !video.deleted_at
  const capability = useQuery({
    queryKey: ['local-play'],
    queryFn: () => api.get<boolean>('/api/local-play'),
    enabled: eligible,
    retry: false,
    staleTime: 60_000,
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
  if (overlay) {
    return (
      <ActionIcon
        className="local-play" size="md" radius="xl" color="dark"
        aria-label={label} title={label}
        onClick={(event) => {
          event.stopPropagation()
          void open()
        }}
      >
        <IconPlayerPlayFilled size={16} />
      </ActionIcon>
    )
  }
  return <Button variant="light" onClick={open}>{label}</Button>
}
