import { afterEach, expect, test, vi } from 'vitest'
import { installSliderSeek } from './slider-seek'

afterEach(() => { vi.useRealTimers() })

function setup() {
  vi.useFakeTimers()
  const root = document.createElement('div')
  root.innerHTML = '<video></video><div data-media-time-slider></div>'
  const slider = root.lastElementChild!
  const received: number[] = []
  const dispose = installSliderSeek(root)
  root.addEventListener('media-seek-request', e => received.push((e as CustomEvent<number>).detail))
  const seek = (detail: number) => slider.dispatchEvent(new CustomEvent('media-seek-request', { detail, bubbles: true }))
  return { root, slider, seek, received, dispose }
}

test('first click is immediate, only the final repeat survives, disposal cancels pending work', () => {
  const { seek, received, dispose } = setup()
  seek(1)
  seek(2)
  seek(3)
  expect(received).toEqual([1])
  vi.advanceTimersByTime(110)
  expect(received).toEqual([1, 3])
  seek(4)
  seek(5)
  dispose()
  vi.runAllTimers()
  expect(received).toEqual([1, 3, 4])
})
