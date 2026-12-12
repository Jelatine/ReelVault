// Read the ephemeral grant on stdin to keep it out of process arguments.
import { chromium } from '@playwright/test'
import { readFileSync } from 'node:fs'

const [, , origin, count] = process.argv
const url = readFileSync(0, 'utf8')
const browser = await chromium.launch()
try {
  const page = await browser.newPage()
  const offsets = []
  page.on('request', request => {
    if (request.url() === url) offsets.push(Number(request.headers().range?.match(/bytes=(\d+)/)?.[1] ?? 0))
  })
  await page.goto(origin + '/healthz')
  const samples = await page.evaluate(async ({ url, count }) => {
    const video = document.createElement('video')
    video.crossOrigin = 'anonymous'
    video.muted = true
    video.preload = 'auto'
    document.body.append(video)
    function wait(name) {
      return new Promise((resolve, reject) => {
        const timer = setTimeout(() => reject(new Error('Timeout waiting for ' + name)), name === 'loadeddata' ? 60000 : 15000)
        video.onerror = () => reject(new Error('Video error ' + video.error?.code))
        video.addEventListener(name, () => {
          clearTimeout(timer)
          resolve()
        }, { once: true })
      })
    }
    const ready = wait('loadeddata')
    video.src = url
    await ready
    const duration = video.duration
    if (!Number.isFinite(duration) || duration <= 1) throw new Error('Missing video duration')
    const times = []
    let seed = 42
    for (let i = 0; i < count; i++) {
      seed = (Math.imul(1664525, seed) + 1013904223) >>> 0
      const target = seed / 2 ** 32 * (duration - 1)
      const seeked = wait('seeked')
      const start = performance.now()
      video.currentTime = target
      await seeked
      if (Math.abs(video.currentTime - target) > 0.1) throw new Error('Seek missed target')
      times.push(performance.now() - start)
    }
    return { times, duration }
  }, { url, count: Number(count) })
  console.log(JSON.stringify({ ...samples, offsets }))
} finally {
  await browser.close()
}
