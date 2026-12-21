import type { MediaPlayerInstance } from '@vidstack/react'

export function seekBookmark(player: MediaPlayerInstance | null, time: number) {
  player?.remoteControl.seek(time, new Event('bookmark-seek'))
}

const repeatWindow = 300

// Preserve Vidstack's request and drag lifecycle. Only defer repeated cold seeks.
export function installSliderSeek(root: HTMLElement) {
  let timer: number | undefined
  let sequence = 0
  type Command = { id: number, time: number, started: number, source: string }
  let pending: Command | undefined
  let active: Command | undefined
  const log = (cmd: Command, result: string, video?: HTMLVideoElement) => {
    console.info('[seek]', new Date().toISOString(), {
      id: cmd.id, source: cmd.source, target: cmd.time, result,
      elapsedMs: Math.round(performance.now() - cmd.started),
      actual: video?.currentTime, errorCode: video?.error?.code,
    })
  }
  const cancel = () => {
    window.clearTimeout(timer)
    if (pending) log(pending, 'cancelled')
    pending = undefined
  }
  const commit = (cmd: Command) => {
    if (active) log(active, 'superseded')
    active = cmd
    log(cmd, 'dispatch')
  }
  const finish = (event: Event) => {
    const video = event.target
    if (!active || !(video instanceof HTMLVideoElement)) return
    if (event.type === 'seeked' && video.seeking) return
    log(active, event.type, video)
    active = undefined
  }
  const results = ['seeked', 'error', 'emptied']
  for (const name of results) root.addEventListener(name, finish, true)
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
      cancel()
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
    cancel()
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
    const time = (event as CustomEvent<number>).detail
    const cmd = { id: ++sequence, time, started: now, source: bookmark ? 'bookmark' : released ? 'drag' : 'slider' }
    const video = root.querySelector('video')
    // Slow range reads can outlast the click window. Still allow a new
    // target after a quiet interval even if the old seek never completes.
    if (released || (immediate && !video?.seeking)) return commit(cmd)
    const buffered = video?.buffered
    if (buffered) {
      for (let i = 0; i < buffered.length; i++) {
        if (time >= buffered.start(i) && time < buffered.end(i)) return commit(cmd)
      }
    }
    event.stopPropagation()
    pending = cmd
    log(cmd, 'deferred')
    timer = window.setTimeout(() => {
      pending = undefined
      if (!root.contains(target)) return log(cmd, 'detached')
      commit(cmd)
      replay = event
      try {
        target.dispatchEvent(event)
      } finally {
        replay = undefined
      }
    }, repeatWindow)
  }
  root.addEventListener('media-seek-request', onSeek, true)
  return () => {
    cancel()
    if (active) log(active, 'disposed')
    for (const name of results) root.removeEventListener(name, finish, true)
    for (const name of dragEvents) root.removeEventListener(name, onDrag, true)
    root.removeEventListener('media-seek-request', onSeek, true)
  }
}
