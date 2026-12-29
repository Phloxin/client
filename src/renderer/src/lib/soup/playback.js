import { getServerHost } from '../serverConfig'
import { configureMediaDevices, shortDeviceId, subscribeDeviceChange } from '../mediaDevices'
import {
  applyRamp,
  detectorsNeeded,
  duckTarget,
  normalizeAttenuation,
  rampPlan
} from '../streamAttenuation'
import { createNativePlayout, matchChromiumOutput, nativeStreamState } from './nativePlayout'

let getRemoteConsumers = () => new Map()
// (stream, { audioContext, sourceNode, onTalkingChange }) -> stop. Handed in by
// soup so this module doesn't pull in the mic chain (RNNoise, the mic context).
let createTalkingDetector = null

export function configurePlayback(dependencies = {}) {
  if (dependencies.getRemoteConsumers) getRemoteConsumers = dependencies.getRemoteConsumers
  if (dependencies.createTalkingDetector) createTalkingDetector = dependencies.createTalkingDetector
}

let soundMuted = false
// Playback output device (sinkId) and master output volume (0..1). Persisted in
// settings and pushed in via setOutputDevice()/setMasterVolume().
let outputDeviceId = 'default'
let masterVolume = 1
// Shared AudioContext for remote playback. Each remote mic/screen audio stream
// runs through its own GainNode into this context, so a client's volume can be
// boosted above 100% (an HTMLAudioElement's volume is capped at 1.0).
let playbackContext = null

// Local volume/mute overrides, keyed by clientId, in two independent maps: one
// for a client's mic audio (the sidebar's right-click controls) and one for
// their screen-share audio (the stream view's controls). Every watched stream
// is audible at once, so each stream carries its own volume/mute rather than
// sharing one "focused stream" level. Both are persisted to localStorage per
// server host (user ids are only unique per server) so a level survives app
// restarts; see createAudioOverrideStore.
const CLIENT_AUDIO_OVERRIDES_KEY = 'clientAudioOverrides'
const STREAM_AUDIO_OVERRIDES_KEY = 'streamAudioOverrides'
const DEFAULT_AUDIO_STATE = { volume: 1, muted: false }
// Stream-audio state is shown in the UI (the stream view's sliders and mute
// badges), so changes and per-host reloads are broadcast to subscribers.
const streamAudioListeners = createListeners('stream audio')
// A client's mic level has more than one control (the sidebar row's menu, the
// profile page), so its changes are broadcast too. A reload for a new server
// host is not: no control for a client outlives the connection to its server.
const clientAudioListeners = createListeners('client audio')
const clientAudioOverrides = createAudioOverrideStore(CLIENT_AUDIO_OVERRIDES_KEY)
// What getAllStreamAudioState returns, kept until the overrides change so a
// subscriber can tell a change by identity; null once they have.
let streamAudioSnapshot = null
const streamAudioOverrides = createAudioOverrideStore(STREAM_AUDIO_OVERRIDES_KEY, () => {
  streamAudioSnapshot = null
  streamAudioListeners.notify()
})

// ─── Rebuildable remote-audio Web Audio graph ────────────────────
// Given an audio entry (carries stream / clientId / producedType), build the
// playback graph: one source node off entry.stream on the shared playback
// context -> gain (per-client volume, may exceed 1) -> destination. Stream
// audio passes through the context's stream bus on the way (see Stream
// attenuation). Speaking rings come from the server's Speakers event; the only
// analysis of received audio is the talking detector a mic entry carries while
// stream attenuation needs one, tapped off the same source node. Gain starts at
// 0; callers must run applyAllAudioState() afterwards to set the real volume.
// Isolated from the <audio> element so the graph can be torn down and rebuilt
// (health self-heal) without dropping the WebRTC track pull.
export function buildAudioGraph(entry) {
  const ctx = getPlaybackContext()
  const srcNode = ctx.createMediaStreamSource(entry.stream)
  const gainNode = ctx.createGain()
  gainNode.gain.value = 0
  srcNode.connect(gainNode)
  gainNode.connect(entry.producedType === 'ScreenShareAudio' ? streamBusFor(ctx) : ctx.destination)

  entry.srcNode = srcNode
  entry.gain = gainNode
}

