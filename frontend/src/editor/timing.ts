import { useQuery } from '@tanstack/react-query'
import { api } from '../lib/api'
import type { Video } from '../lib/types'

export interface TimingIndex { frames: number[]; keyframes: number[]; offset: number; total: number }

export function useTiming(video: Video, currentTime: number) {
  const start = Math.max(0, Math.floor(currentTime / 60) * 60)
  return useQuery({
    queryKey: ['timing', video.id, video.stream_url, start],
    queryFn: () => api.get<TimingIndex>(`/api/videos/${video.id}/timing?window_start=${start}`),
    enabled: video.status === 'ready' && !video.deleted_at,
    staleTime: Infinity,
  })
}
