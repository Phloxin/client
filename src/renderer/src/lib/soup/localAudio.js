import { loadRnnoise, RnnoiseWorkletNode } from '@sapphi-red/web-noise-suppressor'
import rnnoiseWasmPath from '@sapphi-red/web-noise-suppressor/rnnoise.wasm?url'
import rnnoiseSimdWasmPath from '@sapphi-red/web-noise-suppressor/rnnoise_simd.wasm?url'
import rnnoiseWorkletPath from '@sapphi-red/web-noise-suppressor/rnnoiseWorklet.js?url'
import { createVoiceInput } from '../voiceAudio'
import { micConstraints } from '../micAudioProfile'
import { buildMicGraph as buildMicGraphWith } from '../micGraph'
import { createSerialQueue } from '../serialQueue'
import {
  createLevelGateController,
  createSoundActivity,
  createSpeakingActivity,
  DEFAULT_VOLUME_GATE_THRESHOLD
} from '../levelActivity'
import { createRnnoiseNodePool } from './rnnoiseNodePool'

// Where the mic is measured (see micGraph.js): the gate and the settings bar
// read a graph's `level` point, and the ring, "talking" (muted warning,
// auto-idle) and Test Mic its `output` point. The one exception is a publish
// whose chain failed to build: createSpeakingDetector then reads the raw
// capture, which is what is sent.

// The RNNoise WASM binary is fetched once and reused across AudioContexts.
let rnnoiseBinaryPromise = null

// ─── Shared 25 Hz audio ticker ────────────────────────────────────
// The live mic chain (gate and decisions) and the fallback speaking detector all
// need the same hidden-window-safe cadence. One timer avoids an independent
// wakeup for every stream while keeping analyser reads exactly where they were.
const AUDIO_TICK_INTERVAL_MS = 40
const audioTickerCallbacks = new Set()
let audioTickerTimer = null

function invokeAudioTickerCallback(callback) {
  try {
    callback()
  } catch (err) {
    // One broken analyser/gate must not stop the other participants' indicators.
    console.error('[Soup] 40ms audio ticker callback failed:', err)
  }
}

function stopAudioTicker() {
  if (audioTickerTimer !== null) {
    clearInterval(audioTickerTimer)
    audioTickerTimer = null
  }
}

function runAudioTicker() {
  // Set iteration is spec-safe under concurrent deletion: a callback removed
  // earlier in this same tick (by itself or another callback) is skipped.
  for (const callback of audioTickerCallbacks) {
    invokeAudioTickerCallback(callback)
  }
  if (audioTickerCallbacks.size === 0) stopAudioTicker()
}

// Registering runs once immediately, preserving the old detector/gate startup
// behavior. The returned function is idempotent and stops the shared timer when
// the last callback leaves.
function registerAudioTickerCallback(callback) {
  audioTickerCallbacks.add(callback)
  if (audioTickerTimer === null) {
    audioTickerTimer = setInterval(runAudioTicker, AUDIO_TICK_INTERVAL_MS)
  }
  invokeAudioTickerCallback(callback)

  return () => {
    audioTickerCallbacks.delete(callback)
    if (audioTickerCallbacks.size === 0) stopAudioTicker()
  }
}

// Fetch (once) the RNNoise WASM binary. The SIMD build is used automatically
// where the platform supports it. The binary is reused across AudioContexts.
function getRnnoiseBinary() {
  if (!rnnoiseBinaryPromise) {
    rnnoiseBinaryPromise = loadRnnoise({
      url: rnnoiseWasmPath,
      simdUrl: rnnoiseSimdWasmPath
    }).catch((err) => {
      // Don't cache a failed load - allow a later retry.
      rnnoiseBinaryPromise = null
      throw err
    })
  }
  return rnnoiseBinaryPromise
}

// Shared AudioContext for the local mic chain. Reused across publishes so the
// RNNoise worklet module is fetched/compiled once, not on every publish or
// settings Apply (which used to rebuild the context and re-addModule each
// time). Suspended on media reset rather than closed, so the compiled module
// and the pooled RNNoise nodes (micRnnoisePool) survive for the next publish.
// RNNoise is trained on 48 kHz audio, so the rate is pinned.
let micContext = null
// Set when the context reports that its output device failed (it renders to
// the default output even though nothing here is audible). Such a context
// goes silent and, as the playback context showed in the field, never resumes,
// so it is replaced instead.
let micContextLost = false
const micContextLostListeners = new Set()
// A resume that doesn't settle in this long is treated like a lost context. An
// unbounded await here would wedge every later publish behind it.
const MIC_CONTEXT_RESUME_TIMEOUT_MS = 2000
const rnnoiseWorkletLoads = new WeakMap()