// Tear down only the rebuildable graph nodes (leaves the <audio> element alone).
// Every way a graph goes (removal, a heal rebuild, a context replacement, a
// session reset, a failed build) passes here, so the talking detector goes too.
export function teardownAudioGraph(entry) {
  stopTalkDetector(entry)
  try {
    entry.srcNode?.disconnect()
  } catch {
    // The media source may already be disconnected during transport reset.
  }
  try {
    entry.gain?.disconnect()
  } catch {
    // The gain node may already be disconnected during transport reset.
  }
  entry.srcNode = null
  entry.gain = null
  // A talker whose graph just went must not hold the duck.
  applyStreamDuck()
}

// Lazily create (and resume) the shared playback AudioContext. Created on the
// first remote audio stream, which happens after the user has clicked to join -
// so the autoplay policy lets it run.
//
// Pinned to 48 kHz (like getMicContext): WebRTC/Opus emits 48 kHz, but an
// unpinned context follows the output device's rate. On a non-48 kHz device that
// forces every remote stream through Chromium's drift-prone track→WebAudio
// resampling FIFO, which is implicated in the accumulating playout delay/crackle.
export function getPlaybackContext() {
  if (!playbackContext) {
    playbackContext = new (window.AudioContext || window.webkitAudioContext)({
      sampleRate: 48000
    })
    watchPlaybackContext(playbackContext)
    applyOutputDeviceToContext()
  }
  if (playbackContext.state === 'suspended') {
    playbackContext.resume().catch(() => {})
  }
  return playbackContext
}

// Every audible remote stream renders through this one context. If it stops
// running, the user hears nobody for the rest of the session with nothing in
// the log to say so. The error event is the spec's signal for "the selected
// sink device was removed".
function watchPlaybackContext(context) {
  context.addEventListener?.('statechange', () => {
    if (context !== playbackContext) return
    reportPlaybackDown(`state=${context.state}`)
    if (context.state !== 'running') schedulePlaybackCheck()
  })
  context.addEventListener?.('error', (event) => {
    if (context !== playbackContext) return
    console.warn('[Soup] playback context error:', event?.type ?? 'error')
    reportPlaybackDown('error event')
    schedulePlaybackCheck()
  })
}

function hasLiveRemoteAudio() {
  for (const entry of getRemoteConsumers().values()) {
    // A stream's sound the native call plays has no graph here.
    if (entry.kind === 'audio' && !entry.native) return true
  }
  return false
}

// Resuming is the cheap first try at a context that's down, and is enough for
// a transient suspend (setSinkId passes through one). It is not enough for a
// lost device: see checkPlayback.
function reportPlaybackDown(reason) {
  const context = playbackContext
  if (!context) return
  if (context.state === 'running') {
    console.warn(`[Soup] playback context ${reason} (${describePlayback(context)})`)
    return
  }
  if (context.state === 'suspended' && !hasLiveRemoteAudio()) return
  console.warn(`[Soup] playback context down: ${reason} (${describePlayback(context)})`)
  context
    .resume()
    .then(() => {
      if (context !== playbackContext) return
      console.warn(`[Soup] playback context resumed (${describePlayback(context)})`)
    })
    .catch((err) => console.warn('[Soup] playback context resume failed:', err))
}

// ─── Output device loss ──────────────────────────────────────────
// A context bound to a sink that disappears fires 'error' and drops to
// suspended. In the field (Windows, a USB headset) its resume() never settled
// again, not even after the headset was back and voice had reconnected. Only
// a new context (an app restart) played again. So a context that stays down
// while there's someone to hear is replaced, and every remote stream is moved
// onto the new one. The new context asks for the selected output and lands on
// the default one while that's missing (setSinkId fails), the same fallback
// the mic gets, then returns to the selected output when it re-enumerates.
//
// A device change is the event that can make a new context work, so a
// replacement is allowed once per device change. A machine with no usable
// output therefore can't churn through contexts.
const PLAYBACK_CHECK_SETTLE_MS = 1000
let playbackCheckTimer = null
let playbackReplacedSinceDeviceChange = false
// Output ids from the last device change, or null before one (or when
// enumeration failed): unknown, so never read as "the device is back".
let availableOutputIds = null

