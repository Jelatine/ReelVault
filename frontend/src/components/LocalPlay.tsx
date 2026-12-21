import { ActionIcon, Button } from '@mantine/core'
import { notifications } from '@mantine/notifications'
import { IconFolderOpen, IconPlayerPlayFilled } from '@tabler/icons-react'
import { useQuery } from '@tanstack/react-query'
import { useTranslation } from 'react-i18next'
import { api, errorText } from '../lib/api'
import { tr } from '../lib/i18n'
import type { Video } from '../lib/types'

interface Props {
  video: Video
  overlay?: boolean
  currentTime?: number
  showReveal?: boolean
  onBeforeOpen?: () => void
}

export default function LocalPlay({
  video,
  overlay = false,
  currentTime,
  showReveal = false,
  onBeforeOpen,
}: Props) {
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
      onBeforeOpen?.()
      const position = typeof currentTime === 'number' && Number.isFinite(currentTime) && currentTime > 0
        ? currentTime
        : undefined
      await api.post(`/api/videos/${video.id}/local-play`, position !== undefined ? { position } : undefined)
    } catch (error) {
      notifications.show({ color: 'red', message: errorText(error instanceof Error ? error : String(error)) })
    }
  }

  const reveal = async () => {
    try {
      await api.post(`/api/videos/${video.id}/reveal`)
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
  return (
    <>
      <Button variant="light" leftSection={<IconPlayerPlayFilled size={15} />} onClick={() => void open()}>
        {label}
      </Button>
      {showReveal && (
        <Button variant="light" leftSection={<IconFolderOpen size={16} />} onClick={() => void reveal()}>
          {tr('显示原文件')}
        </Button>
      )}
    </>
  )
}