function ensureRnnoiseWorklet(audioContext) {
  let load = rnnoiseWorkletLoads.get(audioContext)
  if (!load) {
    load = audioContext.audioWorklet.addModule(rnnoiseWorkletPath).catch((err) => {
      rnnoiseWorkletLoads.delete(audioContext)
      throw err
    })
    rnnoiseWorkletLoads.set(audioContext, load)
  }
  return load
}

async function createRnnoiseProcessor(audioContext) {
  const [binary] = await Promise.all([getRnnoiseBinary(), ensureRnnoiseWorklet(audioContext)])
  return new RnnoiseWorkletNode(audioContext, { maxChannels: 1, wasmBinary: binary })
}

// The mic chain's RNNoise nodes, reused across rebuilds in the same context. A
// node's destroy() never reaches its processor, so a retired node would keep its
// WASM instance until the context closes, and the renderer runs out of WASM
// memory after about 124 of them. A stopped chain hands its node back instead.
const micRnnoisePool = createRnnoiseNodePool(createRnnoiseProcessor)

const micGraphCollaborators = {
  createVoiceInput,
  createLevelReader: (audioContext) => createSpeechLevelReader(audioContext),
  acquireRnnoise: (audioContext) => micRnnoisePool.acquire(audioContext),
  releaseRnnoise: (audioContext, node) => micRnnoisePool.release(audioContext, node),
  createLevelGateController
}

// The only mic graph builder (micGraph.js), on the real nodes. Used by the live
// chain and by the settings meter out of a call, on its own context.
export function buildMicGraph(audioContext, stream, micSettings, options) {
  return buildMicGraphWith(micGraphCollaborators, audioContext, stream, micSettings, options)
}

// Fires when the live mic context failed, so the caller can move the chain
// onto a new one. Returns an unsubscribe.
export function onMicContextLost(listener) {
  micContextLostListeners.add(listener)
  return () => micContextLostListeners.delete(listener)
}

function createMicContext() {
  const context = new (window.AudioContext || window.webkitAudioContext)({ sampleRate: 48000 })
  micContextLost = false
  context.addEventListener?.('error', () => {
    if (context !== micContext || micContextLost) return
    console.warn(`[Soup] mic context error (state=${context.state}), replacing it`)
    micContextLost = true
    for (const listener of [...micContextLostListeners]) {
      try {
        listener()
      } catch (err) {
        console.error('[Soup] mic context lost listener failed:', err)
      }
    }
  })
  return context
}

function resumeWithin(context, timeoutMs) {
  let timer
  return Promise.race([
    context.resume().then(
      () => true,
      () => false
    ),
    new Promise((resolve) => {
      timer = setTimeout(() => resolve(false), timeoutMs)
    })
  ]).finally(() => clearTimeout(timer))
}

async function getMicContext() {
  if (micContext && micContext.state !== 'closed' && !micContextLost) {
    if (micContext.state !== 'suspended') return micContext
    if (await resumeWithin(micContext, MIC_CONTEXT_RESUME_TIMEOUT_MS)) return micContext
    console.warn('[Soup] mic context did not resume, replacing it')
  }
  // Its graphs are the failed chain, which is being rebuilt by this caller.
  micContext?.close().catch(() => {})
  const fresh = createMicContext()
  micContext = fresh
  // Best effort: a fresh context that can't start still mustn't block the
  // publish. Its graph runs once the context does.
  if (fresh.state === 'suspended') await resumeWithin(fresh, MIC_CONTEXT_RESUME_TIMEOUT_MS)
  return fresh
}