function schedulePlaybackCheck() {
  // Debounced: a headset unplug is an error, a state change and two device
  // changes within a few ms, and the check should see where they settled.
  clearTimeout(playbackCheckTimer)
  playbackCheckTimer = setTimeout(() => {
    playbackCheckTimer = null
    checkPlayback()
  }, PLAYBACK_CHECK_SETTLE_MS)
}

function checkPlayback() {
  const context = playbackContext
  if (!context) return
  if (context.state === 'running') {
    returnToSelectedOutput(context)
    return
  }
  if (!hasLiveRemoteAudio()) {
    // Nobody to hear right now. Drop it, so the next stream creates a context
    // that works instead of inheriting this one.
    console.warn(`[Soup] playback context dropped while down (${describePlayback(context)})`)
    playbackContext = null
    context.close().catch(() => {})
    return
  }
  if (playbackReplacedSinceDeviceChange) return
  playbackReplacedSinceDeviceChange = true
  replacePlaybackContext(context)
}

// Move every remote stream's graph onto a new context. The <audio> pumps are
// outside the graph and keep their tracks; buildAudioGraph creates the
// context (with the selected sink) on first use.
function replacePlaybackContext(previous) {
  const entries = [...getRemoteConsumers().values()].filter(
    (entry) => entry.kind === 'audio' && !entry.native
  )
  for (const entry of entries) teardownAudioGraph(entry)
  playbackContext = null
  previous.close().catch(() => {})
  for (const entry of entries) {
    try {
      buildAudioGraph(entry)
    } catch (err) {
      console.error('[Soup] playback graph rebuild failed:', err)
    }
    // The pump is what keeps the remote track flowing into the graph, so it
    // must not have been stopped by the same device loss.
    if (entry.audioEl?.paused) entry.audioEl.play().catch(() => {})
  }
  applyAllAudioState()
  console.warn(`[Soup] playback context replaced (${playbackDiagnostics()})`)
}

// Running on the default output because the selected one was missing when the
// context was made. Move back once it's enumerated again.
function returnToSelectedOutput(context) {
  const selected = effectiveOutputId()
  if (selected === 'default' || context.sinkId === selected) return
  if (!availableOutputIds?.has(selected)) return
  applyOutputDeviceToContext()
}

subscribeDeviceChange((ids) => {
  if (ids) availableOutputIds = ids.outputIds
  playbackReplacedSinceDeviceChange = false
  // The native output's namesake may have come or gone.
  if (outputFollow?.label) void resolveFollowedOutput()
  if (playbackContext) schedulePlaybackCheck()
})

function describePlayback(context) {
  return `state=${context.state} sink=${shortDeviceId(context.sinkId ?? '')} baseLatency=${context.baseLatency ?? '?'}`
}

// A snapshot for the media watchdog's warning line. This is the single best
// field signal we get, and playback is the half the watchdog can't see.
export function playbackDiagnostics() {
  if (!playbackContext) return 'playback=none'
  return `playback=${describePlayback(playbackContext)}`
}

// Route the whole playback context to the chosen output device. AudioContext
// uses '' for the system default (unlike HTMLMediaElement which takes 'default').
function applyOutputDeviceToContext() {
  if (playbackContext && typeof playbackContext.setSinkId === 'function') {
    const deviceId = effectiveOutputId()
    const sinkId = deviceId === 'default' ? '' : deviceId
    const context = playbackContext
    context
      .setSinkId(sinkId)
      // The success case is logged too: a sink binding that silently succeeded
      // against a device that later vanished looks identical in an export to
      // one that was never applied.
      .then(() => console.warn(`[Soup] context setSinkId ${shortDeviceId(deviceId)} applied`))
      .catch((err) =>
        console.error(`[Soup] context setSinkId ${shortDeviceId(deviceId)} failed:`, err)
      )
  }
}

configureMediaDevices({ getSelectedOutputId: () => effectiveOutputId() })

// Routes playback to the chosen output device. Pass 'default' (or empty) for
// the system default.
export function setOutputDevice(deviceId) {
  outputDeviceId = deviceId || 'default'
  applyOutputDeviceToContext()
  // While Chromium follows the native output, whoever routes Chromium's other sounds by this
  // choice right after this call is overruled again (the settings do so in the same turn).
  if (outputFollow) queueMicrotask(notifyOutputRoute)
}

