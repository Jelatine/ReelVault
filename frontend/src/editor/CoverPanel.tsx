import { useTranslation } from 'react-i18next'
import { tr } from '../lib/i18n'
import { Button, FileButton, Group, Image, Stack, Text } from '@mantine/core'
import { notifications } from '@mantine/notifications'
import { useQueryClient } from '@tanstack/react-query'
import { IconCamera, IconPhotoUp } from '@tabler/icons-react'
import { useState } from 'react'
import { api } from '../lib/api'
import { formatDuration } from '../lib/format'
import type { Video } from '../lib/types'
import { useSubmitEdit, type EditorContext } from './edit'
import TimeInput from './TimeInput'

type Props = EditorContext & { getVideo?: () => HTMLVideoElement | null | undefined }

async function captureFrame(element: HTMLVideoElement) {
  const time = element.currentTime
  const canvas = document.createElement('canvas')
  canvas.width = Math.min(640, element.videoWidth)
  canvas.height = Math.max(1, Math.round(element.videoHeight * canvas.width / element.videoWidth))
  const context = canvas.getContext('2d')
  if (!context) return null
  context.drawImage(element, 0, 0, canvas.width, canvas.height)
  const blob = await new Promise<Blob | null>(resolve => canvas.toBlob(resolve, 'image/jpeg', 0.94))
  if (!blob) return null
  const form = new FormData()
  form.append('file', blob, 'frame.jpg')
  return { form, time }
}

export default function CoverPanel({ video, currentTime, seek, getVideo }: Props) {
  useTranslation()

  const qc = useQueryClient()
  const [time, setTime] = useState(currentTime)
  const [busy, setBusy] = useState(false)
  const [failedPoster, setFailedPoster] = useState<string | null>(null)
  const embed = useSubmitEdit(video.id)

  const done = (v: Video) => {
    qc.setQueryData(['video', video.id], v)
    qc.invalidateQueries({ queryKey: ['videos'] })
    notifications.show({ color: 'green', message: tr("封面已更新") })
  }

  const save = async (selection: File | number | 'current') => {
    setBusy(true)
    try {
      const endpoint = `/api/videos/${video.id}/cover`
      if (selection instanceof File) {
        const form = new FormData()
        form.append('file', selection)
        done(await api.post<Video>(`${endpoint}/upload`, form))
        return
      }
      // Reuse the decoded frame without reopening a potentially remote original.
      const element = getVideo?.()
      if (element && !element.seeking && element.readyState >= 2 && element.videoWidth &&
          (selection === 'current' || selection === element.currentTime)) {
        const frame = await captureFrame(element).catch(() => null)
        if (frame) {
          done(await api.post<Video>(`${endpoint}/upload?time=${frame.time}`, frame.form))
          return
        }
      }
      done(await api.post<Video>(endpoint, { time: selection === 'current' ? currentTime : selection }))
    } catch (e) {
      notifications.show({ color: 'red', message: e instanceof Error ? e.message : String(e) })
    } finally {
      setBusy(false)
    }
  }

  const canEmbed = ['mp4', 'mov', 'm4v'].includes(video.container)

  return (
    <Stack>
      {video.poster_url && (failedPoster === video.poster_url ? (
        <Button variant="subtle" onClick={() => setFailedPoster(null)}>
          {tr("封面加载失败，点击重试")}
        </Button>
      ) : (
        <Image key={video.poster_url} src={video.poster_url} radius="md" mah={220} fit="contain"
          bg="black" onError={() => setFailedPoster(video.poster_url)} />
      ))}
      <Text size="sm" c="dimmed">
        {!video.poster_url ? tr("尚未设置封面") : video.cover_time != null ? tr("当前封面取自 {{v0}}", { v0: formatDuration(video.cover_time, true) })
          : video.media?.custom_cover ? tr("当前为上传的自定义封面")
          : video.media?.auto_cover_time != null ? tr("当前为自动选取的封面（{{v0}}）", { v0: formatDuration(video.media.auto_cover_time, true) })
          : tr("当前为默认/自定义封面")}
      </Text>
      <Button
        leftSection={<IconCamera size={16} />}
        loading={busy}
        onClick={() => save('current')}
      >{tr("使用当前画面（")}{formatDuration(currentTime, true)}{tr("）作为封面")}</Button>
      <Group align="flex-end" grow>
        <TimeInput label={tr("或指定时间点")} value={time} max={video.duration} onChange={(t) => { setTime(t); seek(t) }} />
        <Button variant="light" loading={busy} onClick={() => save(time)}>{tr("设为封面")}</Button>
      </Group>
      <FileButton onChange={file => file && save(file)} accept="image/*">
        {(props) => (
          <Button {...props} variant="default" leftSection={<IconPhotoUp size={16} />} loading={busy}>{tr("上传图片作为封面")}</Button>
        )}
      </FileButton>
      <Text size="xs" c="dimmed">{tr("封面会在视频库和播放器中显示。也可以把封面写入视频文件本身，这样下载后在其他播放器中也能看到（无损，不重新编码）。")}</Text>
      <Button
        variant="light"
        disabled={!canEmbed || !video.poster_url}
        loading={embed.busy}
        onClick={() => embed.submit({ op: 'embed_cover' })}
      >
        {canEmbed ? tr("将封面写入视频文件") : tr("仅 MP4/MOV 支持写入封面")}
      </Button>
    </Stack>
  )
}
