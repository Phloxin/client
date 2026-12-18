// node --test native/media-probe/viewer/sync-analysis.test.mjs
import { test } from 'node:test'
import assert from 'node:assert/strict'
import {
  NTP_UNIX_OFFSET_MS,
  analyse,
  bufferBetween,
  chromiumSkew,
  contextToPage,
  firstPull,
  flashOnsets,
  median,
  pageClock,
  playoutDelayBetween,
  pulseOnsets,
  rtpAt,
  sourceClock,
  summarise
} from './sync-analysis.mjs'

const ORIGIN = 1_797_000_000_000.5

test('the page clock follows Date.now(), whose whole milliseconds read up to 1 ms early', () => {
  // The page's wall clock runs 2 ms ahead of Date.now() here; Date.now() floors.
  const samples = []
  for (let i = 0; i < 100; i++) {
    const page = 1000 + i * 7.3
    const wall = Math.floor(ORIGIN + page - 2)
    samples.push([ORIGIN, page, wall, page])
  }
  const clock = pageClock(samples)
  assert.ok(Math.abs(clock.offset - 2) < 0.1, `offset ${clock.offset}`)
  // A system-clock time and back.
  const page = clock.toPage(ORIGIN + 5000 - 2)
  assert.ok(Math.abs(page - 5000) < 0.1, `${page}`)
  assert.ok(Math.abs(clock.toUnix(page) - (ORIGIN + 5000 - 2)) < 1e-6)
})

// A frame row: [expectedDisplayTime, presentationTime, now, mediaTime, presentedFrames,
// captureTime, receiveTime, rtpTimestamp, luma, width, height, processingDuration].
const frame = (display, n, luma) => [display, display - 5, display - 6, 0, n, null, null, 0, luma, 1280, 720, 0.001]

test('a flash is the first lit picture after an unlit one, in the second it was shown in', () => {
  const frames = [frame(990, 1, 16), frame(1020, 2, 16), frame(1037, 3, 235), frame(1053, 4, 235), frame(1070, 5, 16), frame(2036, 8, 16), frame(2053, 10, 200)]
  const onsets = flashOnsets(frames, 1000)
  assert.deepEqual(
    onsets.map((o) => [o.second, o.display, o.presentedGap]),
    [
      [0, 1037, 1],
      [1, 2053, 2]
    ]
  )
  // A grey square is not lit; a picture that could not be read is not either.
  assert.equal(flashOnsets([frame(10, 1, 16), frame(26, 2, 127), frame(43, 3, null)], 0).length, 0)
})

test('context times go onto the page clock through the nearest output timestamp', () => {
  const out = [
    [1.0, 5000, 1.04, 5040, 0.01, 0.03],
    [1.1, 5100.5, 1.14, 5140, 0.01, 0.03],
    [0, 0, 0, 0, 0.01, 0.03]
  ]
  assert.equal(contextToPage(out, 1.02), 5020)
  assert.equal(contextToPage(out, 1.11), 5110.5)
  assert.equal(contextToPage([], 1), null)
  // A pulse found at frame 52_800 (1.1 s at 48 kHz), 50 ms long.
  const pulses = pulseOnsets([[52_800, 55_200, 0.5]], out, 48_000, 4000)
  assert.deepEqual(pulses, [{ second: 1, played: 5100.5, lengthMs: 50, peak: 0.5 }])
})

test('the RTP time of a capture time comes from the sound sender reports, across the wrap', () => {
  const reports = [
    { ntpUnixMs: 10_000, rtpTs: 2 ** 32 - 960 },
    { ntpUnixMs: 15_000.02, rtpTs: (2 ** 32 - 960 + 5000 * 48) >>> 0 }
  ]
  assert.deepEqual(rtpAt(reports, 11_000), { rtp: (2 ** 32 - 960 + 48_000) >>> 0, spread: 1 })
  assert.equal(rtpAt([], 1), null)
})

test('the pull of a packet is its first hand-out, within a sample or so of its timestamp', () => {
  const sources = [
    [100, 47_040, 101, 101],
    [120, 48_001, 121, 121],
    [140, 48_961, 141, 141],
    [118, 48_001, 119, 119]
  ]
  assert.deepEqual(firstPull(sources, 48_000, (t) => t + 1), { at: 119, off: 1 })
  assert.equal(firstPull(sources, 49_500, (t) => t), null)
  // Read on the system clock: 2 ms after Chromium stamped it.
  assert.deepEqual(sourceClock([[1_797_000_000_000, 1, 50, 1_797_000_000_002]]), { clock: 'unix', lag: 2 })
  assert.deepEqual(sourceClock([[48, 1, 50, 1_797_000_000_002]]), { clock: 'page', lag: 2 })
})

