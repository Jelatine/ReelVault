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
  vi.advanceTimersByTime(300)
  expect(received).toEqual([1, 3])
  seek(4)
  seek(5)
  dispose()
  vi.runAllTimers()
  expect(received).toEqual([1, 3, 4])
})

test('a buffered target replaces a pending cold seek immediately', () => {
  const { root, seek, received } = setup()
  Object.defineProperty(root.querySelector('video'), 'buffered', {
    value: { length: 1, start: () => 10, end: () => 15 },
  })
  seek(1)
  seek(9)
  seek(12)
  expect(received).toEqual([1, 12])
  vi.runAllTimers()
  expect(received).toEqual([1, 12])
})

test('drag previews cancel an outstanding click and release commits immediately', () => {
  const { slider, seek, received } = setup()
  seek(1)
  seek(2)
  const drag = (type: string, detail: number) => slider.dispatchEvent(new CustomEvent(type, { detail }))
  drag('drag-start', 3)
  drag('drag-value-change', 7)
  expect(received).toEqual([1])
  drag('drag-end', 8)
  seek(8)
  expect(received).toEqual([1, 8])
  vi.runAllTimers()
  expect(received).toEqual([1, 8])
})

test('bookmark and slider clicks share one pending unbuffered seek', () => {
  const { root, seek, received } = setup()
  const bookmark = (detail: number) => root.querySelector('video')!.dispatchEvent(
    Object.assign(new CustomEvent('media-seek-request', { detail, bubbles: true }),
      { trigger: new Event('bookmark-seek') }),
  )
  bookmark(10)
  seek(20)
  bookmark(30)
  expect(received).toEqual([10])
  vi.advanceTimersByTime(300)
  expect(received).toEqual([10, 30])
  bookmark(40)
  bookmark(50)
  seek(60)
  vi.advanceTimersByTime(300)
  expect(received).toEqual([10, 30, 40, 60])
})

test('a slow seek coalesces further cold clicks beyond the repeat window and logs completion', () => {
  const { root, seek, received, dispose } = setup()
  const info = vi.spyOn(console, 'info').mockImplementation(() => {})
  try {
    const video = root.querySelector('video')!
    seek(1)
    Object.defineProperty(video, 'seeking', { configurable: true, value: true })
    vi.advanceTimersByTime(500)
    seek(20)
    vi.advanceTimersByTime(200)
    seek(30)
    expect(received).toEqual([1])
    vi.advanceTimersByTime(300)
    expect(received).toEqual([1, 30])
    Object.defineProperty(video, 'seeking', { value: false })
    video.currentTime = 30
    video.dispatchEvent(new Event('seeked'))
    expect(info).toHaveBeenCalledWith('[seek]', expect.stringMatching(/Z$/),
      expect.objectContaining({ target: 30, actual: 30, result: 'seeked', elapsedMs: 300 }))
  } finally {
    dispose()
    info.mockRestore()
  }
})