// ─── Build the local audio processing chain ──────────────────────
// The live chain: buildMicGraph on the shared mic context, the encoder's
// destination after the graph's output, and one 25 Hz tick that moves the gate
// and makes the two decisions at the output: "sound" (the ring: the mic is
// sending audible sound) and "talking" (the muted warning and auto-idle).
// Muting disables the destination's *track*, not the graph feeding it, so both
// keep deciding while muted. stop() emits nothing: local speaking state follows
// whichever chain soup has committed, and soup clears it when it releases one.
export async function buildAudioProcessor(stream, micSettings, hooks = {}) {
  // Seed the live threshold from the settings this chain is being built with, so
  // a rebuild and a live drag can't disagree about the current value.
  setVolumeGateThreshold(micSettings.volumeGateThreshold)

  const audioContext = await getMicContext()
  const graph = await buildMicGraph(audioContext, stream, micSettings, {
    threshold: micSettings.volumeGateThreshold
  })
  let destination = null
  let stopTicker = null

  const stop = () => {
    stopTicker?.()
    stopTicker = null
    graph.stop()
    try {
      destination?.disconnect()
    } catch {
      // Already detached.
    }
    // The shared context stays open (suspended on media reset) so the
    // compiled worklet module and the pooled RNNoise nodes are reused by the
    // next publish.
  }

  try {
    // Configured as createVoiceGraph does: Chromium's destination defaults to
    // stereo, so match the signal and the Opus profile explicitly.
    destination = audioContext.createMediaStreamDestination()
    destination.channelCount = graph.plan.stereo ? 2 : 1
    destination.channelCountMode = 'explicit'
    graph.output.connect(destination)
  } catch (err) {
    stop()
    throw err
  }
  if (graph.gated) {
    console.log('[Soup] Volume gate applied, threshold:', micSettings.volumeGateThreshold)
  }

  const sound = createSoundActivity()
  const talking = createSpeakingActivity()
  let reading = null
  let soundOn = false
  let talkingOn = false
  // 25Hz via the shared ticker, not rAF: level detection needs far less than
  // display rate, and rAF is throttled/paused when the window is hidden — which
  // would stall the gate and stick outgoing audio gated/ungated while minimized.
  // The threshold is read per tick from module state rather than captured, so
  // it can move without a rebuild (setVolumeGateThreshold).
  stopTicker = registerAudioTickerCallback(() => {
    reading = graph.update(liveGateThreshold)
    const now = performance.now()
    const nextSound = sound.update(reading.output.wide.level, now)
    const nextTalking = talking.update(reading.output.level, reading.output.raw, now)
    if (nextSound !== soundOn) {
      soundOn = nextSound
      hooks.onSoundChange?.(nextSound)
    }
    if (nextTalking !== talkingOn) {
      talkingOn = nextTalking
      hooks.onTalkingChange?.(nextTalking)
    }
  })

  return {
    stream: destination.stream,
    stop,
    gated: graph.gated,
    context: audioContext,
    output: graph.output,
    sound: () => soundOn,
    talking: () => talkingOn,
    // What the settings meter shows while this chain is the committed one.
    meter: () => ({
      level: reading?.level ?? 0,
      gateOpen: reading?.gateOpen ?? graph.gateOpen(),
      gated: graph.gated,
      threshold: liveGateThreshold
    })
  }
}

// Release a raw getUserMedia capture, closing the OS mic handle. Safe on null.
// Only call once the capture no longer feeds a live processing graph.
export function stopRawStream(stream) {
  stream?.getTracks().forEach((track) => track.stop())
}

// Chromium binds its audio processing (AGC / noise suppression / echo
// cancellation) to the shared capture source for a device, not to the individual
// track. A getUserMedia on a device that is still open silently inherits the
// processing the source was created with, so the new constraints are dropped and
// the old settings persist until every handle closes (i.e. an app restart).
// applyConstraints() does not reconfigure these flags either.
//
// So: serialize every mic acquisition, release the previous capture first, and
// let the source actually tear down before asking for a new one. The constraints
// themselves live in micAudioProfile.js, where the republish classifier can read
// them without pulling in this module.

// track.stop() returns before Chromium has torn the capture source down; a short
// hop lets the release land so the next open is cold.
// ponytail: fixed delay, not a readback of source state — there is no API to
// observe it. If constraints still stick occasionally, raise this.
const MIC_SOURCE_RELEASE_MS = 50

const enqueueMicAcquire = createSerialQueue()

