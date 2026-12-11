import { afterEach, expect, test, vi } from 'vitest'
import { api } from './api'
import { absolutePlayUrl, downloadM3u, m3uPlaylist, openExternalPlay, openInVlc } from './external-play'

vi.mock('./api', async (importOriginal) => ({
  ...await importOriginal<typeof import('./api')>(),
  api: { post: vi.fn() },
}))

afterEach(() => {
  vi.restoreAllMocks()
  vi.clearAllMocks()
})

test('m3u playlist embeds the absolute play url and strips newlines from the title', () => {
  expect(m3uPlaylist('clip\ntitle', 'https://host/api/external-play/tok')).toBe(
    '#EXTM3U\n#EXTINF:-1,clip title\nhttps://host/api/external-play/tok\n',
  )
})

test('absolutePlayUrl resolves against the current origin', () => {
  expect(absolutePlayUrl('/api/external-play/abc')).toBe(`${window.location.origin}/api/external-play/abc`)
})

test('openInVlc navigates to the vlc protocol handler', () => {
  const navigate = vi.fn()
  openInVlc('https://host/api/external-play/tok', navigate)
  expect(navigate).toHaveBeenCalledWith('vlc://https://host/api/external-play/tok')
})

test('downloadM3u creates a playlist file download', () => {
  const anchor = { click: vi.fn(), download: '', href: '' }
  vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:playlist')
  vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {})
  vi.spyOn(document, 'createElement').mockReturnValue(anchor as unknown as HTMLAnchorElement)
  downloadM3u('my/clip', 'https://host/play')
  expect(anchor.download).toBe('my_clip.m3u')
  expect(anchor.click).toHaveBeenCalled()
})

test('openExternalPlay mints a token then opens VLC', async () => {
  vi.mocked(api.post).mockResolvedValue({ url: '/api/external-play/tok', expires_at: '2099-01-01T00:00:00Z' })
  const navigate = vi.fn()
  await openExternalPlay('vid', 'Title', 'vlc', navigate)
  expect(api.post).toHaveBeenCalledWith('/api/videos/vid/external-play')
  expect(navigate).toHaveBeenCalledWith(`vlc://${window.location.origin}/api/external-play/tok`)
})

test('openExternalPlay mints a token then downloads m3u', async () => {
  vi.mocked(api.post).mockResolvedValue({ url: '/api/external-play/tok', expires_at: '2099-01-01T00:00:00Z' })
  const anchor = { click: vi.fn(), download: '', href: '' }
  vi.spyOn(URL, 'createObjectURL').mockReturnValue('blob:x')
  vi.spyOn(URL, 'revokeObjectURL').mockImplementation(() => {})
  vi.spyOn(document, 'createElement').mockReturnValue(anchor as unknown as HTMLAnchorElement)
  await openExternalPlay('vid', 'Title', 'm3u')
  expect(api.post).toHaveBeenCalledWith('/api/videos/vid/external-play')
  expect(anchor.click).toHaveBeenCalled()
  expect(anchor.download).toBe('Title.m3u')
})
