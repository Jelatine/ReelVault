import LocalPlay from '../components/LocalPlay'
import { useTranslation } from 'react-i18next'
import { tr } from '../lib/i18n'
import {
  Alert,
  Anchor,
  Badge,
  Box,
  Breadcrumbs,
  Button,
  Center,
  Grid,
  Group,
  Loader,
  Paper,
  Stack,
  Table,
  Tabs,
  TagsInput,
  Text,
  Textarea,
  TextInput,
} from '@mantine/core'
import { notifications } from '@mantine/notifications'
import { useQuery, useQueryClient } from '@tanstack/react-query'
import { seekBookmark } from '../lib/slider-seek'
import type { MediaPlayerInstance } from '@vidstack/react'
import {
  IconArrowsJoin,
  IconCamera,
  IconCut,
  IconDownload,
  IconHash,
  IconPhoto,
  IconRefresh,
  IconRestore,
  IconRotateClockwise,
  IconTool,
  IconTrash,
  IconZoomOut,
} from '@tabler/icons-react'
import { useCallback, useEffect, useRef, useState } from 'react'
import { Link, useNavigate, useParams, useSearchParams } from 'react-router-dom'
import FolderSelect from '../components/FolderSelect'
import JobRow from '../components/JobRow'
import Player from '../components/Player'
import ResponsiveEditor from '../components/ResponsiveEditor'
import BookmarkPanel from '../components/BookmarkPanel'
import { useBookmarks } from '../lib/bookmarks'
import EditHistory from '../components/EditHistory'
import HlsPanel from '../components/HlsPanel'
import IntegrityAlert from '../components/IntegrityAlert'
import PlaybackCachePanel from '../components/PlaybackCachePanel'
import { usePlaybackCache } from '../lib/playback-cache'
import { useHls } from '../lib/hls'
import PlaybackPanel from '../components/PlaybackPanel'
import { usePlaybackPreferences, type LoopRange } from '../lib/playback'
import PlaylistPanel from '../components/PlaylistPanel'
import { playlistNeighbors, playlistUrl, useCollection } from '../lib/collections'
import VideoRating from '../components/VideoRating'
import { confirmAction } from '../components/prompt'
import type { EditorContext, Overlay } from '../editor/edit'
import FrameControls from '../editor/FrameControls'
import CompressPanel from '../editor/CompressPanel'
import CoverPanel from '../editor/CoverPanel'
import MergePanel from '../editor/MergePanel'
import MorePanel from '../editor/MorePanel'
import RotatePanel from '../editor/RotatePanel'
import Timeline from '../editor/Timeline'
import TrimPanel from '../editor/TrimPanel'
import { api, errorText } from '../lib/api'
import { formatBytes, formatDate, formatDuration } from '../lib/format'
import { useJobs, useTags, useVideo } from '../lib/queries'
import { shortcutBlocked } from '../lib/shortcuts'
import type { Video, VideoMedia } from '../lib/types'


const CODEC_NAMES: Record<string, string> = {
  h264: 'H.264', hevc: 'HEVC', av1: 'AV1', vp8: 'VP8', vp9: 'VP9', mpeg4: 'MPEG-4', prores: 'ProRes',
  aac: 'AAC', mp3: 'MP3', opus: 'Opus', vorbis: 'Vorbis', ac3: 'AC-3', eac3: 'E-AC-3', flac: 'FLAC', alac: 'ALAC',
}

function codecName(codec: string | null) {
  return codec ? CODEC_NAMES[codec] ?? codec.toUpperCase() : ''
}

function codecProfile(codec: string, media: VideoMedia) {
  const level = media.video_level
  // ffprobe reports H.264 levels ×10 and HEVC levels ×30.
  const divisor = codec === 'h264' ? 10 : codec === 'hevc' ? 30 : 0
  const suffix = level && divisor ? `@${(level / divisor).toFixed(1).replace(/\.0$/, '')}` : ''
  return media.video_profile ? `${media.video_profile}${suffix}` : ''
}

function bitDepth(pixFmt?: string) {
  if (!pixFmt) return 0
  const match = /p(9|10|12|14|16)(le|be)?$/.exec(pixFmt)
  return match ? Number(match[1]) : 8
}

