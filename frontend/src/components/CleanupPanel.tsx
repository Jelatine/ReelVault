import { Alert, Button, Group, Loader, Paper, SimpleGrid, Stack, Text, Title } from '@mantine/core'
import { notifications } from '@mantine/notifications'
import { IconTrash } from '@tabler/icons-react'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { useState } from 'react'
import { useTranslation } from 'react-i18next'
import { api, errorText } from '../lib/api'
import { formatBytes } from '../lib/format'
import { tr } from '../lib/i18n'
import { confirmAction } from './prompt'

type CleanupPreview = {
  legacy_audit_events: number
  legacy_subtitle_tracks: number
  legacy_subtitle_cues: number
  legacy_subtitle_assets: number
  orphan_items: number
  reclaimable_bytes: number
  skipped_active_jobs: boolean
}

type CleanupResult = {
  legacy_audit_events: number
  legacy_subtitle_tracks: number
  legacy_subtitle_cues: number
  legacy_subtitle_assets: number
  orphan_items: number
  reclaimed_bytes: number
  skipped_active_jobs: boolean
}

export default function CleanupPanel() {
  useTranslation()
  const qc = useQueryClient()
  const [running, setRunning] = useState(false)
  const preview = useQuery({
    queryKey: ['system-cleanup'],
    queryFn: () => api.get<CleanupPreview>('/api/system/cleanup'),
  })

  const data = preview.data
  const totalItems = data
    ? data.legacy_audit_events + data.legacy_subtitle_tracks + data.legacy_subtitle_cues
      + data.legacy_subtitle_assets + data.orphan_items
    : 0

  const clean = async () => {
    const ok = await confirmAction({
      title: tr('清理历史残留'),
      message: tr('将手动清理已停用功能的历史数据库记录（旧升级审计事件、旧字幕记录）及无主派生/临时文件，不会影响现有视频原文件。'),
      danger: true,
      confirm: tr('立即清理'),
    })
    if (!ok) return
    setRunning(true)
    try {
      const result = await api.post<CleanupResult>('/api/system/cleanup')
      const records = result.legacy_audit_events + result.legacy_subtitle_tracks
        + result.legacy_subtitle_cues + result.legacy_subtitle_assets
      notifications.show({
        color: 'green',
        message: tr('已清理 {{records}} 条历史记录与 {{files}} 项孤立文件，释放 {{bytes}}', {
          records,
          files: result.orphan_items,
          bytes: formatBytes(result.reclaimed_bytes),
        }),
      })
      void qc.invalidateQueries({ queryKey: ['system-cleanup'] })
      void qc.invalidateQueries({ queryKey: ['audit'] })
      void qc.invalidateQueries({ queryKey: ['system'] })
    } catch (error) {
      notifications.show({ color: 'red', message: errorText(error instanceof Error ? error : String(error)) })
    } finally {
      setRunning(false)
    }
  }

  return (
    <Paper id="cleanup" withBorder p="md">
      <Stack>
        <Title order={4}>{tr('清理历史残留')}</Title>
        <Text size="sm">
          {tr('仅在手动点击时执行，不会定时运行。可安全清理已下线功能的历史审计记录、旧字幕记录以及不再被视频引用的派生缓存与临时文件。')}
        </Text>
        {preview.error && <Alert color="red">{errorText(preview.error)}</Alert>}
        {preview.isPending && <Loader size="sm" />}
        {data && (
          <>
            <SimpleGrid cols={{ base: 1, sm: 2 }} spacing="xs">
              <Text size="sm">{tr('残留审计事件：{{count}} 条', { count: data.legacy_audit_events })}</Text>
              <Text size="sm">
                {tr('旧字幕记录：{{tracks}} 条轨道 / {{cues}} 条片段 / {{assets}} 个文件', {
                  tracks: data.legacy_subtitle_tracks,
                  cues: data.legacy_subtitle_cues,
                  assets: data.legacy_subtitle_assets,
                })}
              </Text>
              <Text size="sm">{tr('孤立缓存/临时项：{{count}} 项', { count: data.orphan_items })}</Text>
              <Text size="sm">{tr('预计可释放空间：{{bytes}}', { bytes: formatBytes(data.reclaimable_bytes) })}</Text>
            </SimpleGrid>
            {data.skipped_active_jobs && (
              <Text size="xs" c="orange">
                {tr('当前有正在运行、排队或暂停的任务，相关视频与临时目录将自动跳过。')}
              </Text>
            )}
            <Group>
              <Button
                size="xs"
                variant="light"
                loading={preview.isFetching}
                onClick={() => void preview.refetch()}
              >
                {tr('重新扫描')}
              </Button>
              <Button
                size="xs"
                color="red"
                variant="light"
                leftSection={<IconTrash size={14} />}
                loading={running}
                disabled={totalItems === 0}
                onClick={() => void clean()}
              >
                {tr('清理历史残留')}
              </Button>
            </Group>
          </>
        )}
      </Stack>
    </Paper>
  )
}
