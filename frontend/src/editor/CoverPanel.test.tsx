import { MantineProvider } from '@mantine/core'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { cleanup, fireEvent, render, screen } from '@testing-library/react'
import { afterEach, beforeAll, expect, test, vi } from 'vitest'
import type { Video } from '../lib/types'
import CoverPanel from './CoverPanel'

vi.mock('./edit', async importOriginal => ({ ...await importOriginal<typeof import('./edit')>(), useSubmitEdit: () => ({ submit: vi.fn(), busy: false }) }))
beforeAll(() => {
  vi.stubGlobal('matchMedia', () => ({ matches: false, addEventListener() {}, removeEventListener() {} }))
})
afterEach(cleanup)

function show(media: Video['media']) {
  render(<MantineProvider><QueryClientProvider client={new QueryClient()}>
    <CoverPanel video={{ id: 'v', duration: 10, poster_url: "/poster.jpg", cover_time: null, media } as Video} currentTime={0} seek={vi.fn()} play={vi.fn()} pause={vi.fn()} setOverlay={vi.fn()} />
  </QueryClientProvider></MantineProvider>)
}

test('automatic and uploaded covers are described', () => {
  show({ auto_cover_time: 3.25 })
  expect(screen.getByText('当前为自动选取的封面（0:03.2）')).toBeDefined()
  cleanup()
  show({ auto_cover_time: 3.25, custom_cover: true })
  expect(screen.getByText('当前为上传的自定义封面')).toBeDefined()
})

test('a failed poster can be retried without saving a cover', () => {
  show({})
  const image = screen.getByRole('img')
  fireEvent.error(image)
  fireEvent.click(screen.getByText('封面加载失败，点击重试'))
  expect(screen.getByRole('img')).not.toBe(image)
})
