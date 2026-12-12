// Preserve Vidstack's request and drag lifecycle. Only defer repeated cold seeks.
export function installSliderSeek(root: HTMLElement) {
  let timer: number | undefined
  let replay: Event | undefined
  let last = -Infinity
  const onSeek = (event: Event) => {
    if (event === replay) return
    window.clearTimeout(timer)
    const target = event.target
    if (!(target instanceof Element) || !target.closest('[data-media-time-slider]')) return
    const now = performance.now()
    const immediate = now - last >= 110
    last = now
    if (immediate) return
    event.stopPropagation()
    timer = window.setTimeout(() => {
      replay = event
      try {
        if (root.contains(target)) target.dispatchEvent(event)
      } finally {
        replay = undefined
      }
    }, 110)
  }
  root.addEventListener('media-seek-request', onSeek, true)
  return () => {
    window.clearTimeout(timer)
    root.removeEventListener('media-seek-request', onSeek, true)
  }
}