// ─── Chromium's sounds while native voice plays ─────────────────
// With native voice on, the others' voices play in the voice process on the OS device the
// settings name (nativeOutputDeviceId, with its label). What Chromium still plays (stream audio
// here, the UI's sounds through onChromiumOutputChange) follows it to the Chromium output of the
// same label, or to Chromium's default output when there is none. Chromium's own output choice
// (setOutputDevice) is kept for when native voice is off again.
//   null: Chromium's own choice; { label }: the native output's label (null for the OS default)
let outputFollow = null
// The Chromium output the label resolved to, and how (matchChromiumOutput's match and the
// Chromium label it took), for the log and the test hooks.
let followedOutputId = 'default'
let followedMatch = null
let followResolution = 0
let notifiedOutputId = null
const outputRouteListeners = createListeners('output route')

function effectiveOutputId() {
  return outputFollow ? followedOutputId : outputDeviceId
}

function notifyOutputRoute() {
  const deviceId = effectiveOutputId()
  notifiedOutputId = deviceId
  outputRouteListeners.notify(deviceId)
}

async function resolveFollowedOutput() {
  const follow = outputFollow
  const resolution = ++followResolution
  let found = matchChromiumOutput([], follow?.label)
  if (follow?.label) {
    try {
      found = matchChromiumOutput(await navigator.mediaDevices.enumerateDevices(), follow.label)
    } catch (err) {
      console.warn('[Soup] enumerating outputs for the native output failed:', err)
      found = { deviceId: 'default', match: 'enumerate-failed', chromiumLabel: null }
    }
  }
  if (resolution !== followResolution || outputFollow !== follow) return
  const changedMatch = found.match !== followedMatch?.match
  followedMatch = found
  if (found.deviceId === followedOutputId && notifiedOutputId === found.deviceId) {
    if (changedMatch) {
      console.log(
        `[Soup] Chromium's sounds stay on ${shortDeviceId(found.deviceId)} (${found.match})`
      )
    }
    return
  }
  followedOutputId = found.deviceId
  // The matched label is logged so that an export tells a match by name from none.
  console.log(
    `[Soup] Chromium's sounds follow the native output: ${shortDeviceId(found.deviceId)} ` +
      `(${found.match}${found.chromiumLabel ? `: "${found.chromiumLabel}"` : ''})`
  )
  applyOutputDeviceToContext()
  notifyOutputRoute()
}

// `follow`: null for Chromium's own output choice, or { label } (the native output's label, null
// or '' for the OS default) to follow the native output by label.
export function setChromiumOutputFollow(follow) {
  const next = follow ? { label: typeof follow.label === 'string' ? follow.label : null } : null
  if (next?.label === outputFollow?.label && (next == null) === (outputFollow == null)) return
  outputFollow = next
  followedMatch = null
  followResolution++
  if (!next) {
    console.log(`[Soup] Chromium's sounds follow its own output choice again`)
    applyOutputDeviceToContext()
    notifyOutputRoute()
    return
  }
  // Chromium's own choice may have changed while not following (setOutputDevice and the UI's
  // sounds are routed by the settings then): the first resolution applies and tells its route.
  notifiedOutputId = null
  void resolveFollowedOutput()
}

// `cb(deviceId)` (a Chromium output id or 'default') each time the output Chromium's sounds
// should use changes because of the native output. Returns the unsubscribe.
export function onChromiumOutputChange(cb) {
  return outputRouteListeners.subscribe(cb)
}

// The route for the test hooks: { following (whether Chromium follows the native output), label
// (the native output's OS name, null for the OS default), deviceId (the Chromium output used),
// match (how the label matched, matchChromiumOutput's, null while not following or resolving),
// chromiumLabel (the label of the Chromium output it matched) }.
export function chromiumOutputRoute() {
  const resolved = outputFollow ? followedMatch : null
  return {
    following: outputFollow != null,
    label: outputFollow?.label ?? null,
    deviceId: effectiveOutputId(),
    match: resolved?.match ?? null,
    chromiumLabel: resolved?.chromiumLabel ?? null
  }
}

