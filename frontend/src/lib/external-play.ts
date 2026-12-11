import { api } from './api'

export interface ExternalPlay {
  url: string
  expires_at: string
}

export function mintExternalPlay(videoId: string) {
  return api.post<ExternalPlay>(`/api/videos/${videoId}/external-play`)
}

export function absolutePlayUrl(path: string) {
  return new URL(path, window.location.href).href
}

export function m3uPlaylist(title: string, url: string) {
  const safe = title.replace(/[\r\n]/g, ' ').trim() || 'video'
  return `#EXTM3U\n#EXTINF:-1,${safe}\n${url}\n`
}

export function downloadM3u(title: string, url: string) {
  const blob = new Blob([m3uPlaylist(title, url)], { type: 'audio/x-mpegurl;charset=utf-8' })
  const href = URL.createObjectURL(blob)
  const link = document.createElement('a')
  link.href = href
  link.download = `${title.replace(/[\\/:*?"<>|]+/g, '_').trim() || 'video'}.m3u`
  link.click()
  window.setTimeout(() => URL.revokeObjectURL(href), 1000)
}

export function openInVlc(url: string, navigate: (href: string) => void = (href) => { window.location.href = href }) {
  navigate(`vlc://${url}`)
}

export async function openExternalPlay(
  videoId: string,
  title: string,
  mode: 'vlc' | 'm3u',
  navigate?: (href: string) => void,
) {
  const minted = await mintExternalPlay(videoId)
  const url = absolutePlayUrl(minted.url)
  if (mode === 'vlc') openInVlc(url, navigate)
  else downloadM3u(title, url)
}
