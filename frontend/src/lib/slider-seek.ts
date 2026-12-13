import type { MediaPlayerInstance } from '@vidstack/react'

export function seekBookmark(player: MediaPlayerInstance | null, time: number) {
  player?.remoteControl.seek(time, new Event('bookmark-seek'))
}

const repeatWindow = 300

// Preserve Vidstack's request and drag lifecycle. Only defer repeated cold seeks.
export function installSliderSeek(root: HTMLElement) {
  let timer: number | undefined
  let replay: Event | undefined
  let last = -Infinity
  // Vidstack previews drag-value-change and commits on drag-end. Cancel
  // pending clicks as soon as a new gesture starts, including long drags.
  let start: number | undefined
  let dragged = false
  const onDrag = (event: Event) => {
    if (!(event.target instanceof Element) || !event.target.matches('[data-media-time-slider]')) return
    const value = (event as CustomEvent<number>).detail
    if (event.type === 'drag-start') {
      window.clearTimeout(timer)
      start = value
      dragged = false
    } else if (start !== undefined) {
      dragged ||= value !== start
      if (event.type === 'drag-end') start = undefined
    }
  }
  const dragEvents = ['drag-start', 'drag-value-change', 'drag-end']
  for (const name of dragEvents) root.addEventListener(name, onDrag, true)
  const onSeek = (event: Event) => {
    if (event === replay) return
    window.clearTimeout(timer)
    const target = event.target
    if (!(target instanceof Element)) return
    const slider = target.closest('[data-media-time-slider]')
    const bookmark = (event as CustomEvent<number> & { trigger?: Event }).trigger?.type === 'bookmark-seek'
    if (!slider && !bookmark) return
    const now = performance.now()
    const immediate = now - last >= repeatWindow
    last = now
    const released = slider && dragged
    dragged = false
    if (immediate || released) return
    const time = (event as CustomEvent<number>).detail
    const buffered = root.querySelector('video')?.buffered
    if (buffered) {
      for (let i = 0; i < buffered.length; i++) {
        if (time >= buffered.start(i) && time < buffered.end(i)) return
      }
    }
    event.stopPropagation()
    timer = window.setTimeout(() => {
      replay = event
      try {
        if (root.contains(target)) target.dispatchEvent(event)
      } finally {
        replay = undefined
      }
    }, repeatWindow)
  }
  root.addEventListener('media-seek-request', onSeek, true)
  return () => {
    window.clearTimeout(timer)
    for (const name of dragEvents) root.removeEventListener(name, onDrag, true)
    root.removeEventListener('media-seek-request', onSeek, true)
  }
}