// Sets the master output volume (0..1) applied on top of the per-client mic
// and per-stream screen-audio volumes for every remote stream.
export function setMasterVolume(volume) {
  masterVolume = Math.max(0, Math.min(1, volume))
  applyAllAudioState()
}

// Deafen. Mutes remote mic audio only; stream audio keeps its own level (applyAllAudioState).
export function setSoundMuted(muted) {
  soundMuted = muted
  applyAllAudioState()
}

// Volume changes on live audio are ramped rather than stepped. A direct
// `gain.value =` is a discontinuity in the signal, which is audible as a click —
// on every volume drag frame, mute, and deafen. ~15ms is fast enough to feel
// instant and slow enough to be inaudible.
const GAIN_RAMP_TIME_CONSTANT = 0.015

function rampGainTo(gainNode, target) {
  const now = gainNode.context.currentTime
  const param = gainNode.gain
  // Anchor at the value the ramp has actually reached before scheduling the
  // next one; cancelScheduledValues alone would snap back to the last
  // explicitly scheduled value.
  const current = param.value
  param.cancelScheduledValues(now)
  param.setValueAtTime(current, now)
  param.setTargetAtTime(target, now, GAIN_RAMP_TIME_CONSTANT)
}

// Applies the per-stream ScreenShareAudio overrides and the per-client mic
// volume/mute overrides to every remote stream's gain node. An override volume
// above 1 boosts that client louder than their natural level. Every consumed
// screen-share audio is audible: consumers only exist for watched streams
// (watchIntent), so watching already decides what can be heard, and the level
// is the user's to set per stream. Deafen (soundMuted) covers mic audio only,
// as it always has.
export function applyAllAudioState() {
  clientAudioOverrides.ensure()
  streamAudioOverrides.ensure()
  for (const entry of getRemoteConsumers().values()) {
    if (entry.kind !== 'audio' || !entry.gain) continue

    let gain
    if (entry.producedType === 'ScreenShareAudio') {
      const override = streamAudioOverrides.get(entry.clientId)
      gain = override?.muted ? 0 : (override?.volume ?? 1) * masterVolume
    } else {
      const override = clientAudioOverrides.get(entry.clientId)
      const muted = soundMuted || !!override?.muted
      gain = muted ? 0 : (override?.volume ?? 1) * masterVolume
    }
    rampGainTo(entry.gain, gain)
  }
  if (nativePlayout.attached) syncNativeState()
  // Every build, deafen and override change ends here, and each can change who
  // is heard talking.
  syncAttenuation()
}

// ─── The others' voices in the native voice process ─────────────
// While a native call plays the others' microphones (soup/nativeVoiceCall.js), the same stored
// settings reach its process instead of a GainNode: each person's volume and mute (set_stream,
// and add_sink for a new sink), the output volume and deafen (set_output); only changes are
// written. Its remote_talking stands in for the talking detectors, which have no track to tap.
const nativePlayout = createNativePlayout()

function syncNativeState() {
  nativePlayout.sync({
    volume: masterVolume,
    deafened: soundMuted,
    stateOf: (clientId) => nativeStreamState(clientAudioOverrides.get(clientId)),
    // A stream's sound: the sharer's stream volume and mute; the output volume is the process's
    // on top, and deafen does not reach it.
    streamStateOf: (clientId) => nativeStreamState(streamAudioOverrides.get(clientId))
  })
}

// `target`: { sinks() -> iterable of { clientId }, streamSinks() -> iterable of { sinkNode,
// clientId }, setStream(params), setOutput(params), setSinkAudio(params), setStreamBus(params) }
// of the native call that plays the others' microphones and the streams' sounds it receives now;
// null when none does. Attaching writes the output, every person's state and every stream sound's
// state to it once, and the stream bus when attenuation has it down.
export function setNativePlayout(target) {
  if (target) {
    nativePlayout.attach(target)
    syncNativeState()
  } else {
    nativePlayout.detach()
  }
  applyStreamDuck()
}

// The native call's sinks changed (one added or gone): a new person gets their state, a person
// gone stops counting for the duck.
export function nativeSinksChanged() {
  if (!nativePlayout.attached) return
  syncNativeState()
  applyStreamDuck()
}

