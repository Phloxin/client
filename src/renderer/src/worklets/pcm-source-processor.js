// AudioWorkletProcessor that turns PCM frames pushed over a MessagePort into
// a live audio output. The capture pipeline transfers the Electron-side
// MessagePort directly into this worklet, so 10ms frames (interleaved f32le
// stereo @ 48kHz ArrayBuffers) arrive on the audio rendering thread without
// bouncing through the page's main thread.
//
// Buffering policy:
//   - jitter buffer: playback holds silence until PREBUFFER_MS of audio arrived
//   - underrun: emit silence, re-arm the prebuffer, count it
//   - high water: more than HIGH_WATER_MS buffered (a burst of frames at once,
//     or a capture clock running faster than this one) drops the oldest audio
//     back to TARGET_MS, faded over CROSSFADE_MS so the cut does not click, and
//     counts it. Without it the delay a burst adds would stay for the whole share
//   - overrun: drop oldest samples, count it
// Counters are reported to the node every STATS_INTERVAL_MS for diagnostics.

const CHANNELS = 2
const RING_SECONDS = 0.5
const PREBUFFER_MS = 25
const HIGH_WATER_MS = 55
const TARGET_MS = 25
const CROSSFADE_MS = 2
const STATS_INTERVAL_MS = 5000

// Drops the oldest audio of a ring so that `target` of its `buffered` frames
// stay, and returns the new read position. The first `fade` frames kept are
// faded in from the frames that would have played next, so the cut does not
// click. `ring` is one Float32Array per channel. Nothing happens unless more
// than `target` frames are buffered.
export function trimOldest(ring, readPos, buffered, target, fade) {
  const drop = buffered - target
  if (drop <= 0) return readPos
  const size = ring[0].length
  const next = (readPos + drop) % size
  // The frames faded out are the oldest ones, which are dropped, so the fade
  // never reads a frame it has already written.
  const frames = Math.min(fade, target, drop)
  for (const channel of ring) {
    for (let i = 0; i < frames; i++) {
      const gain = (i + 1) / (frames + 1)
      const at = (next + i) % size
      channel[at] = channel[(readPos + i) % size] * (1 - gain) + channel[at] * gain
    }
  }
  return next
}

class PcmSourceProcessor extends AudioWorkletProcessor {
  constructor() {
    super()
    this.ringFrames = Math.floor(sampleRate * RING_SECONDS)
    this.ring = [new Float32Array(this.ringFrames), new Float32Array(this.ringFrames)]
    this.readPos = 0
    this.writePos = 0
    this.buffered = 0
    this.prebufferFrames = Math.floor((sampleRate * PREBUFFER_MS) / 1000)
    this.highWaterFrames = Math.floor((sampleRate * HIGH_WATER_MS) / 1000)
    this.targetFrames = Math.floor((sampleRate * TARGET_MS) / 1000)
    this.fadeFrames = Math.floor((sampleRate * CROSSFADE_MS) / 1000)
    this.priming = true
    this.underruns = 0
    this.overruns = 0
    this.trims = 0
    this.lastStats = 0
    this.ended = false
    this.receivedFirstFrame = false

    this.port.onmessage = (e) => {
      const msg = e.data
      if (msg instanceof ArrayBuffer) {
        this.push(new Float32Array(msg))
      } else if (msg?.type === 'pcm-port') {
        this.pcmPort = msg.port
        this.pcmPort.onmessage = (ev) => {
          if (ev.data instanceof ArrayBuffer) this.push(new Float32Array(ev.data))
        }
      } else if (msg?.type === 'end') {
        this.ended = true
        if (this.pcmPort) this.pcmPort.close()
      }
    }
  }

  push(interleaved) {
    const frames = Math.floor(interleaved.length / CHANNELS)
    if (frames > 0 && !this.receivedFirstFrame) {
      this.receivedFirstFrame = true
      this.port.postMessage({ type: 'ready' })
    }
    // Overrun: make room by dropping the oldest audio
    const excess = this.buffered + frames - this.ringFrames
    if (excess > 0) {
      this.readPos = (this.readPos + excess) % this.ringFrames
      this.buffered -= excess
      this.overruns++
    }
    let w = this.writePos
    for (let i = 0; i < frames; i++) {
      this.ring[0][w] = interleaved[i * CHANNELS]
      this.ring[1][w] = interleaved[i * CHANNELS + 1]
      w = (w + 1) % this.ringFrames
    }
    this.writePos = w
    this.buffered += frames
    if (this.buffered > this.highWaterFrames) {
      this.readPos = trimOldest(
        this.ring,
        this.readPos,
        this.buffered,
        this.targetFrames,
        this.fadeFrames
      )
      this.buffered = this.targetFrames
      this.trims++
    }
  }

  process(_inputs, outputs) {
    if (this.ended) return false

    const out = outputs[0]
    const frames = out[0].length
    const left = out[0]
    const right = out.length > 1 ? out[1] : out[0]

    if (this.priming) {
      if (this.buffered >= this.prebufferFrames) this.priming = false
    } else if (this.buffered < frames) {
      this.underruns++
      this.priming = true
    }

    if (this.priming) {
      left.fill(0)
      if (right !== left) right.fill(0)
    } else {
      let r = this.readPos
      for (let i = 0; i < frames; i++) {
        left[i] = this.ring[0][r]
        right[i] = this.ring[1][r]
        r = (r + 1) % this.ringFrames
      }
      this.readPos = r
      this.buffered -= frames
    }

    const now = currentTime * 1000
    if (now - this.lastStats >= STATS_INTERVAL_MS) {
      this.lastStats = now
      this.port.postMessage({
        type: 'stats',
        underruns: this.underruns,
        overruns: this.overruns,
        trims: this.trims,
        bufferedMs: Math.round((this.buffered / sampleRate) * 1000)
      })
    }
    return true
  }
}

registerProcessor('pcm-source', PcmSourceProcessor)
