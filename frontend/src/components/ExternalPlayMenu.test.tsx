import { MantineProvider, Menu } from '@mantine/core'
import { notifications } from '@mantine/notifications'
import { cleanup, fireEvent, render, screen, waitFor } from '@testing-library/react'
import { afterEach, beforeEach, expect, test, vi } from 'vitest'
import * as externalPlay from '../lib/external-play'
import type { Video } from '../lib/types'
import { ExternalPlayButton, ExternalPlayMenuItems } from './ExternalPlayMenu'

vi.mock('../lib/external-play', async (importOriginal) => ({
  ...await importOriginal<typeof import('../lib/external-play')>(),
  openExternalPlay: vi.fn(),
}))
vi.mock('@mantine/notifications', () => ({ notifications: { show: vi.fn() } }))

beforeEach(() => {
  vi.stubGlobal('matchMedia', () => ({ matches: false, addEventListener() {}, removeEventListener() {} }))
  vi.stubGlobal('ResizeObserver', class { observe() {} unobserve() {} disconnect() {} })
})
afterEach(() => { cleanup(); vi.clearAllMocks(); vi.unstubAllGlobals(); vi.restoreAllMocks() })

const video = { id: 'vid', title: 'Demo', status: 'ready', deleted_at: null } as Video

test('menu items open VLC through the external-play helper', async () => {
  vi.mocked(externalPlay.openExternalPlay).mockResolvedValue(undefined)
  const done = vi.fn()
  render(<MantineProvider env="test"><Menu opened><Menu.Dropdown>
    <ExternalPlayMenuItems video={video} onDone={done} />
  </Menu.Dropdown></Menu></MantineProvider>)
  fireEvent.click(screen.getByText('用 VLC 打开'))
  await waitFor(() => expect(externalPlay.openExternalPlay).toHaveBeenCalledWith('vid', 'Demo', 'vlc'))
  expect(done).toHaveBeenCalled()
})

test('detail button hides for deleted videos and shows actions when ready', () => {
  const { rerender } = render(<MantineProvider env="test"><ExternalPlayButton video={{ ...video, deleted_at: '2026-01-01' }} /></MantineProvider>)
  expect(screen.queryByText('用本地播放器打开')).toBeNull()
  rerender(<MantineProvider env="test"><ExternalPlayButton video={video} /></MantineProvider>)
  fireEvent.click(screen.getByRole('button', { name: '用本地播放器打开' }))
  expect(screen.getByText('下载播放列表 (.m3u)')).toBeTruthy()
})

test('failed mint shows a notification', async () => {
  vi.mocked(externalPlay.openExternalPlay).mockRejectedValue(new Error('网络错误'))
  render(<MantineProvider env="test"><Menu opened><Menu.Dropdown>
    <ExternalPlayMenuItems video={video} />
  </Menu.Dropdown></Menu></MantineProvider>)
  fireEvent.click(screen.getByText('下载播放列表 (.m3u)'))
  await waitFor(() => expect(notifications.show).toHaveBeenCalledWith(expect.objectContaining({ color: 'red', message: '网络错误' })))
})