// A person's volume and mute as add_sink takes them ({ gain, muted }).
export function nativeStreamStateFor(clientId) {
  return nativeStreamState(clientAudioOverrides.get(clientId == null ? null : String(clientId)))
}

// A sharer's stream volume and mute as add_sink takes them for a stream's sound ({ gain, muted }).
export function nativeStreamSoundStateFor(clientId) {
  return nativeStreamState(streamAudioOverrides.get(clientId == null ? null : String(clientId)))
}

// A stream's sound the native call now plays was added with `state` (add_sink carried it).
export function nativeStreamSoundAdded(sinkNode, state) {
  nativePlayout.streamSinkAdded(sinkNode, state)
  nativeSinksChanged()
}

// The output volume (0..1) for a native call's open.
export function playbackOutputVolume() {
  return masterVolume
}

// remote_talking from the native call's process.
export function setNativeRemoteTalking(clientId, talking) {
  if (nativePlayout.setTalking(clientId, talking)) applyStreamDuck()
}

// The client ids the native call's process last said are talking (test hooks).
export function nativeRemoteTalking() {
  return nativePlayout.talkingClients()
}

// ─── Stream attenuation ──────────────────────────────────────────
// While someone talks, every watched stream plays quieter by the user's amount
// (streamAttenuation.js). Talking is decided here from each remote mic's
// decoded audio, by a detector tapped off the entry's own source node: the
// speaking flag on the wire is "sound", which steady noise keeps lit.
//
// The duck is automation on one bus per playback context that all stream audio
// passes through after its own gain, so it never fights the user-volume ramp,
// and per-stream, per-client and master levels compose with it unchanged. A
// default GainNode mixes mono and stereo exactly as the destination does.
let attenuation = normalizeAttenuation()
// Our own talking, already masked by mute and the settings mic test.
let selfTalking = false
// { context, node, scheduledTarget }, made only by a stream entry's build. The
// last scheduled target lives on the bus because only a bus has one: kept
// beside it, it would move while there's no bus to apply it to, and the next
// real change would then be skipped as already scheduled.
let streamBus = null

// The bus on `ctx`, made on first use at the gain this moment calls for. No
// ramp: nothing plays through it yet.
function streamBusFor(ctx) {
  if (streamBus?.context !== ctx) {
    const target = currentDuckTarget()
    const node = ctx.createGain()
    node.gain.value = target
    node.connect(ctx.destination)
    streamBus = { context: ctx, node, scheduledTarget: target }
  }
  return streamBus.node
}

function isMicEntry(entry) {
  return entry.kind === 'audio' && entry.producedType !== 'ScreenShareAudio'
}

// Read off the entries each time, with no talker list of its own, so nothing
// can go stale: an entry's state goes with the entry.
function remoteTalkers() {
  const talkers = []
  for (const entry of getRemoteConsumers().values()) {
    if (isMicEntry(entry)) talkers.push({ clientId: entry.clientId, talking: !!entry.talking })
  }
  if (nativePlayout.attached) talkers.push(...nativePlayout.talkers(detectorsNeeded(attenuation)))
  return talkers
}

// A client muted or turned to 0 here can't be heard, so their talking doesn't
// duck anything.
function isClientAudible(clientId) {
  const override = clientAudioOverrides.get(clientId)
  return !override?.muted && (override?.volume ?? 1) > 0
}

function currentDuckTarget() {
  return duckTarget({
    settings: attenuation,
    deafened: soundMuted,
    selfTalking,
    talkers: remoteTalkers(),
    isClientAudible
  })
}

// Moves the bus toward the current target. Never calls getPlaybackContext(),
// which creates and resumes one: without a bus there is nothing to duck, and
// the next stream's bus starts at the right gain.
function applyStreamDuck() {
  // The native call's bus carries the sounds of the streams it plays; it moves whether or not one
  // plays now, so that the next starts at the right gain.
  if (nativePlayout.attached) nativePlayout.setBus(currentDuckTarget())
  // A dropped or replaced context's bus would keep the closed context alive.
  if (streamBus && streamBus.context !== playbackContext) streamBus = null
  if (!streamBus) return
  const plan = rampPlan(streamBus.scheduledTarget, currentDuckTarget())
  if (!plan) return
  applyRamp(streamBus.node.gain, streamBus.context.currentTime, plan)
  streamBus.scheduledTarget = plan.target
}

