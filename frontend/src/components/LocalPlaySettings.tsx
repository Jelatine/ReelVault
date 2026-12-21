import { Alert, Badge, Button, Group, Paper, Stack, Text, TextInput, Title } from '@mantine/core'
import { notifications } from '@mantine/notifications'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useState } from 'react'
import { useTranslation } from 'react-i18next'
import { api, errorText } from '../lib/api'
import { tr } from '../lib/i18n'

type LocalPlayConfig = {
  player: string
  supports_seek: boolean
}

const PRESETS = [
  { label: 'default', value: '' },
  { label: 'mpv', value: 'mpv' },
  { label: 'IINA', value: 'iina' },
  { label: 'VLC', value: 'vlc' },
  { label: 'PotPlayer', value: 'PotPlayerMini64.exe' },
] as const

export default function LocalPlaySettings() {
  useTranslation()
  const qc = useQueryClient()
  const loopback = ['localhost', '127.0.0.1', '[::1]'].includes(window.location.hostname)
  const capability = useQuery({
    queryKey: ['local-play'],
    queryFn: () => api.get<boolean>('/api/local-play'),
    enabled: loopback,
    retry: false,
    staleTime: 60_000,
  })
  const config = useQuery({
    queryKey: ['local-play-settings'],
    queryFn: () => api.get<LocalPlayConfig>('/api/local-play/settings'),
    enabled: loopback && capability.data === true,
  })
  const [draft, setDraft] = useState<string | null>(null)
  const [saving, setSaving] = useState(false)
  const player = draft ?? config.data?.player ?? ''

  if (!loopback || capability.data !== true) return null

  const save = async (next: string) => {
    setSaving(true)
    try {
      const updated = await api.put<LocalPlayConfig>('/api/local-play/settings', { player: next })
      setDraft(null)
      qc.setQueryData(['local-play-settings'], updated)
      notifications.show({ color: 'green', message: tr('本地播放器设置已保存') })
    } catch (error) {
      notifications.show({ color: 'red', message: errorText(error instanceof Error ? error : String(error)) })
    } finally {
      setSaving(false)
    }
  }

  return (
    <Paper withBorder p="md">
      <Stack>
        <Group justify="space-between">
          <Title order={4}>{tr('本机外部播放器')}</Title>
          {config.data && (
            <Badge color={config.data.supports_seek ? 'green' : 'gray'} variant="light">
              {config.data.supports_seek ? tr('支持带当前进度打开') : tr('按默认方式打开')}
            </Badge>
          )}
        </Group>
        <Text size="sm">
          {tr('配置本机外部播放器命令或完整路径。留空时调用系统默认应用；配置 mpv、IINA、VLC 或 PotPlayer 时，可自动把网页当前播放进度传递给播放器。')}
        </Text>
        {config.error && <Alert color="red">{errorText(config.error)}</Alert>}
        <Group gap="xs">
          {PRESETS.map((preset) => (
            <Button
              key={preset.label}
              size="xs"
              variant={player.trim() === preset.value ? 'filled' : 'default'}
              onClick={() => setDraft(preset.value)}
            >
              {preset.value === '' ? tr('系统默认') : preset.label}
            </Button>
          ))}
        </Group>
        <Group align="flex-end">
          <TextInput
            style={{ flex: 1 }}
            label={tr('播放器命令或路径')}
            placeholder={tr('留空使用系统默认，如 mpv、iina、vlc 或完整路径')}
            value={player}
            onChange={(event) => setDraft(event.currentTarget.value)}
          />
          <Button loading={saving} onClick={() => void save(player)}>
            {tr('保存')}
          </Button>
        </Group>
      </Stack>
    </Paper>
  )
}
