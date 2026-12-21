import { MantineProvider } from '@mantine/core'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import LocalPlay from './LocalPlay'
import { api } from '../lib/api'
import type { Video } from '../lib/types'

vi.mock('../lib/api', () => ({
  api: { get: vi.fn(), post: vi.fn() },
  errorText: (e: unknown) => String(e),
}))

const sampleVideo = {
  id: 'vid-1',
  title: 'Demo',
  status: 'ready',
  deleted_at: null,
} as unknown as Video

function wrap(node: React.ReactNode) {
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  return render(
    <QueryClientProvider client={qc}>
      <MantineProvider>{node}</MantineProvider>
    </QueryClientProvider>,
  )
}

describe('LocalPlay', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    vi.stubGlobal('matchMedia', () => ({ matches: false, addEventListener() {}, removeEventListener() {} }))
    vi.mocked(api.get).mockResolvedValue(true)
    vi.mocked(api.post).mockResolvedValue({ ok: true })
  })

  it('sends current position on play, invokes onBeforeOpen, and reveals file', async () => {
    const onBeforeOpen = vi.fn()
    wrap(<LocalPlay video={sampleVideo} currentTime={37.25} showReveal onBeforeOpen={onBeforeOpen} />)

    const playBtn = await screen.findByRole('button', { name: '用本地播放器打开' })
    fireEvent.click(playBtn)
    await waitFor(() => {
      expect(onBeforeOpen).toHaveBeenCalledTimes(1)
      expect(api.post).toHaveBeenCalledWith('/api/videos/vid-1/local-play', { position: 37.25 })
    })

    const revealBtn = screen.getByRole('button', { name: '显示原文件' })
    fireEvent.click(revealBtn)
    await waitFor(() => {
      expect(api.post).toHaveBeenCalledWith('/api/videos/vid-1/reveal')
    })
  })
})