function dynamicRange(transfer?: string) {
  return transfer === 'smpte2084' ? 'HDR10 (PQ)' : transfer === 'arib-std-b67' ? 'HLG' : ''
}

function formatBitrate(bps?: number) {
  return bps ? `${Math.round(bps / 1000).toLocaleString()} kbps` : ''
}

function channelLabel(channels?: number, layout?: string) {
  if (layout === 'mono' || channels === 1) return tr("单声道")
  if (layout === 'stereo' || channels === 2) return tr("立体声")
  if (layout?.startsWith('5.1')) return tr("5.1 声道")
  if (layout?.startsWith('7.1')) return tr("7.1 声道")
  return channels ? tr("{{v0}} 声道", { v0: channels }) : ''
}

function InfoPanel({ video, currentTime, onPause }: { video: Video; currentTime: number; onPause: () => void }) {
  useTranslation()

  const qc = useQueryClient()
  const navigate = useNavigate()
  const [title, setTitle] = useState(video.title)
  const [description, setDescription] = useState(video.description)
  const tags = useTags()
  const tagColors = new Map(tags.data?.map((t) => [t.name, t.color]))

  const save = async (patch: Record<string, unknown>) => {
    try {
      const v = await api.patch<Video>(`/api/videos/${video.id}`, patch)
      qc.setQueryData(['video', video.id], v)
      qc.invalidateQueries({ queryKey: ['videos'] })
      qc.invalidateQueries({ queryKey: ['folders'] })
      qc.invalidateQueries({ queryKey: ['tags'] })
    } catch (e) {
      notifications.show({ color: 'red', message: e instanceof Error ? e.message : String(e) })
    }
  }

  const remove = async () => {
    if (video.deleted_at) {
      const ok = await confirmAction({
        title: tr("彻底删除"),
        message: tr("文件将被永久删除，无法恢复。"),
        danger: true,
        confirm: tr("彻底删除"),
      })
      if (!ok) return
      await api.del(`/api/videos/${video.id}?permanent=true`)
      qc.invalidateQueries({ queryKey: ['videos'] })
      navigate('/trash')
      return
    }
    await api.del(`/api/videos/${video.id}`)
    qc.invalidateQueries({ queryKey: ['videos'] })
    qc.invalidateQueries({ queryKey: ['folders'] })
    notifications.show({ message: tr("已移到回收站") })
    navigate(-1)
  }

  const restore = async () => {
    const v = await api.post<Video>(`/api/videos/${video.id}/restore`)
    qc.setQueryData(['video', video.id], v)
    qc.invalidateQueries({ queryKey: ['videos'] })
  }

  const media: VideoMedia = video.media ?? {}
  const depth = bitDepth(media.pix_fmt)
  const rows: [string, string][] = [
    [tr("时长"), formatDuration(video.duration, true)],
    [tr("分辨率"), video.width ? `${video.width}×${video.height}${video.rotation ? tr("（旋转 {{v0}}°）", { v0: video.rotation }) : ''}` : '-'],
    [tr("帧率"), video.fps ? `${video.fps} fps${media.variable_frame_rate ? tr("（可变帧率，标称 {{v0}} fps）", { v0: media.nominal_fps }) : ''}` : '-'],
    [tr("大小"), formatBytes(video.size)],
    [tr("码率"), formatBitrate(video.bitrate) || '-'],
    [tr("容器"), video.container ? video.container.toUpperCase() : '-'],
    [tr("视频"), [
      [codecName(video.video_codec), codecProfile(video.video_codec, media)].filter(Boolean).join(' ') || '-',
      depth && `${depth}-bit${media.pix_fmt ? ` (${media.pix_fmt})` : ''}`,
      media.dolby_vision_profile ? tr('杜比视界 Profile {{v0}}', { v0: media.dolby_vision_profile }) : dynamicRange(media.color_transfer),
      formatBitrate(media.video_bitrate),
    ].filter(Boolean).join(' · ')],
    [tr("音频"), video.audio_codec ? [
      codecName(video.audio_codec),
      media.sample_rate && `${media.sample_rate / 1000} kHz`,
      channelLabel(media.channels, media.channel_layout),
      formatBitrate(media.audio_bitrate),
    ].filter(Boolean).join(' · ') : tr("无音频")],
    ...(video.integrity ? [[tr("完整性"), video.integrity.errors ? tr("发现 {{v0}} 处解码错误", { v0: video.integrity.errors }) : tr("完整解码未发现错误")] as [string, string]] : []),
    [tr("原文件名"), video.original_name || '-'],
    [tr("上传时间"), formatDate(video.created_at)],
  ]

  return (
    <Stack>
      <VideoRating video={video} />
      <TextInput
        label={tr("标题")}
        value={title}
        onChange={(e) => setTitle(e.currentTarget.value)}
        onBlur={() => title.trim() && title !== video.title && save({ title })}
      />
      <Textarea
        label={tr("描述")}
        autosize
        minRows={2}
        value={description}
        onChange={(e) => setDescription(e.currentTarget.value)}
        onBlur={() => description !== video.description && save({ description })}
      />
      <TagsInput label={tr("标签")} value={video.tags} onChange={(tags) => save({ tags })} placeholder={tr("输入后回车")} clearable />
      {video.tags.length > 0 && (
        <Group gap={6} mt={-6}>
          {video.tags.map((name) => (
            <Badge key={name} component={Link} to={`/library?${new URLSearchParams({ folder: 'all', tag: name })}`}
              variant="light" color={tagColors.get(name) ?? 'violet'} autoContrast leftSection={<IconHash size={10} />}
              style={{ cursor: 'pointer', textTransform: 'none' }}
              aria-label={tr("查看标签 {{v0}} 的视频", { v0: name })}>
              {name}
            </Badge>
          ))}
        </Group>
      )}
      <FolderSelect label={tr("文件夹")} value={video.folder_id} onChange={(folder_id) => save({ folder_id, move: true })} />
      <Table withRowBorders={false} verticalSpacing={4} fz="sm">
        <Table.Tbody>
          {rows.map(([k, v]) => (
            <Table.Tr key={k}>
              <Table.Td c="dimmed" w={80}>
                {k}
              </Table.Td>
              <Table.Td style={{ wordBreak: 'break-all' }}>{v}</Table.Td>
            </Table.Tr>
          ))}
        </Table.Tbody>
      </Table>
      <IntegrityAlert video={video} />
      {video.video_codec === 'h264' && depth > 8 && (
        <Alert color="yellow" p="xs">
          <Text size="sm">{tr("{{v0}}-bit H.264 在浏览器中通常无法硬件解码，网页播放可能卡顿。可生成 HLS 或转码为 8-bit 后播放。", { v0: depth })}</Text>
        </Alert>
      )}
      <Group gap="xs">
        <Button component="a" href={video.download_url} variant="light" leftSection={<IconDownload size={16} />}>{tr("下载原文件")}</Button>
        <LocalPlay video={video} currentTime={currentTime} showReveal onBeforeOpen={onPause} />
        {video.deleted_at ? (
          <Button variant="light" leftSection={<IconRestore size={16} />} onClick={restore}>{tr("恢复")}</Button>
        ) : null}
        <Button variant="light" color="red" leftSection={<IconTrash size={16} />} onClick={remove}>
          {video.deleted_at ? tr("彻底删除") : tr("删除")}
        </Button>
      </Group>
    </Stack>
  )
}

