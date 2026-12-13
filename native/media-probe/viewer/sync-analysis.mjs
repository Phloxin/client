// What the sync rig's records say: when each flash was shown and each pulse played, how far apart
// they were, what Chromium thought, how much each jitter buffer held, and how late each stream was.
// Pure functions over the records sync.mjs collects, so they are tested without a run
// (sync-analysis.test.mjs).
//
// Clocks. The sidecar's epoch is on the system clock (ms since 1970). The page's times are on its
// performance clock; `pageClock` puts system-clock times on it from Date.now() against
// performance.timeOrigin + performance.now(), sampled through the run. The flash of second k and
// the pulse of second k were both captured at epoch + 1000 k exactly.

export const NTP_UNIX_OFFSET_MS = 2_208_988_800_000
// libopus' look-ahead at 48 kHz for the application "audio" (OPUS_GET_LOOKAHEAD: 312 samples): a
// decoded packet's samples are its input's from this long before.
export const OPUS_LOOKAHEAD_MS = 6.5
const LIT = 128

/** The median of `values` (finite ones only), or null. */
export function median(values) {
  const v = values.filter(Number.isFinite).sort((a, b) => a - b)
  if (!v.length) return null
  const m = v.length >> 1
  return v.length % 2 ? v[m] : (v[m - 1] + v[m]) / 2
}

/**
 * The page's clock against the system clock, from `[timeOrigin, before, Date.now(), after]`
 * samples: `toPage(unixMs)` gives the performance time of a system-clock time. Date.now() counts
 * whole milliseconds, so each sample is late by 0 to 1 ms (0.5 on average, taken off).
 */
export function pageClock(samples) {
  const offsets = samples.map(([origin, before, wall, after]) => origin + (before + after) / 2 - wall)
  const offset = median(offsets) - 0.5
  const spread = offsets.length ? Math.max(...offsets) - Math.min(...offsets) : null
  const origin = samples[0]?.[0] ?? 0
  return {
    offset,
    spread,
    samples: offsets.length,
    toPage: (unixMs) => unixMs - origin + offset,
    toUnix: (pageMs) => pageMs + origin - offset
  }
}

/**
 * Flash onsets from frame records: the first lit frame after an unlit one, with the second it
 * belongs to. `frames` rows: [expectedDisplayTime, presentationTime, now, mediaTime,
 * presentedFrames, captureTime, receiveTime, rtpTimestamp, luma, ...].
 */
export function flashOnsets(frames, epochPage) {
  const out = []
  let previous = null
  for (const f of frames) {
    const lit = f[8] != null && f[8] >= LIT
    if (lit && previous && !(previous[8] >= LIT)) {
      const display = f[0]
      const second = Math.floor((display - epochPage) / 1000)
      out.push({
        second,
        display,
        presentation: f[1],
        luma: f[8],
        // A picture the compositor skipped between this and the last unlit one shows as a gap.
        presentedGap: f[4] - previous[4],
        rtpTimestamp: f[7],
        captureTime: f[5],
        receiveTime: f[6]
      })
    }
    previous = f
  }
  return out
}

/** The performance time of AudioContext time `seconds`, from the getOutputTimestamp samples. */
export function contextToPage(outputTimes, seconds) {
  let best = null
  for (const s of outputTimes) {
    if (!(s[1] > 0)) continue
    if (!best || Math.abs(s[0] - seconds) < Math.abs(best[0] - seconds)) best = s
  }
  return best ? best[1] + (seconds - best[0]) * 1000 : null
}

/** Pulse onsets as the WebAudio graph plays them: performance time and second. */
export function pulseOnsets(onsets, outputTimes, sampleRate, epochPage) {
  return onsets
    .map(([onset, end, peak]) => {
      const played = contextToPage(outputTimes, onset / sampleRate)
      return played == null ? null : { second: Math.floor((played - epochPage) / 1000), played, lengthMs: ((end - onset) / sampleRate) * 1000, peak }
    })
    .filter(Boolean)
}

/**
 * The RTP timestamp of the sound's sample captured at `unixMs`, from the sender reports of the
 * sound (`{ntpUnixMs, rtpTs}`): each report is the sender's own mapping of its capture clock to
 * RTP time. Returned with the spread over the reports in samples.
 */
export function rtpAt(reports, unixMs, rate = 48) {
  const values = reports.map((r) => (r.rtpTs + Math.round((unixMs - r.ntpUnixMs) * rate)) >>> 0)
  if (!values.length) return null
  const base = values[0]
  // Spread around the first, unwrapped.
  const diffs = values.map((v) => ((v - base + 2 ** 31) >>> 0) - 2 ** 31)
  return { rtp: (base + Math.round(median(diffs))) >>> 0, spread: Math.max(...diffs) - Math.min(...diffs) }
}