test('a series is summed up by its first value, when it last reached the limit, and its rest', () => {
  const series = [
    { t: 0.5, v: 70 },
    { t: 5, v: -35 },
    { t: 12, v: 31 },
    { t: 15, v: 20 },
    { t: 21, v: 12 },
    { t: 25, v: -18 },
    { t: 30, v: 10 },
    { t: 31, v: NaN }
  ]
  assert.deepEqual(summarise(series, { limit: 30, restFrom: 20 }), {
    n: 7,
    first: { t: 0.5, v: 70 },
    lastAtOrOverLimit: 12,
    restMedian: 10,
    restN: 3,
    restWorst: { t: 25, v: -18 },
    worst: { t: 0.5, v: 70 }
  })
  assert.deepEqual(summarise([]), { n: 0 })
  assert.equal(median([3, 1, 2, NaN, null]), 2)
})

test('buffers, concealment and loss between two stats samples', () => {
  const a = { video: { jitterBufferDelay: 1, jitterBufferTargetDelay: 2, jitterBufferMinimumDelay: 0.5, jitterBufferEmittedCount: 100, packetsReceived: 1000, packetsLost: 0, framesDecoded: 100, framesDropped: 0, freezeCount: 0 }, audio: { jitterBufferDelay: 10_000, jitterBufferTargetDelay: 10_000, jitterBufferMinimumDelay: 5000, jitterBufferEmittedCount: 240_000, packetsReceived: 250, packetsLost: 0, totalSamplesReceived: 240_000, concealedSamples: 0, concealmentEvents: 0 }, playout: [{ totalPlayoutDelay: 30, totalSamplesCount: 1000 }] }
  const b = { video: { jitterBufferDelay: 4, jitterBufferTargetDelay: 6, jitterBufferMinimumDelay: 1.5, jitterBufferEmittedCount: 160, packetsReceived: 1500, packetsLost: 0, framesDecoded: 160, framesDropped: 1, freezeCount: 0 }, audio: { jitterBufferDelay: 29_200, jitterBufferTargetDelay: 29_200, jitterBufferMinimumDelay: 14_600, jitterBufferEmittedCount: 720_000, packetsReceived: 735, packetsLost: 15, totalSamplesReceived: 720_000, concealedSamples: 9600, concealmentEvents: 10 }, playout: [{ totalPlayoutDelay: 60, totalSamplesCount: 2000 }] }
  const video = bufferBetween(a, b, 'video')
  assert.equal(video.delayMs, 50)
  assert.ok(Math.abs(video.targetMs - 66.667) < 0.01)
  assert.equal(video.framesDropped, 1)
  const audio = bufferBetween(a, b, 'audio')
  assert.ok(Math.abs(audio.delayMs - 40) < 1e-9 && Math.abs(audio.minimumMs - 20) < 1e-9, JSON.stringify(audio))
  assert.equal(audio.concealedRate, 0.02)
  assert.equal(audio.lossRate, 0.03)
  assert.equal(audio.secondsPlayed, 10)
  assert.equal(playoutDelayBetween(a, b), 30)
  assert.equal(bufferBetween(a, { video: null }, 'video'), null)
  // Chromium's skew: the picture's estimate less the sound's.
  assert.equal(chromiumSkew({ video: { estimatedPlayoutTimestamp: 1000 }, audio: { estimatedPlayoutTimestamp: 988 } }), 12)
  assert.equal(chromiumSkew({ video: {}, audio: { estimatedPlayoutTimestamp: 988 } }), null)
})

