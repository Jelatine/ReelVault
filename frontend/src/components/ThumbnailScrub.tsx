import { useState } from 'react'
import { useQuery } from '@tanstack/react-query'
import { parseVtt } from '../lib/vtt'
import { formatDuration } from '../lib/format'

export default function ThumbnailScrub({ url, duration }: { url: string; duration: number }) {
  const [fraction, setFraction] = useState<number>()
  const { data } = useQuery({
    queryKey: ['vtt', url],
    queryFn: async ({ signal }) => {
      const response = await fetch(url, { signal })
      if (!response.ok) throw new Error(response.statusText)
      return parseVtt(await response.text(), new URL(url, window.location.href).href)
    },
    staleTime: Infinity,
    retry: false,
  })
  if (!data?.length) return null
  const width = Math.max(...data.map(frame => frame.x + frame.w))
  const height = Math.max(...data.map(frame => frame.y + frame.h))
  const time = (fraction ?? 0) * duration
  const cue = data.findLast(frame => frame.start <= time)
  return <div className="scrub-strip" aria-hidden="true"
    onPointerLeave={() => setFraction(undefined)}
    onPointerMove={event => {
      const bounds = event.currentTarget.getBoundingClientRect()
      setFraction(Math.min(1, Math.max(0, (event.clientX - bounds.left) / bounds.width)))
    }}>
    {fraction !== undefined && cue && <>
      <div className="scrub-frame" style={{ backgroundImage: `url("${cue.url}")`,
        backgroundSize: `${100 * width / cue.w}% ${100 * height / cue.h}%`,
        backgroundPosition: `${100 * cue.x / (width - cue.w || 1)}% ${100 * cue.y / (height - cue.h || 1)}%` }} />
      <span className="thumb-duration">{formatDuration(time)}</span>
    </>}
    <div className="scrub-track"><div style={{ width: `${(fraction ?? 0) * 100}%` }} /></div>
  </div>
}