function attachTalkDetector(entry) {
  if (!createTalkingDetector) return
  // The token is in place before the factory runs: the detector reads once
  // synchronously before it returns its stop.
  const detector = {}
  entry.talkDetector = detector
  try {
    detector.stop = createTalkingDetector(entry.stream, {
      audioContext: entry.srcNode.context,
      sourceNode: entry.srcNode,
      onTalkingChange: (on) => {
        // A stopped or replaced detector's last word (its final "not talking").
        if (entry.talkDetector !== detector) return
        entry.talking = on
        applyStreamDuck()
      }
    })
  } catch (err) {
    console.error('[Soup] stream attenuation talking detector failed:', err)
    entry.talkDetector = null
    entry.talking = false
  }
}

// The token goes first, so the detector's final "not talking" is ignored and
// the caller decides when the duck is re-applied.
function stopTalkDetector(entry) {
  const detector = entry.talkDetector
  entry.talkDetector = null
  entry.talking = false
  try {
    detector?.stop?.()
  } catch (err) {
    console.warn('[Soup] stream attenuation talking detector stop failed:', err)
  }
}

// Detectors run whenever ducking for others can happen, not only while a stream
// is heard: attaching on watch or undeafen would restart the noise floor
// exactly when the duck becomes audible, and the target already covers both.
function syncTalkDetectors() {
  const needed = detectorsNeeded(attenuation)
  for (const entry of getRemoteConsumers().values()) {
    if (!isMicEntry(entry) || !entry.srcNode) continue
    if (needed && !entry.talkDetector) attachTalkDetector(entry)
    else if (!needed && entry.talkDetector) stopTalkDetector(entry)
  }
}

function syncAttenuation() {
  syncTalkDetectors()
  applyStreamDuck()
}

// { enabled, amount, others, self } from the audio settings: enabled is the
// on/off switch, amount the percentage to lower streams by (0 lowers nothing),
// others and self pick whose talking ducks them.
export function setStreamAttenuation(settings) {
  attenuation = normalizeAttenuation(settings)
  syncAttenuation()
}

// Whether we are talking, already masked by mute and the settings mic test.
export function setSelfTalking(talking) {
  selfTalking = !!talking
  applyStreamDuck()
}

// A read-only view for the test harness.
export function getAttenuationSnapshot() {
  const bus = streamBus?.context === playbackContext ? streamBus : null
  return {
    settings: { ...attenuation },
    selfTalking,
    target: currentDuckTarget(),
    busGain: bus ? bus.node.gain.value : null,
    // The native call's bus: the gain last scheduled for it, or null without a native call.
    nativeBusTarget: nativePlayout.attached ? nativePlayout.busTarget : null,
    talkers: remoteTalkers()
  }
}

// A per-host override map persisted to localStorage under `storageKey` as
// { [host]: { [clientId]: { volume, muted } } }. The in-memory Map mirrors the
// currently-connected host's slice of that blob; ensure() reloads it whenever
// the connected host changes (connect, disconnect, or switching servers), so it
// never leaks one server's overrides onto another (user ids are only unique per
// server), then calls `onReload`. Every accessor ensures first.
function createAudioOverrideStore(storageKey, onReload) {
  let overrides = new Map()
  // Undefined (not null) until the first ensure(), so that one always loads.
  let loadedHost

  function readPersisted() {
    try {
      return JSON.parse(localStorage.getItem(storageKey) || '{}') || {}
    } catch {
      return {}
    }
  }

  // Write the current host's in-memory overrides back to localStorage, pruning
  // no-op entries (100% volume, unmuted) so resetting a client truly forgets it
  // rather than leaving dead entries behind.
  function persist() {
    const host = getServerHost()
    if (!host) return
    const all = readPersisted()
    const slice = {}
    for (const [clientId, state] of overrides) {
      if (state.volume !== 1 || state.muted) slice[clientId] = state
    }
    if (Object.keys(slice).length) all[host] = slice
    else delete all[host]
    try {
      localStorage.setItem(storageKey, JSON.stringify(all))
    } catch {
      // localStorage is unavailable only in unusual renderer contexts; overrides
      // still work for this session, they just won't survive a restart.
    }
  }

  function ensure() {
    const host = getServerHost()
    if (host === loadedHost) return
    loadedHost = host
    overrides = new Map()
    if (host) {
      const slice = readPersisted()[host] || {}
      for (const [clientId, state] of Object.entries(slice)) {
        overrides.set(clientId, {
          volume: typeof state.volume === 'number' ? state.volume : 1,
          muted: !!state.muted
        })
      }
    }
    onReload?.()
  }

  return {
    ensure,
    get(clientId) {
      ensure()
      return overrides.get(clientId)
    },
    set(clientId, state) {
      ensure()
      overrides.set(clientId, state)
      persist()
    },
    entries() {
      ensure()
      return overrides.entries()
    }
  }
}