test('a whole run: each second\'s flash and pulse, the skews and each stream\'s delay', () => {
  // The epoch at page time 1000; the picture shown 40 ms after capture, the sound handed out at
  // 70 ms and played through WebAudio at 120 ms; the element's output reports 30 ms.
  const epochUnix = ORIGIN + 1000
  const clock = [[ORIGIN, 500, Math.floor(ORIGIN + 500), 500]]
  const frames = []
  let n = 0
  for (let i = 0; i < 30 * 60; i++) {
    const t = 1000 + (i * 1000) / 60
    const sinceSecond = (t - 1000) % 1000
    const capturedLit = sinceSecond < 50
    frames.push(frame(t + 40, ++n, capturedLit ? 235 : 16))
  }
  const outputTimes = []
  for (let s = 0; s < 32; s += 0.1) outputTimes.push([s, 1000 + s * 1000, s + 0.04, 1000 + s * 1000 + 40, 0.01, 0.03])
  const onsets = []
  for (let k = 1; k < 30; k++) onsets.push([Math.round((k + 0.12) * 48_000), Math.round((k + 0.17) * 48_000), 0.5])
  const reports = [{ ntpUnixMs: epochUnix, rtpTs: 1_000_000 }]
  const sources = []
  for (let k = 0; k < 30 * 50; k++) {
    const pulledUnix = epochUnix + k * 20 + 70
    sources.push([pulledUnix, (1_000_000 + k * 960) >>> 0, pulledUnix - ORIGIN + 2, pulledUnix + 2])
  }
  const stats = []
  for (let i = 0; i <= 120; i++) {
    const at = 1000 + i * 250
    const done = i * 250
    stats.push({
      at,
      unixMs: ORIGIN + at,
      video: { estimatedPlayoutTimestamp: NTP_UNIX_OFFSET_MS + ORIGIN + at - 40, jitterBufferDelay: done * 0.06 * 0.02, jitterBufferEmittedCount: done * 0.06, packetsReceived: i * 100, packetsLost: 0 },
      audio: { estimatedPlayoutTimestamp: NTP_UNIX_OFFSET_MS + ORIGIN + at - 100, jitterBufferDelay: done * 48 * 0.04, jitterBufferEmittedCount: done * 48, packetsReceived: i * 12.5, packetsLost: 0, totalSamplesReceived: done * 48, concealedSamples: 0 },
      playout: [{ totalPlayoutDelay: done * 48 * 0.03, totalSamplesCount: done * 48 }]
    })
  }
  const a = analyse({ epochUnixMs: epochUnix, clock, frames, onsets, outputTimes, sources, stats, reports, sampleRate: 48_000, playout: 'webaudio', restFrom: 20 })
  // Second 0 shows lit from the first picture: no unlit one before it, so no onset.
  assert.equal(a.flashes, 29)
  assert.equal(a.pulsesHeard, 29)
  assert.ok(Math.abs(a.videoDelay.restMedian - 40) <= 0.1, JSON.stringify(a.videoDelay))
  assert.ok(Math.abs(a.audioDelayPulled.restMedian - 70) <= 0.1, JSON.stringify(a.audioDelayPulled))
  assert.ok(Math.abs(a.audioDelayWebaudio.restMedian - 120) <= 0.1, JSON.stringify(a.audioDelayWebaudio))
  // Heard through WebAudio: 80 ms behind the picture; through the element 66.5 ms (handed out at
  // 70, the codec's 6.5 ms into the packet, the output's 30 ms, less the picture's 40).
  assert.ok(Math.abs(a.skew.restMedian - 80) <= 0.1, JSON.stringify(a.skew))
  assert.ok(Math.abs(a.skewPulled.restMedian - 30) <= 0.1)
  assert.equal(a.playoutDelayMs, 30)
  // Chromium's own view: 60 ms, and its idea of each stream's delay.
  assert.equal(a.chromium.restMedian, 60)
  assert.equal(a.chromiumVideoEstimate.restMedian, 40)
  assert.equal(a.chromiumAudioEstimate.restMedian, 100)
  assert.ok(Math.abs(a.rest.audio.delayMs - 40) < 1e-6 && Math.abs(a.rest.video.delayMs - 20) < 1e-6, JSON.stringify(a.rest))
  const element = analyse({ epochUnixMs: epochUnix, clock, frames, onsets, outputTimes, sources, stats, reports, sampleRate: 48_000, playout: 'element', restFrom: 20 })
  assert.ok(Math.abs(element.skew.restMedian - 66.5) <= 0.1, JSON.stringify(element.skew))
  assert.equal(a.skewElement.restMedian, 66.5)
  assert.equal(a.audioDelayElement.restMedian, 106.5)
})