/**
 * Which clock the synchronization sources' `timestamp` is on, from `[timestamp, rtp, pageNow,
 * dateNow]` rows: 'page' or 'unix', by which it is closer to when it was read.
 */
export function sourceClock(sources) {
  const page = median(sources.map((s) => s[2] - s[0]))
  const unix = median(sources.map((s) => s[3] - s[0]))
  if (page == null) return null
  return Math.abs(page) <= Math.abs(unix) ? { clock: 'page', lag: page } : { clock: 'unix', lag: unix }
}

/**
 * When NetEq first handed out samples of the packet whose RTP timestamp is within `tolerance`
 * samples of `rtp` (the sender reports put a time within a sample or so of the packet's own
 * timestamp), page time, with how far off the packet's timestamp was.
 */
export function firstPull(sources, rtp, toPageFromSource, tolerance = 48) {
  let first = null
  let off = null
  for (const s of sources) {
    const d = ((s[1] - rtp + 2 ** 31) >>> 0) - 2 ** 31
    if (Math.abs(d) <= tolerance && (first == null || s[0] < first)) {
      first = s[0]
      off = d
    }
  }
  return first == null ? null : { at: toPageFromSource(first), off }
}

/** A series of `{t, v}`: the first value, the last time |v| was at or over `limit`, the value at
 * rest (median from `restFrom` on), the worst at rest and the worst of all (by magnitude, sign
 * kept). */
export function summarise(series, { limit = 30, restFrom = 20 } = {}) {
  const valid = series.filter((p) => Number.isFinite(p.v))
  if (!valid.length) return { n: 0 }
  const worst = (list) => list.reduce((w, p) => (w == null || Math.abs(p.v) > Math.abs(w.v) ? p : w), null)
  const rest = valid.filter((p) => p.t >= restFrom)
  const over = valid.filter((p) => Math.abs(p.v) >= limit)
  const r = (x) => (x == null ? null : Math.round(x * 10) / 10)
  return {
    n: valid.length,
    first: { t: r(valid[0].t), v: r(valid[0].v) },
    lastAtOrOverLimit: over.length ? r(over[over.length - 1].t) : null,
    restMedian: r(median(rest.map((p) => p.v))),
    restN: rest.length,
    restWorst: rest.length ? { t: r(worst(rest).t), v: r(worst(rest).v) } : null,
    worst: { t: r(worst(valid).t), v: r(worst(valid).v) }
  }
}

/** The difference of a counter between two stats samples. */
const delta = (a, b, field) => (b?.[field] ?? 0) - (a?.[field] ?? 0)

/**
 * Jitter buffer figures of one kind ('video' | 'audio') between stats samples `a` and `b`:
 * delay, target and minimum per emitted sample or frame (ms), concealment and loss.
 */
export function bufferBetween(a, b, kind) {
  const x = a?.[kind]
  const y = b?.[kind]
  if (!x || !y) return null
  const emitted = delta(x, y, 'jitterBufferEmittedCount')
  const per = (field) => (emitted > 0 ? (delta(x, y, field) / emitted) * 1000 : null)
  const received = delta(x, y, 'packetsReceived')
  const lost = delta(x, y, 'packetsLost')
  const out = {
    delayMs: per('jitterBufferDelay'),
    targetMs: per('jitterBufferTargetDelay'),
    minimumMs: per('jitterBufferMinimumDelay'),
    packetsReceived: received,
    packetsLost: lost,
    lossRate: received + lost > 0 ? lost / (received + lost) : null
  }
  if (kind === 'audio') {
    const samples = delta(x, y, 'totalSamplesReceived')
    out.concealedSamples = delta(x, y, 'concealedSamples')
    out.concealedRate = samples > 0 ? out.concealedSamples / samples : null
    out.concealmentEvents = delta(x, y, 'concealmentEvents')
    out.samplesReceived = samples
    out.secondsPlayed = samples / 48000
    out.inserted = delta(x, y, 'insertedSamplesForDeceleration')
    out.removed = delta(x, y, 'removedSamplesForAcceleration')
  } else {
    out.framesDecoded = delta(x, y, 'framesDecoded')
    out.framesDropped = delta(x, y, 'framesDropped')
    out.freezes = delta(x, y, 'freezeCount')
  }
  return out
}

/** The playout delay the sound's output reports (media-playout), ms, between two samples. */
export function playoutDelayBetween(a, b) {
  const x = a?.playout?.[0]
  const y = b?.playout?.[0]
  if (!x || !y) return null
  const samples = delta(x, y, 'totalSamplesCount')
  return samples > 0 ? (delta(x, y, 'totalPlayoutDelay') / samples) * 1000 : null
}

/** Chromium's own view of the skew: the picture's estimatedPlayoutTimestamp less the sound's,
 * from one getStats() (positive: the sound plays behind the picture). */
