import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { cleanup, fireEvent, render } from '@testing-library/react'
import { afterEach, expect, test } from 'vitest'
import ThumbnailScrub from './ThumbnailScrub'

afterEach(cleanup)

test('moving along the strip selects a cached sprite tile and leaving clears the preview', () => {
  const client = new QueryClient()
  client.setQueryData(['vtt', '/frames.vtt'], [0, 1].map(index => ({
    start: 5 * index, x: 160 * index, y: 0, w: 160, h: 90, url: '/frames.jpg',
  })))
  const { container } = render(<QueryClientProvider client={client}>
    <ThumbnailScrub url="/frames.vtt" duration={10} />
  </QueryClientProvider>)
  const strip = container.querySelector<HTMLElement>('.scrub-strip')!
  strip.getBoundingClientRect = () => new DOMRect(10, 0, 100, 20)
  fireEvent.pointerMove(strip, { clientX: 80 })
  expect(strip.textContent).toBe('0:07')
  expect(strip.querySelector<HTMLElement>('.scrub-frame')?.style.backgroundPosition).toBe('100% 0%')
  fireEvent.pointerMove(strip, { clientX: 30 })
  expect(strip.textContent).toBe('0:02')
  fireEvent.pointerLeave(strip)
  expect(strip.querySelector('.scrub-frame')).toBeNull()
  client.clear()
})
