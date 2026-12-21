import { MantineProvider } from '@mantine/core'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'
import CleanupPanel from './CleanupPanel'
import { api } from '../lib/api'
import { confirmAction } from './prompt'

vi.mock('../lib/api', () => ({
  api: { get: vi.fn(), post: vi.fn() },
  errorText: (e: unknown) => String(e),
}))
vi.mock('./prompt', () => ({
  confirmAction: vi.fn(),
}))

function wrap(node: React.ReactNode) {
  const qc = new QueryClient({ defaultOptions: { queries: { retry: false } } })
  return render(
    <QueryClientProvider client={qc}>
      <MantineProvider>{node}</MantineProvider>
    </QueryClientProvider>,
  )
}

describe('CleanupPanel', () => {
  beforeEach(() => {
    vi.clearAllMocks()
    vi.stubGlobal('matchMedia', () => ({ matches: false, addEventListener() {}, removeEventListener() {} }))
  })

  it('shows preview counts and triggers manual cleanup after confirmation', async () => {
    vi.mocked(api.get).mockResolvedValue({
      legacy_audit_events: 2,
      legacy_subtitle_tracks: 1,
      legacy_subtitle_cues: 5,
      legacy_subtitle_assets: 1,
      orphan_items: 3,
      reclaimable_bytes: 2048,
      skipped_active_jobs: false,
    })
    vi.mocked(confirmAction).mockResolvedValue(true)
    vi.mocked(api.post).mockResolvedValue({
      legacy_audit_events: 2,
      legacy_subtitle_tracks: 1,
      legacy_subtitle_cues: 5,
      legacy_subtitle_assets: 1,
      orphan_items: 3,
      reclaimed_bytes: 2048,
      skipped_active_jobs: false,
    })

    wrap(<CleanupPanel />)

    expect(await screen.findByText('残留审计事件：2 条')).toBeTruthy()
    const button = screen.getByRole('button', { name: '清理历史残留' })
    fireEvent.click(button)

    await waitFor(() => {
      expect(confirmAction).toHaveBeenCalledTimes(1)
      expect(api.post).toHaveBeenCalledWith('/api/system/cleanup')
    })
  })
})