// Called by the per-client volume controls (the sidebar row's right-click menu,
// the profile page) to locally lower the volume of, or fully mute, a specific
// client's mic audio. The new value is persisted per server so it survives app
// restarts.
export function setClientAudioState(clientId, { volume, muted } = {}) {
  const current = clientAudioOverrides.get(clientId) || DEFAULT_AUDIO_STATE
  clientAudioOverrides.set(clientId, {
    volume: volume != null ? volume : current.volume,
    muted: muted != null ? muted : current.muted
  })
  applyAllAudioState()
  clientAudioListeners.notify()
}

export function getClientAudioState(clientId) {
  return clientAudioOverrides.get(clientId) || { volume: 1, muted: false }
}

// `cb()` runs after any change to a client's mic volume or mute. Returns the
// unsubscribe function.
export function subscribeClientAudio(cb) {
  return clientAudioListeners.subscribe(cb)
}

// Called by the stream view's per-stream controls (the bottom bar's volume and
// the right-click menu) to set one client's screen-share audio level. `volume`
// is a gain (1 = 100%, range 0..2); either field may be omitted to keep its
// current value. Persisted per server like the mic overrides.
export function setStreamAudioState(clientId, { volume, muted } = {}) {
  const current = streamAudioOverrides.get(clientId) || DEFAULT_AUDIO_STATE
  const next = {
    volume: volume != null ? Math.max(0, Math.min(2, volume)) : current.volume,
    muted: muted != null ? muted : current.muted
  }
  streamAudioOverrides.set(clientId, next)
  streamAudioSnapshot = null
  // Unmuting or raising a stream is the user asking to hear it now, so wake a
  // suspended playback context. (Building an audio graph resumes the context
  // too, via getPlaybackContext; this covers one that has suspended since.)
  const raised = muted === false || (volume != null && volume > 0)
  if (raised && !next.muted && next.volume > 0 && playbackContext?.state === 'suspended') {
    playbackContext.resume().catch(() => {})
  }
  applyAllAudioState()
  streamAudioListeners.notify()
}

export function getStreamAudioState(clientId) {
  return { ...(streamAudioOverrides.get(clientId) || DEFAULT_AUDIO_STATE) }
}

// Plain-object snapshot of the current host's stream-audio overrides,
// { [clientId]: { volume, muted } }. A client without an entry is at the
// default (100%, unmuted). The same object until the next change or reload,
// so callers must not write to it.
export function getAllStreamAudioState() {
  // Reading is what reloads the overrides for a new server host.
  streamAudioOverrides.ensure()
  if (!streamAudioSnapshot) {
    const snapshot = {}
    for (const [clientId, state] of streamAudioOverrides.entries()) {
      snapshot[clientId] = { ...state }
    }
    streamAudioSnapshot = snapshot
  }
  return streamAudioSnapshot
}

// `cb()` runs after any stream-audio change and after the overrides reload for
// a new server host. Returns the unsubscribe function.
export function subscribeStreamAudio(cb) {
  return streamAudioListeners.subscribe(cb)
}

// Callbacks run in turn on notify(); one that throws is logged and the rest still run.
function createListeners(label) {
  const listeners = new Set()
  return {
    subscribe(cb) {
      listeners.add(cb)
      return () => {
        listeners.delete(cb)
      }
    },
    notify(...args) {
      for (const cb of listeners) {
        try {
          cb(...args)
        } catch (err) {
          console.error(`[Soup] ${label} listener failed:`, err)
        }
      }
    }
  }
}