export function chromiumSkew(sample) {
  const v = sample?.video?.estimatedPlayoutTimestamp
  const a = sample?.audio?.estimatedPlayoutTimestamp
  return Number.isFinite(v) && Number.isFinite(a) ? v - a : null
}

/**
 * Everything one run's records say. `run`: { epochUnixMs, clock, frames, onsets, outputTimes,
 * sources, stats, reports (sound's sender reports), sampleRate, playout, restFrom, events }.
 */
export function analyse(run) {
  const clock = pageClock(run.clock)
  const epochPage = clock.toPage(run.epochUnixMs)
  const captured = (second) => epochPage + second * 1000
  const flashes = flashOnsets(run.frames, epochPage)
  const pulses = pulseOnsets(run.onsets, run.outputTimes, run.sampleRate, epochPage)
  const srcClock = sourceClock(run.sources)
  const sourceToPage = srcClock?.clock === 'unix' ? (t) => clock.toPage(t) : (t) => t

  // When both play: the first picture shown and the first sound handed out.
  const firstFrame = run.frames.length ? run.frames[0][0] : null
  const firstSound = run.sources.length ? sourceToPage(run.sources[0][0]) : null
  const t0 = firstFrame != null && firstSound != null ? Math.max(firstFrame, firstSound) : null
  const since = (page) => (t0 == null ? null : (page - t0) / 1000)

  // The element's output delay, over the run and per second.
  const playoutAll = playoutDelayBetween(run.stats[0], run.stats[run.stats.length - 1])
  const codecDelay = run.codecDelayMs ?? OPUS_LOOKAHEAD_MS

  const seconds = new Map()
  const entry = (k) => {
    if (!seconds.has(k)) seconds.set(k, { second: k, captured: captured(k) })
    return seconds.get(k)
  }
  for (const f of flashes) Object.assign(entry(f.second), { display: f.display, presentedGap: f.presentedGap, luma: f.luma })
  for (const p of pulses) Object.assign(entry(p.second), { webaudio: p.played, pulseLengthMs: p.lengthMs })
  const anchors = []
  const snaps = []
  for (const s of seconds.values()) {
    const at = rtpAt(run.reports, run.epochUnixMs + s.second * 1000)
    if (!at) continue
    anchors.push(at.spread)
    const pulled = firstPull(run.sources, at.rtp, sourceToPage)
    if (pulled != null) {
      s.pulled = pulled.at
      snaps.push(pulled.off)
    }
  }
  const rows = [...seconds.values()].sort((a, b) => a.second - b.second).filter((s) => s.display != null || s.webaudio != null || s.pulled != null)
  for (const s of rows) {
    s.t = s.display != null ? since(s.display) : since(s.webaudio ?? s.pulled)
    // The element plays the pulse the codec's look-ahead into the packet that holds it, its output
    // delay after that.
    s.elementHeard = s.pulled != null && playoutAll != null ? s.pulled + codecDelay + playoutAll : null
    s.heard = run.playout === 'webaudio' ? s.webaudio : s.elementHeard
    const minus = (a, b) => (a != null && b != null ? a - b : null)
    s.skew = minus(s.heard, s.display)
    s.skewPulled = minus(s.pulled, s.display)
    s.skewWebaudio = minus(s.webaudio, s.display)
    s.skewElement = minus(s.elementHeard, s.display)
    s.audioDelayElement = minus(s.elementHeard, s.captured)
    s.videoDelay = minus(s.display, s.captured)
    s.audioDelayPulled = minus(s.pulled, s.captured)
    s.audioDelayHeard = minus(s.heard, s.captured)
    s.audioDelayWebaudio = minus(s.webaudio, s.captured)
    s.webaudioAfterPull = minus(s.webaudio, s.pulled)
  }

  // Chromium's view and the buffers, sample by sample.
  const chromium = run.stats
    .map((sample) => ({
      t: since(sample.at),
      v: chromiumSkew(sample),
      videoEstimateMs: sample.video?.estimatedPlayoutTimestamp != null ? sample.unixMs - (sample.video.estimatedPlayoutTimestamp - NTP_UNIX_OFFSET_MS) : null,
      audioEstimateMs: sample.audio?.estimatedPlayoutTimestamp != null ? sample.unixMs - (sample.audio.estimatedPlayoutTimestamp - NTP_UNIX_OFFSET_MS) : null
    }))
    .filter((p) => p.t != null)
  // One window a second.
  const windows = []
  for (let i = 4; i < run.stats.length; i += 4) {
    const a = run.stats[i - 4]
    const b = run.stats[i]
    windows.push({ t: since(b.at), video: bufferBetween(a, b, 'video'), audio: bufferBetween(a, b, 'audio'), playoutMs: playoutDelayBetween(a, b) })
  }
  const restFrom = run.restFrom ?? 20
  const restStart = run.stats.find((s) => since(s.at) >= restFrom)
  const last = run.stats[run.stats.length - 1]
  const first = run.stats.find((s) => s.video && s.audio)
  const lim = { limit: 30, restFrom }
  const pick = (key) => rows.map((s) => ({ t: s.t, v: s[key] }))
  const rounded = (x) => (x == null ? null : Math.round(x * 10) / 10)

  // Stretches of the run (a long run's drift): medians of the per-second figures and the buffers
  // between the stats samples at their ends.
  const segments = []
  if (run.segmentSeconds && t0 != null) {
    const end = since(last.at)
    for (let from = 0; from < end; from += run.segmentSeconds) {
      const to = Math.min(from + run.segmentSeconds, end)
      const inside = rows.filter((s) => s.t >= from && s.t < to)
      const a = run.stats.find((s) => since(s.at) >= from)
      const b = [...run.stats].reverse().find((s) => since(s.at) <= to)
      const med = (key) => rounded(median(inside.map((s) => s[key])))
      segments.push({
        from: rounded(from),
        to: rounded(to),
        skew: med('skew'),
        chromium: rounded(median(chromium.filter((p) => p.t >= from && p.t < to).map((p) => p.v))),
        videoDelay: med('videoDelay'),
        audioDelayHeard: med('audioDelayHeard'),
        audioDelayPulled: med('audioDelayPulled'),
        video: bufferBetween(a, b, 'video'),
        audio: bufferBetween(a, b, 'audio')
      })
    }
  }

  // Around an event (a codec change): the buffers from `before` s ahead of it to `after` s past,
  // and the skew from then on.
  const around = (run.marks ?? []).map((mark) => {
    const at = since(clock.toPage(mark.unixMs))
    const a = [...run.stats].reverse().find((s) => since(s.at) <= at - (mark.before ?? 2))
    const b = run.stats.find((s) => since(s.at) >= at + (mark.after ?? 5))
    const after = (key) => summarise(rows.filter((s) => s.t >= at).map((s) => ({ t: s.t - at, v: s[key] })), { limit: 30, restFrom: mark.restAfter ?? 15 })
    return {
      name: mark.name,
      t: rounded(at),
      window: a && b ? { from: rounded(since(a.at)), to: rounded(since(b.at)), video: bufferBetween(a, b, 'video'), audio: bufferBetween(a, b, 'audio') } : null,
      skewAfter: after('skew'),
      chromiumAfter: summarise(chromium.filter((p) => p.t >= at).map((p) => ({ t: p.t - at, v: p.v })), { limit: 30, restFrom: mark.restAfter ?? 15 })
    }
  })

  return {
    segments,
    around,
    clock: { offsetMs: rounded(clock.offset), spreadMs: rounded(clock.spread), samples: clock.samples, sourceClock: srcClock, senderReportSpreadSamples: anchors.length ? Math.max(...anchors) : null, pulseRtpOffSamples: snaps.length ? [Math.min(...snaps), Math.max(...snaps)] : null },
    t0Page: t0,
    firstFrame,
    firstSound,
    flashes: flashes.length,
    pulsesHeard: pulses.length,
    pulsesPulled: rows.filter((s) => s.pulled != null).length,
    playoutDelayMs: rounded(playoutAll),
    skew: summarise(pick('skew'), lim),
    skewPulled: summarise(pick('skewPulled'), lim),
    skewWebaudio: summarise(pick('skewWebaudio'), lim),
    skewElement: summarise(pick('skewElement'), lim),
    audioDelayElement: summarise(pick('audioDelayElement'), lim),
    codecDelayMs: codecDelay,
    chromium: summarise(chromium.map((p) => ({ t: p.t, v: p.v })), lim),
    videoDelay: summarise(pick('videoDelay'), lim),
    audioDelayHeard: summarise(pick('audioDelayHeard'), lim),
    audioDelayPulled: summarise(pick('audioDelayPulled'), lim),
    audioDelayWebaudio: summarise(pick('audioDelayWebaudio'), lim),
    webaudioAfterPull: summarise(pick('webaudioAfterPull'), lim),
    chromiumVideoEstimate: summarise(chromium.map((p) => ({ t: p.t, v: p.videoEstimateMs })), lim),
    chromiumAudioEstimate: summarise(chromium.map((p) => ({ t: p.t, v: p.audioEstimateMs })), lim),
    rest: restStart && last ? { from: rounded(since(restStart.at)), to: rounded(since(last.at)), video: bufferBetween(restStart, last, 'video'), audio: bufferBetween(restStart, last, 'audio'), playoutMs: rounded(playoutDelayBetween(restStart, last)) } : null,
    whole: first && last ? { video: bufferBetween(first, last, 'video'), audio: bufferBetween(first, last, 'audio') } : null,
    seconds: rows,
    chromiumSeries: chromium,
    windows
  }
}
