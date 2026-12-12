import { useQuery } from '@tanstack/react-query'
import { api } from '../lib/api'
import type { Video } from '../lib/types'

export interface TimingIndex { frames: number[]; keyframes: number[]; offset: number; total: number }

export function useTiming(video: Video, currentTime: number) {
  const start = Math.max(0, Math.floor(currentTime / 60) * 60)
  return useQuery({
    queryKey: ['timing', video.id, video.stream_url, start],
    queryFn: () => api.get<TimingIndex>(`/api/videos/${video.id}/timing?fields=frames&window_start=${start}`),
    enabled: video.status === 'ready' && !video.deleted_at,
    staleTime: Infinity,
  })
}

export function useKeyframes(video: Video, enabled: boolean) {
  return useQuery({
    queryKey: ['keyframes', video.id, video.stream_url],
    queryFn: () => api.get<Pick<TimingIndex, 'keyframes'>>(`/api/videos/${video.id}/timing?keyfields=frames`),
    enabled: enabled && video.status === 'ready' && !video.deleted_at,
    staleTime: Infinity,
  })
}