// Acquire a mic capture with `micSettings` applied for real. `previousStream` is
// the caller's own capture to release first — pass it rather than stopping it
// yourself, so the release and the re-open stay ordered.
export function acquireMicCapture(micSettings, previousStream) {
  return enqueueMicAcquire(async () => {
    stopRawStream(previousStream)
    await new Promise((resolve) => setTimeout(resolve, MIC_SOURCE_RELEASE_MS))
    return navigator.mediaDevices.getUserMedia({ audio: micConstraints(micSettings) })
  })
}

// ─── Shared speech level measurement ───────────────────────────────
// Analyze a speech-band sidechain without modifying the audible signal. Time-domain
// RMS is stable across different pitches and spectral shapes; averaging byte-mapped
// FFT bins was not. The level is mapped from -60..-5 dBFS to 0..100 so whispering,
// normal speech, and loud speech occupy distinct parts of the meter instead of
// clustering near its upper end. Smoothing uses real elapsed time, so meter (rAF)
// and detector/gate (25 Hz) respond alike.
// wide() is a second reading on the same scale that continues under 0, down to
// -100 dBFS, so the detector can see sound quieter than the meter's zero.
const SPEECH_LEVEL_FLOOR_DB = -60
const SPEECH_LEVEL_CEILING_DB = -5
const SPEECH_LEVEL_WIDE_FLOOR_DB = -100
const SPEECH_LEVEL_ATTACK_MS = 35
const SPEECH_LEVEL_RELEASE_MS = 180

const speechLevelOf = (db) =>
  ((db - SPEECH_LEVEL_FLOOR_DB) / (SPEECH_LEVEL_CEILING_DB - SPEECH_LEVEL_FLOOR_DB)) * 100

function createSpeechLevelReader(audioContext) {
  const highpass = audioContext.createBiquadFilter()
  highpass.type = 'highpass'
  highpass.frequency.value = 85
  highpass.Q.value = Math.SQRT1_2

  const lowpass = audioContext.createBiquadFilter()
  lowpass.type = 'lowpass'
  lowpass.frequency.value = 4000
  lowpass.Q.value = Math.SQRT1_2

  const analyser = audioContext.createAnalyser()
  analyser.fftSize = 1024
  highpass.connect(lowpass)
  lowpass.connect(analyser)

  const data = new Float32Array(analyser.fftSize)
  let smoothedLevel = 0
  let lastRawLevel = 0
  let wideSmoothedLevel = 0
  let wideRawLevel = 0
  let lastReadAt = null

  const read = () => {
    analyser.getFloatTimeDomainData(data)
    let sumSquares = 0
    for (let i = 0; i < data.length; i++) sumSquares += data[i] * data[i]

    const rms = Math.sqrt(sumSquares / data.length)
    const db = rms > 0 ? 20 * Math.log10(rms) : SPEECH_LEVEL_FLOOR_DB
    const rawLevel = Math.max(0, Math.min(100, speechLevelOf(db)))
    lastRawLevel = rawLevel
    // Digital silence reads as the wide floor.
    const wideDb = rms > 0 ? Math.max(db, SPEECH_LEVEL_WIDE_FLOOR_DB) : SPEECH_LEVEL_WIDE_FLOOR_DB
    wideRawLevel = Math.min(100, speechLevelOf(wideDb))

    const now = performance.now()
    if (lastReadAt == null) {
      smoothedLevel = rawLevel
      wideSmoothedLevel = wideRawLevel
    } else {
      const elapsedMs = Math.max(1, now - lastReadAt)
      const timeConstant =
        rawLevel > smoothedLevel ? SPEECH_LEVEL_ATTACK_MS : SPEECH_LEVEL_RELEASE_MS
      const alpha = 1 - Math.exp(-elapsedMs / timeConstant)
      smoothedLevel += (rawLevel - smoothedLevel) * alpha
      if (smoothedLevel < 0.05) smoothedLevel = 0
      const wideTimeConstant =
        wideRawLevel > wideSmoothedLevel ? SPEECH_LEVEL_ATTACK_MS : SPEECH_LEVEL_RELEASE_MS
      const wideAlpha = 1 - Math.exp(-elapsedMs / wideTimeConstant)
      wideSmoothedLevel += (wideRawLevel - wideSmoothedLevel) * wideAlpha
    }
    lastReadAt = now
    return smoothedLevel
  }

  return {
    input: highpass,
    analyser,
    nodes: [highpass, lowpass, analyser],
    read,
    raw: () => lastRawLevel,
    wide: () => ({ level: wideSmoothedLevel, raw: wideRawLevel })
  }
}