export default function VideoPage() {
  useTranslation()

  const { id } = useParams()
  const navigate = useNavigate()
  const qc = useQueryClient()
  const [params, setParams] = useSearchParams()
  const collectionId = params.get('collection')
  const collection = useCollection(collectionId)
  const { data: video, isLoading, error } = useVideo(id)
  const folderMode = params.get('playlist') === 'folder'
  const folderPlaylist = useQuery({
    queryKey: ['folder-playlist', id, video?.folder_id],
    queryFn: () => api.get<{ name: string; items: Video[] }>(`/api/videos/${id}/playlist`),
    enabled: folderMode && !!video && !video.deleted_at,
    refetchInterval: 3000,
  })
  const { preferences, save: savePreferences } = usePlaybackPreferences()
  const [theater, setTheater] = useState(false)
  const [loopRange, setLoopRange] = useState<LoopRange>()
  const [loopKey, setLoopKey] = useState(video?.stream_url)
  if (loopKey !== video?.stream_url) { setLoopKey(video?.stream_url); setLoopRange(undefined) }
  const hls = useHls(video)
  const playbackCache = usePlaybackCache(video)
  const [sourceMode, setSourceMode] = useState<boolean>()
  const [resumeSource, setResumeSource] = useState<{ position: number; playing: boolean; token: number }>()
  const [sourceKey, setSourceKey] = useState(video?.stream_url)
  if (sourceKey !== video?.stream_url) {
    setSourceKey(video?.stream_url); setSourceMode(undefined); setResumeSource(undefined)
  }
  const markers = useBookmarks(video)
  const jobs = useJobs()
  const player = useRef<MediaPlayerInstance>(null)
  const [time, setTime] = useState(0)
  const [overlay, setOverlay] = useState<Overlay>({})
  const tool = params.get('tool') ?? 'trim'
  const requestedTime = params.has('t') ? Number(params.get('t')) : undefined
  const initialTime = requestedTime !== undefined && Number.isFinite(requestedTime) && requestedTime >= 0 ? requestedTime : undefined
  const mergeIds = params.get('ids')?.split(',').filter(Boolean)

  const switchSource = (useHls: boolean) => {
    setResumeSource({ position: player.current?.currentTime ?? time,
      playing: player.current ? !player.current.state.paused : false, token: Date.now() })
    setSourceMode(useHls)
  }
  useEffect(() => {
    if (sourceMode === undefined && hls.data?.enabled && hls.data.package
      && (playbackCache.data?.ready === false || (player.current
        && player.current.state.paused && player.current.currentTime < 0.05))) setSourceMode(true)
  }, [hls.data, sourceMode, playbackCache.data?.ready])
  const usingHls = !!(sourceMode && hls.data?.enabled && hls.data.package)

  const seek = useCallback((t: number) => {
    if (player.current) player.current.currentTime = t
    setTime(t)
  }, [])
  const play = useCallback(() => void player.current?.play(), [])
  const pause = useCallback(() => void player.current?.pause(), [])
  const setOverlayStable = useCallback((o: Overlay) => setOverlay(o), [])

  const [overlayKey, setOverlayKey] = useState({ tool, id })
  if (overlayKey.tool !== tool || overlayKey.id !== id) {
    setOverlayKey({ tool, id })
    setOverlay({})
    if (overlayKey.id !== id) setTime(0)
  }

  const triageBusy = useRef(false)
  useEffect(() => {
    if (!video || video.deleted_at) return
    const loadNeighbors = async () => {
      if (!folderMode && collection.data) {
        const neighbors = playlistNeighbors(collection.data.items, video.id)
        return {
          prevUrl: neighbors.previous ? playlistUrl(neighbors.previous.id, collection.data.id) : null,
          nextUrl: neighbors.next ? playlistUrl(neighbors.next.id, collection.data.id) : null,
        }
      }
      if (folderMode && folderPlaylist.data) {
        const neighbors = playlistNeighbors(folderPlaylist.data.items, video.id)
        return {
          prevUrl: neighbors.previous ? `/videos/${neighbors.previous.id}?playlist=folder` : null,
          nextUrl: neighbors.next ? `/videos/${neighbors.next.id}?playlist=folder` : null,
        }
      }
      const data = await qc.fetchQuery({
        queryKey: ['folder-playlist', video.id, video.folder_id],
        queryFn: () => api.get<{ name: string; items: Video[] }>(`/api/videos/${video.id}/playlist`),
        staleTime: 10_000,
      })
      const neighbors = playlistNeighbors(data.items, video.id)
      return {
        prevUrl: neighbors.previous ? `/videos/${neighbors.previous.id}` : null,
        nextUrl: neighbors.next ? `/videos/${neighbors.next.id}` : null,
      }
    }

    const onKeyDown = (event: KeyboardEvent) => {
      if (triageBusy.current || shortcutBlocked(event) || event.shiftKey) return
      const key = event.key
      const lower = key.toLowerCase()
      if (key >= '0' && key <= '5') {
        event.preventDefault()
        const digit = Number(key)
        const nextRating = digit === 0 || video.rating === digit ? 0 : digit
        triageBusy.current = true
        void api.patch<Video>(`/api/videos/${video.id}`, { rating: nextRating }).then((updated) => {
          qc.setQueryData(['video', video.id], updated)
          void qc.invalidateQueries({ queryKey: ['videos'] })
          void qc.invalidateQueries({ queryKey: ['dashboard'] })
          notifications.show({
            message: nextRating ? tr('已评分 {{v0}} 星', { v0: nextRating }) : tr('已清除评分'),
          })
        }).catch((err) => {
          notifications.show({ color: 'red', message: errorText(err instanceof Error ? err : String(err)) })
        }).finally(() => { triageBusy.current = false })
        return
      }
      if (lower === 'h') {
        event.preventDefault()
        const nextFavorite = !video.favorite
        triageBusy.current = true
        void api.patch<Video>(`/api/videos/${video.id}`, { favorite: nextFavorite }).then((updated) => {
          qc.setQueryData(['video', video.id], updated)
          void qc.invalidateQueries({ queryKey: ['videos'] })
          void qc.invalidateQueries({ queryKey: ['dashboard'] })
          notifications.show({ message: nextFavorite ? tr('已收藏') : tr('已取消收藏') })
        }).catch((err) => {
          notifications.show({ color: 'red', message: errorText(err instanceof Error ? err : String(err)) })
        }).finally(() => { triageBusy.current = false })
        return
      }
      if (key === '[' || key === ']') {
        event.preventDefault()
        triageBusy.current = true
        void loadNeighbors().then(({ prevUrl, nextUrl }) => {
          const target = key === '[' ? prevUrl : nextUrl
          if (target) navigate(target)
          else notifications.show({ message: key === '[' ? tr('已是第一个视频') : tr('已是最后一个视频') })
        }).catch((err) => {
          notifications.show({ color: 'red', message: errorText(err instanceof Error ? err : String(err)) })
        }).finally(() => { triageBusy.current = false })
        return
      }
      if (lower === 'x') {
        event.preventDefault()
        triageBusy.current = true
        void (async () => {
          let nextTarget: string | null = null
          try {
            const neighbors = await loadNeighbors()
            nextTarget = neighbors.nextUrl ?? neighbors.prevUrl
          } catch { /* Fall back to navigating back. */ }
          await api.del(`/api/videos/${video.id}`)
          void qc.invalidateQueries({ queryKey: ['videos'] })
          void qc.invalidateQueries({ queryKey: ['folders'] })
          void qc.invalidateQueries({ queryKey: ['dashboard'] })
          notifications.show({ message: tr('已移到回收站') })
          if (nextTarget) navigate(nextTarget, { replace: true })
          else navigate(-1)
        })().catch((err) => {
          notifications.show({ color: 'red', message: errorText(err instanceof Error ? err : String(err)) })
        }).finally(() => { triageBusy.current = false })
      }
    }

    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [video, folderMode, collection.data, folderPlaylist.data, qc, navigate])

  if (isLoading) {
    return (
      <Center mih={300}>
        <Loader />
      </Center>
    )
  }
  if (error || !video) return <Alert color="red">{error instanceof Error ? error.message : tr("视频不存在")}</Alert>

  const videoJobs = (jobs.data ?? []).filter((j) => j.video_ids.includes(video.id)).slice(0, 5)
  const ingest = videoJobs.find((j) => j.kind === 'ingest' && ['running', 'queued', 'paused'].includes(j.status))
  const spriteJob = videoJobs.find((j) => j.kind === 'sprite' && ['running', 'queued', 'paused'].includes(j.status))
  const ctx: EditorContext = { video, currentTime: time, seek, play, pause, setOverlay: setOverlayStable }
  const ready = video.status === 'ready' && !video.deleted_at
  const maxW = video.width && video.height ? `calc(${theater ? 82 : 70}vh * ${video.width / video.height})` : undefined

  const reprocess = async () => {
    await api.post(`/api/videos/${video.id}/reprocess`)
    jobs.refetch()
  }

  const regenerateSprite = async () => {
    try {
      await api.post(`/api/videos/${video.id}/sprite`)
      notifications.show({ message: tr('已开始重新生成缩略图') })
      jobs.refetch()
    } catch (e) {
      notifications.show({ color: 'red', message: errorText(e instanceof Error ? e : String(e)) })
    }
  }

  return (
    <Stack>
      <Group justify="space-between">
        <Breadcrumbs style={{ minWidth: 0, flex: 1 }}>
          <Anchor component={Link} to="/library">{tr("视频库")}</Anchor>
          <Text truncate maw={400}>{video.title}</Text>
        </Breadcrumbs>
        <Button size="xs" variant={theater ? 'filled' : 'default'} aria-pressed={theater} onClick={() => setTheater(!theater)}>{tr('剧场模式')}</Button>
      </Group>
      {folderMode && folderPlaylist.data && <PlaylistPanel folder={folderPlaylist.data} videoId={video.id} />}
      {folderMode && folderPlaylist.error && <Alert color="orange">{tr("文件夹列表载入失败，自动续播已停止：")}{folderPlaylist.error.message}</Alert>}
      {!folderMode && collection.data && <PlaylistPanel collection={collection.data} videoId={video.id} />}
      {!folderMode && collection.error && <Alert color="orange">{tr("合集载入失败，自动续播已停止：")}{collection.error.message}</Alert>}
      <Grid gap="lg">
        <Grid.Col span={{ base: 12, lg: theater ? 12 : 8 }}>
          <Stack>
            <Box className="player-wrap" pos="relative" mx="auto" w="100%" maw={maxW}
              style={{ '--rv-transform': overlay.transform ?? 'none' } as React.CSSProperties}>
              {playbackCache.data?.ready === false && !usingHls ? <Alert color="blue">{tr('此视频需要兼容播放缓存或 HLS，准备好后即可播放。')}</Alert> : <Player key={`player:${video.stream_url}`} ref={player} video={video} onTimeUpdate={setTime}
                bookmarks={markers.data?.bookmarks} chapters={markers.data?.chapters}
                playbackRate={overlay.playbackRate} loopRange={loopRange}
                hlsUrl={usingHls ? hls.data!.package!.url : undefined} resumeSource={resumeSource}
                autoPlay={params.get('autoplay') === '1' && ready}
                resumePlayback={params.get('resume') === '1' && ready}
                initialTime={initialTime}
                onEnded={() => {
                  if (!preferences.autoNext || !ready) return
                  if (folderMode) {
                    if (!folderPlaylist.data || folderPlaylist.error) return
                    const next = playlistNeighbors(folderPlaylist.data.items, video.id).next
                    if (next) navigate(`/videos/${next.id}?playlist=folder&autoplay=1`)
                  } else if (collection.data && !collection.error) {
                    const next = playlistNeighbors(collection.data.items, video.id).next
                    if (next) navigate(playlistUrl(next.id, collection.data.id))
                  }
                }} />}
              {overlay.crop && video.width > 0 && (
                <div
                  className="crop-box"
                  style={{
                    left: `${(overlay.crop.x / video.width) * 100}%`,
                    top: `${(overlay.crop.y / video.height) * 100}%`,
                    width: `${(overlay.crop.width / video.width) * 100}%`,
                    height: `${(overlay.crop.height / video.height) * 100}%`,
                  }}
                />
              )}
            </Box>
            {video.thumbnails_url && (
              <Timeline video={video} currentTime={time} segments={overlay.segments} onSeek={seek} />
            )}
            <Group gap="xs">
              <Text size="sm" c="dimmed">
                {formatDuration(time, true)} / {formatDuration(video.duration, true)}
              </Text>
              <Button
                size="compact-sm"
                variant="subtle"
                leftSection={<IconCamera size={14} />}
                component="a"
                target="_blank"
                href={`/api/videos/${video.id}/frame?t=${time.toFixed(2)}`}
              >{tr("截图")}</Button>
              {ready && <Button size="compact-sm" variant="subtle" leftSection={<IconRefresh size={14} />}
                loading={!!spriteJob} onClick={() => void regenerateSprite()}>{tr('重新生成缩略图')}</Button>}
            </Group>

            {ready && <PlaybackCachePanel video={video} data={playbackCache.data} error={playbackCache.error} refetch={playbackCache.refetch} />}
            {ready && <HlsPanel key={`hls:${video.stream_url}`} video={video} data={hls.data}
              queryError={hls.error} refetch={hls.refetch} usingHls={usingHls} switchSource={switchSource} />}
            {ready && <PlaybackPanel key={`playback:${video.stream_url}`} duration={video.duration} currentTime={time}
              loop={loopRange} onLoop={setLoopRange} autoNext={preferences.autoNext}
              onAutoNext={(autoNext) => savePreferences({ autoNext })} folderMode={folderMode}
              onFolderMode={() => {
                const next = new URLSearchParams(params)
                if (folderMode) next.delete('playlist')
                else { next.set('playlist', 'folder'); next.delete('collection') }
                setParams(next)
              }} />}

            {ready && <BookmarkPanel key={`bookmarks:${video.stream_url}`} video={video} currentTime={time} seek={t => seekBookmark(player.current, t)} />}

            {ready && tool === 'trim' && <FrameControls video={video} currentTime={time} seek={seek} pause={pause} />}

            {video.status === 'processing' && (
              <Alert color="blue" title={tr("正在处理")}>
                {ingest ? `${ingest.message} ${Math.round(ingest.progress * 100)}%` : tr("正在生成预览与缩略图…")}
              </Alert>
            )}
            {video.status === 'error' && (
              <Alert color="red" title={tr("处理失败")}>
                <Text size="sm" style={{ whiteSpace: 'pre-wrap' }} lineClamp={6}>
                  {video.error}
                </Text>
                <Button size="xs" mt="xs" leftSection={<IconRefresh size={14} />} onClick={reprocess}>{tr("重新处理")}</Button>
              </Alert>
            )}

            {ready && (
              <ResponsiveEditor key={`editor:${video.id}`}>
                <Tabs
                  value={tool}
                  onChange={(v) => {
                    const next = new URLSearchParams(params)
                    next.set('tool', v ?? 'trim')
                    setParams(next, { replace: true })
                  }}
                  keepMounted={false}
                >
                  <Tabs.List mb="md">
                    <Tabs.Tab value="trim" leftSection={<IconCut size={14} />}>{tr("剪辑")}</Tabs.Tab>
                    <Tabs.Tab value="rotate" leftSection={<IconRotateClockwise size={14} />}>{tr("旋转")}</Tabs.Tab>
                    <Tabs.Tab value="merge" leftSection={<IconArrowsJoin size={14} />}>{tr("合并")}</Tabs.Tab>
                    <Tabs.Tab value="compress" leftSection={<IconZoomOut size={14} />}>{tr("压缩")}</Tabs.Tab>
                    <Tabs.Tab value="mixed" leftSection={<IconTool size={14} />}>{tr("混合编辑")}</Tabs.Tab>
                    <Tabs.Tab value="cover" leftSection={<IconPhoto size={14} />}>{tr("封面")}</Tabs.Tab>
                    <Tabs.Tab value="more" leftSection={<IconTool size={14} />}>{tr("更多")}</Tabs.Tab>
                  </Tabs.List>
                  <Tabs.Panel value="trim">
                    <TrimPanel {...ctx} />
                  </Tabs.Panel>
                  <Tabs.Panel value="rotate">
                    <RotatePanel {...ctx} />
                  </Tabs.Panel>
                  <Tabs.Panel value="merge">
                    <MergePanel {...ctx} initialIds={mergeIds} />
                  </Tabs.Panel>
                  <Tabs.Panel value="compress">
                    <CompressPanel {...ctx} />
                  </Tabs.Panel>
                  <Tabs.Panel value="mixed">
                    <CompressPanel {...ctx} mixed />
                  </Tabs.Panel>
                  <Tabs.Panel value="cover">
                    <CoverPanel {...ctx} getVideo={() => player.current?.el?.querySelector('video')} />
                  </Tabs.Panel>
                  <Tabs.Panel value="more">
                    <MorePanel {...ctx} />
                  </Tabs.Panel>
                </Tabs>
              </ResponsiveEditor>
            )}
          </Stack>
        </Grid.Col>
        <Grid.Col span={{ base: 12, lg: theater ? 12 : 4 }}>
          <Stack>
            <Paper withBorder p="md">
              <InfoPanel key={`${video.id}:${video.updated_at}`} video={video} currentTime={time} onPause={pause} />
            </Paper>
            <Paper withBorder p="md">
              <EditHistory videoId={video.id} />
            </Paper>
            {videoJobs.length > 0 && (
              <Paper withBorder p="md">
                <Text fw={600} mb="xs">{tr("相关任务")}</Text>
                <Stack gap="sm">
                  {videoJobs.map((j) => (
                    <JobRow key={j.id} job={j} compact />
                  ))}
                </Stack>
              </Paper>
            )}
          </Stack>
        </Grid.Col>
      </Grid>
    </Stack>
  )
}