// The threshold the *live* mic gate is currently using. Held at module scope
// because the controller already accepts a per-tick threshold: the value can
// therefore move without rebuilding the processing graph, which is what makes a
// threshold drag free rather than a full republish.
let liveGateThreshold = DEFAULT_VOLUME_GATE_THRESHOLD

// Move the live gate's opening level. Takes effect on the next 40ms tick; no
// capture, graph, or producer work involved.
export function setVolumeGateThreshold(threshold) {
  const value = Number(threshold)
  if (!Number.isFinite(value)) return
  liveGateThreshold = value
}

// ─── Detect speaking activity on an audio stream ──────────────────
// For a publish with no chain (it failed to build and the raw capture is sent),
// so the stream itself is the output. Returns a stop function. Calls
// onChange(isSpeaking) whenever the speaking state changes, and once more with
// false on stop. The same two decisions as the live chain: onChange is "sending
// sound" (createSoundActivity on the wide reading), onTalkingChange is
// "talking" (createSpeakingActivity on the clamped reading).
export function createSpeakingDetector(
  stream,
  onChange,
  {
    hysteresis = 3,
    holdMs = 250,
    onTalkingChange = null,
    audioContext: providedContext = null,
    sourceNode: providedSource = null
  } = {}
) {
  if (!stream.getAudioTracks().length) return () => {}

  // When the caller hands us a context (soup passes its playback context) and
  // optionally a source node, detection adds only analysis nodes — no extra
  // AudioContext (a live render thread) and no second createMediaStreamSource
  // (a separate, drift-prone track→WebAudio bridge). A caller passing neither
  // gets a private context + own source, closed on stop.
  const ownContext = !providedContext
  const audioContext = providedContext ?? new (window.AudioContext || window.webkitAudioContext)()
  const reader = createSpeechLevelReader(audioContext)
  const source = providedSource ?? audioContext.createMediaStreamSource(stream)
  source.connect(reader.input)

  const sound = createSoundActivity({ holdMs })
  const talking = createSpeakingActivity({ hysteresis, holdMs })
  let speaking = false
  let isTalking = false

  const tick = () => {
    const level = reader.read()
    const now = performance.now()
    const nextSpeaking = sound.update(reader.wide().level, now)
    const nextTalking = talking.update(level, reader.raw(), now)
    if (nextSpeaking !== speaking) {
      speaking = nextSpeaking
      onChange(nextSpeaking)
    }
    if (nextTalking !== isTalking) {
      isTalking = nextTalking
      onTalkingChange?.(nextTalking)
    }
  }
  // 25Hz via the shared hidden-window-safe ticker. Registration invokes the
  // callback once immediately, matching the previous startup behavior.
  const unregisterTicker = registerAudioTickerCallback(tick)

  return () => {
    unregisterTicker()
    if (speaking) onChange(false)
    if (isTalking) onTalkingChange?.(false)
    try {
      // A provided (shared) source also feeds the playback gain, so only detach
      // our own tap into the analysis chain — never a full source.disconnect().
      if (providedSource) source.disconnect(reader.input)
      else source.disconnect()
    } catch {
      // Cleanup may run after the node/context has already disconnected it.
    }
    for (const node of reader.nodes) {
      try {
        node.disconnect()
      } catch {
        // Analysis nodes may already be detached.
      }
    }
    // Only a context we created is ours to close; a shared playback context is
    // owned by getPlaybackContext() and must keep running for other streams.
    // close() rejects (async) if the context is already closed — e.g. this
    // cleanup runs twice during teardown. Skip when closed and swallow the
    // rejection so it never surfaces as an uncaught promise error.
    if (ownContext && audioContext.state !== 'closed') audioContext.close().catch(() => {})
  }
}

// Idle the reusable microphone context between media sessions without losing
// the compiled RNNoise worklet module.
export function suspendMicContext() {
  if (micContext?.state === 'running') micContext.suspend().catch(() => {})
}
