// A call's voice through the native media engine's voice process (nativeVoice.js): the
// microphone sent on a send transport of the process's own, the others' microphones received on
// a receive transport of its own, and on that same transport the pictures and the streams'
// sounds soup/index.js gives it (their pictures go to the window on its frame channel). This
// holds what lies between soup/index.js and the process: the order of the requests at the node
// and to the process, the keys, the sinks, ICE and the failure signal. soup/index.js owns the
// voice socket and the Chromium path, and passes in what is done at the node (`node`) and with
// the encryption worker (`e2ee`).
//
// startNativeVoiceCall opens the call: two transports at the node (Send and Receive), an engine
// registration for our sending key (waiting for the worker to send under one), a registration
// for the others' keys, open_voice, ConnectTransport for both, the send transport connected,
// CreateSource {Microphone} (replacing a source of ours when asked), start. Its result resolves
// with the call once the source is on the node, or rejects with nothing left: the process
// closed, both registrations released, every transport made for it closed at the node.
//
// Once live, a failure (the process gone, a fatal error, no stats, a setting the process cannot
// take, a profile change that cannot be made) is told once through hooks.onFailure, and the call
// does nothing more: soup moves the microphone and the sinks to Chromium and then closes it.
//
// While the worker sends under no key (a channel move, a commit that removes us), the process
// sends nothing: set_muted true whatever the user's mute, until the next key, written before the
// user's own mute state again.
//
// Keys go to the process and nowhere else: never into a log, an error or a hook.
//   node --test src/renderer/src/lib/soup/nativeVoiceCall.test.mjs
import { engineDtlsParameters } from './auxTransport.js'
import { refusalOf } from './nativeVoice.js'

// How long the open waits for the encryption worker to send under a key (it does once this
// member has entered the channel's group).
export const NATIVE_KEY_WAIT_MS = 10_000
// How long the open waits for the send transport to connect.
export const NATIVE_CONNECT_TIMEOUT_MS = 10_000
// From the start of an open to live, all steps together; past it the open gives up (the call
// goes through Chromium). The receive transport must have connected by then too, live or not,
// unless its own allowance ends later.
export const NATIVE_OPEN_DEADLINE_MS = 10_000
// The receive transport's own allowance, from when its ConnectTransport was written: a slow open
// that left it little of the open's deadline still gives it this long to connect.
export const NATIVE_RECEIVE_CONNECT_MS = 5_000
// How long a transport that was up may stay disconnected before its ICE is restarted, as for
// Chromium's transports.
export const NATIVE_ICE_GRACE_MS = 4_000
// The process ends a restart within 10 s with ice_restart; past this the restart counts as failed.
export const NATIVE_ICE_RESTART_TIMEOUT_MS = 12_000

// The frame's AAD source tag of a Microphone (e2ee/index.js, SOURCE_TAG).
const MIC_SOURCE_TAG = 1

const clamp = (value, min, max) => Math.min(max, Math.max(min, value))
const deviceOf = (id) => (typeof id === 'string' && id !== '' ? id : 'default')

// ---- settings --------------------------------------------------------------------------------

// The chain's settings (open_voice.settings, set_mic, open_voice_preview.settings) for the app's
// microphone settings (SettingsContext's micSettings), the one mapping for a call and for the
// settings page's preview: AI noise suppression wins over the standard one, as in the Chromium
// path; the echo reference is the process's own output (the app has no control for the other);
// the gate's threshold held to the speech-level scale, 0 when it is not a number.
export function nativeChainSettings(micSettings = {}) {
  const threshold = Number(micSettings?.volumeGateThreshold)
  return {
    echo_cancellation: micSettings?.echoCancellation === true,
    echo_reference: 'own',
    noise_suppression:
      micSettings?.useRnnoise === true
        ? 'rnnoise'
        : micSettings?.noiseSuppression === true
          ? 'standard'
          : 'off',
    gain_control: micSettings?.autoGainControl === true,
    gate: micSettings?.useVolumeGate === true,
    gate_threshold: Number.isFinite(threshold) ? clamp(threshold, 0, 100) : 0
  }
}

// The microphone profile (`opus`) the settings ask for: 'hifi' with Hi-Fi Voice, else 'speech'.
export function nativeOpusProfile(micSettings = {}) {
  return micSettings?.hifiVoice === true ? 'hifi' : 'speech'
}

// What the app's microphone settings ask of the process for a call:
//   opus      nativeOpusProfile's
//   settings  nativeChainSettings's
//   input, output  nativeInputDeviceId, nativeOutputDeviceId, 'default' when unset
//   volume    the output volume, 0 to 2
export function nativeVoiceSettingsFor(micSettings = {}) {
  const volume = Number(micSettings?.outputVolume ?? 100)
  return {
    opus: nativeOpusProfile(micSettings),
    settings: nativeChainSettings(micSettings),
    input: deviceOf(micSettings?.nativeInputDeviceId),
    output: deviceOf(micSettings?.nativeOutputDeviceId),
    volume: Number.isFinite(volume) ? clamp(volume / 100, 0, 2) : 1
  }
}

// What changed from `previous` to `next` (both nativeVoiceSettingsFor's): { opus } when the
// profile changed, { mic } with the chain's settings that changed, { devices } with the sides
// that changed. Empty when nothing the microphone uses changed. The volume is the playout's.
export function nativeSettingsChanges(previous, next) {
  const changes = {}
  if (previous.opus !== next.opus) changes.opus = next.opus
  const mic = {}
  for (const [name, value] of Object.entries(next.settings)) {
    if (previous.settings[name] !== value) mic[name] = value
  }
  if (Object.keys(mic).length > 0) changes.mic = mic
  const devices = {}
  if (previous.input !== next.input) devices.input = next.input
  if (previous.output !== next.output) devices.output = next.output
  if (Object.keys(devices).length > 0) changes.devices = devices
  return changes
}

// The settings meter's reading ({ level, gateOpen, gated, threshold }, as the Chromium chain's
// meter() gives it) from the process's last mic_level, or null before the first. `stale`: that
// reading is no longer the input's (none came for a while, or the input was lost): the meter
// reads silence, a closed gate while the gate is on.
export function nativeMeterReading(micLevel, gateOn, { stale = false } = {}) {
  if (!micLevel || typeof micLevel.level !== 'number') return null
  return {
    level: stale ? 0 : micLevel.level,
    gateOpen: stale ? gateOn !== true : micLevel.gate_open !== false,
    gated: gateOn === true,
    threshold: micLevel.threshold
  }
}

// mic_level comes every 40 ms while the input is open and not at all while it is lost: a reading
// older than this is not the input's any more.
export const NATIVE_METER_STALE_MS = 200

// ---- the call --------------------------------------------------------------------------------

const isUp = (state) => state === 'connected' || state === 'completed'

//   voice        nativeVoice.js's window API, or one made by createNativeVoice: { openCall }
//   node         what is done at the node, bound to one voice session (soup/index.js):
//                  createTransport('Send' | 'Receive') -> { id, parameters }
//                  connectTransport(id, dtlsParameters)
//                  closeTransport(id)                   never fails; queued while detached
//                  createMicSource(transportId, rtpParameters, replaces) -> source id
//                  closeSource(sourceId)                our source, closed at the node
//                  createSink(transportId, sourceId) -> { node, rtp_parameters }
//                  resumeSink(sinkNode)                 ConfigureSink { paused: false }
//                  closeNode(sinkNode)
//                  restartIce(transportId) -> ice_parameters
//                  canSignal()                          false while the socket is down
//                  routerCapabilities()
//   e2ee         { engineKey(onChange), releaseEngineKey(engine), receiveKeys(onChange),
//                  releaseReceiveKeys(engine), onStatusChange(listener) -> unsubscribe }
//                  (lib/e2ee's e2eeEngineKey, e2eeReleaseEngineKey, e2eeReceiveKeys,
//                  e2eeReleaseReceiveKeys, subscribeE2ee)
//   micSettings  the app's microphone settings (nativeVoiceSettingsFor)
//   muted        whether nothing may be sent (muted, deafened or Test Mic)
//   deafened     whether the others' voices are silent
//   volume       the output volume, 0 to 2; absent, micSettings' outputVolume
//   replaces     the id of a source of ours the new one replaces at the node (a Chromium
//                microphone moving here), or null
//   isActive()   false once the voice session or the media generation it was started for is
//                over; `superseded()` the error the open then rejects with
//   hooks        onSpeaking({ sound, talking }, call), onStateChange(call),
//                onFailure(reason, call), onIceFailed(transport, call),
//                onRemoteTalking({ client, talking }, call), onSpeakerDevice(body, call),
//                onSinkRefused({ sink, sourceId }, call) (the process refused a microphone's
//                add_sink once: close it at the node and make it again; a second refusal for the
//                same source is a failure),
//                onStreamSinkFailed({ sink, sourceId, reason, message }, call) (a picture or a
//                stream's sound is not received here: a refused add_video_sink or add_sink,
//                reason 'refused', or video_sink_failed with its reason; never a failure of the
//                call), onVideoSinkOpened(body, call) (video_sink_opened): each told only once live
//   video        whether the window can show the process's pictures (its frame bridge is there
//                and the app's hardware acceleration is on): the call then opens with video when
//                the sidecar's hello says it hands pictures out here, and without when not
//   dtls         checks the process's DTLS parameters before they go to the node (a message the
//                node cannot parse ends the whole voice session)
// Returns { result, setMuted, abort }: `result` the call once live; `setMuted` while opening;
// `abort` gives up an open under way (its result then rejects with `superseded()`).
export function startNativeVoiceCall({
  voice,
  node,
  e2ee,
  micSettings,
  muted = false,
  deafened = false,
  volume,
  replaces = null,
  video = false,
  isActive = () => true,
  superseded = () => new Error('native voice was superseded'),
  hooks = {},
  dtls = engineDtlsParameters,
  timers = globalThis,
  log = console,
  now = () => Date.now(),
  meterStaleMs = NATIVE_METER_STALE_MS,
  keyWaitMs = NATIVE_KEY_WAIT_MS,
  connectTimeoutMs = NATIVE_CONNECT_TIMEOUT_MS,
  openDeadlineMs = NATIVE_OPEN_DEADLINE_MS,
  receiveConnectMs = NATIVE_RECEIVE_CONNECT_MS,
  iceGraceMs = NATIVE_ICE_GRACE_MS,
  iceRestartTimeoutMs = NATIVE_ICE_RESTART_TIMEOUT_MS
}) {
  let current = nativeVoiceSettingsFor(micSettings)
  if (volume != null && Number.isFinite(Number(volume))) {
    current = { ...current, volume: clamp(Number(volume), 0, 2) }
  }
  let silenced = muted === true
  // The worker sends under no key: nothing may be sent, whatever the user's mute.
  let noKey = false
  const sendMuted = () => silenced || noKey
  let session = null
  let live = false
  let closed = false
  let aborted = false
  // The open passed its deadline before going live.
  let timedOut = false
  // From CreateSource on the open is no longer given up at its deadline.
  let committing = false
  let deadlineTimer = null
  // The receive transport's allowance, and whether it and the open's deadline have passed.
  let receiveTimer = null
  let deadlinePassed = false
  let receiveAllowancePassed = false
  // Gives up the window's open of the process, whatever step it is at (nativeVoice.js).
  const stopOpen = new AbortController()
  // Rejects once the open was given up or passed its deadline, for the steps raced against it.
  let rejectStopped = null
  const stopped = new Promise((_, reject) => (rejectStopped = reject))
  stopped.catch(() => {})
  const guard = (promise) => Promise.race([promise, stopped])
  // Who waits for a sending key to come back during the open.
  const keyWaiters = new Set()
  // Sinks written with add_sink or add_video_sink: sink -> { source, pending (being received),
  // refused, stream (a picture or a stream's sound: its failures are the caller's to move),
  // failed (video_sink_failed came while it was being received) }.
  const sinkEntries = new Map()
  // Whether open_voice said video: true (decided once the sidecar said hello).
  let openedVideo = false
  // Sources whose sink the process refused once, and sinks it refused (never removed again).
  const refusedSources = new Set()
  const refusedSinks = new Set()
  // The failure reason once one came, live or not.
  let failure = null
  let failureTold = false
  let call = null

  // The node's ids of our transports and source. sendId is the transport the process sends on
  // now (after a profile change, the new one).
  let sendId = null
  let receiveId = null
  let sourceId = null
  // The transport made for a profile change under way, and the same once set_profile was
  // written (the process's "send" from then on).
  let pendingSendId = null
  let profileSendId = null
  // Engine registrations: the sending key's (each a kid of its own), and the receive keys'.
  const engines = new Set()
  let receiveEngine = null
  // Receive key changes that came before the process could be written to, in order.
  let keyBacklog = []
  // The newest sending key the worker gave, and the last one given to the process (so the same
  // key from two registrations is written once).
  let latestKey = null
  let lastKey = null

  // Per transport ('send', 'receive'): ICE up, DTLS done (connected came), ever up, the grace
  // and restart timers, a restart waiting for the socket.
  const transports = {
    send: { up: false, connected: false, wasUp: false, grace: null, restart: null, pending: false },
    receive: {
      up: false,
      connected: false,
      wasUp: false,
      grace: null,
      restart: null,
      pending: false
    }
  }
  // Who waits for the send transport to connect: { resolve, reject, timer }.
  let connectWait = null
  const speaking = { sound: false, talking: false }
  let monitor = false
  // The last speaker_device: { state, id, name }, or null before one.
  let speakerDevice = null
  // When the last mic_level came, and whether mic_device said the input is lost since.
  let micLevelAt = null
  let inputLost = false
  // mic_device said the input is lost and no input opened since: a mic_speaking now was decided
  // before the loss.
  let micDeviceLost = false
  const offs = []

  // During a profile change, from set_profile on, the process's "send" is the new transport.
  const transportId = (which) => (which === 'send' ? (profileSendId ?? sendId) : receiveId)

  // Rejects open steps once the open was given up or failed.
  const deadlineError = () => new Error(`native voice did not go live within ${openDeadlineMs} ms`)
  const check = () => {
    if (aborted || !isActive()) throw superseded()
    if (timedOut) throw deadlineError()
    if (failure && !live) throw new Error(`native voice failed while opening (${failure})`)
  }

  // Ends the steps of an open under way: its waits, the window's open of the process (which
  // closes the process, one still starting included), the raced steps.
  function stopOpening(error) {
    for (const done of [...abortWaiters]) done()
    connectWait?.reject(error)
    rejectStopped(error)
    stopOpen.abort()
    session?.close().catch(() => {})
  }

  const clearTransportTimers = (state) => {
    timers.clearTimeout(state.grace)
    timers.clearTimeout(state.restart)
    state.grace = null
    state.restart = null
  }

  function fail(reason) {
    if (closed || failure) return
    failure = reason
    connectWait?.reject(new Error(`native voice failed while opening (${reason})`))
    if (!live) return
    clearDeadline()
    for (const state of Object.values(transports)) clearTransportTimers(state)
    if (failureTold) return
    failureTold = true
    log.warn(`[nativeVoiceCall] The native call failed: ${reason}`)
    try {
      hooks.onFailure?.(reason, call)
    } catch (err) {
      log.warn('[nativeVoiceCall] onFailure failed:', err?.message ?? err)
    }
  }

  const tell = (name, ...args) => {
    if (!live || closed || failure) return
    try {
      hooks[name]?.(...args, call)
    } catch (err) {
      log.warn(`[nativeVoiceCall] ${name} failed:`, err?.message ?? err)
    }
  }

  // The speaking decisions as the app may use them: no sound while nothing can be sent for want
  // of a key (the ring and SetSpeaking would claim a voice nobody hears).
  const reportedSpeaking = () => ({ sound: speaking.sound && !noKey, talking: speaking.talking })
  function reportSpeaking() {
    tell('onSpeaking', reportedSpeaking())
  }

  // A non-fatal error naming a sink whose add_sink was refused: nothing was added. The first
  // refusal for a source is told (the sink is closed and made again); a second is a failure.
  // A picture's or a stream's sound's refusal is told as its failure: the caller moves that
  // stream (to Chromium, or closes it), never the call.
  function onSinkError(body) {
    if (body?.fatal || !Number.isInteger(body?.sink)) return
    const addSink = refusalOf(body.message, 'add_sink')
    if (!addSink && !refusalOf(body.message, 'add_video_sink')) return
    const entry = sinkEntries.get(body.sink)
    if (!entry) return
    sinkEntries.delete(body.sink)
    refusedSinks.add(body.sink)
    entry.refused = true
    if (entry.stream) {
      // One still being received is given up by its receive call itself.
      if (!entry.pending) streamSinkFailed(body.sink, entry, 'refused', body.message)
      return
    }
    if (refusedSources.has(entry.source)) {
      fail('sink-refused')
      return
    }
    refusedSources.add(entry.source)
    // One still being made is given up by receiveMic itself.
    if (!entry.pending) tell('onSinkRefused', { sink: body.sink, sourceId: entry.source })
  }

  function streamSinkFailed(sink, entry, reason, message) {
    tell('onStreamSinkFailed', {
      sink,
      sourceId: entry.source,
      reason,
      message: typeof message === 'string' ? message : null
    })
  }

  // video_sink_failed: the picture is not received here any more. Its sink stays added (its
  // claim on its mid and SSRCs too) until it is removed.
  function onVideoSinkFailed(body) {
    const entry = Number.isInteger(body?.sink) ? sinkEntries.get(body.sink) : null
    if (!entry?.stream || entry.failed) return
    entry.failed = typeof body.reason === 'string' ? body.reason : 'unknown'
    if (!entry.pending) streamSinkFailed(body.sink, entry, entry.failed, body.message)
  }

  // ---- keys --------------------------------------------------------------------------------

  // Gives the process the newest sending key, unless it has it (open_voice carried one).
  const giveKey = () => {
    if (closed || !session || !latestKey) return
    if (
      lastKey &&
      lastKey.format === latestKey.format &&
      lastKey.epoch === latestKey.epoch &&
      lastKey.key === latestKey.key
    ) {
      return
    }
    lastKey = latestKey
    session.setKey(lastKey).catch(() => {
      // The message names a field only. The process gone is the failure signal's.
      log.warn('[nativeVoiceCall] The sending key was not taken')
    })
  }
  // The mute the process must hold: the user's, or muted while there is no key.
  const writeMuted = () => {
    if (closed || !session) return
    session.setMuted(sendMuted()).catch(() => {})
  }
  const onEngineKey = (change) => {
    if (closed || aborted) return
    if (change?.type === 'engine-key-changed') {
      // Kept while the process is not written to yet, given once it is.
      latestKey = { format: change.format, epoch: change.epoch, key: change.key }
      const wasKeyless = noKey
      noKey = false
      giveKey()
      if (wasKeyless) {
        // The key first, then the user's own mute again.
        writeMuted()
        reportSpeaking()
        for (const resolve of [...keyWaiters]) resolve()
        keyWaiters.clear()
      }
    }
    // No key at all (a move between groups, a commit that removes us): what the process has is
    // one the others may no longer hold or that a removed member still holds, so it sends
    // nothing until the next key.
    else if (change?.type === 'engine-key-lost') {
      log.log('[nativeVoiceCall] The sending key is gone; nothing is sent until the next')
      noKey = true
      latestKey = null
      lastKey = null
      writeMuted()
      reportSpeaking()
    }
  }
  // Resolves once there is a sending key (at once while there is one).
  const waitForKey = () =>
    noKey ? new Promise((resolve) => keyWaiters.add(resolve)) : Promise.resolve()

  const forwardReceiveKey = (change) => {
    let done
    if (change?.type === 'add') {
      done = session.recvKey({
        sender: change.sender,
        format: change.format,
        epoch: change.epoch,
        key: change.key
      })
    } else if (change?.type === 'remove') {
      done = session.recvKeyRemove({ sender: change.sender, epoch: change.epoch })
    } else if (change?.type === 'remove-all') {
      done = session.recvKeyRemove({})
    } else {
      return
    }
    done.catch((err) =>
      log.warn('[nativeVoiceCall] A receive key change was refused:', err?.message)
    )
  }
  const onReceiveKey = (change) => {
    if (closed || aborted) return
    if (!session) {
      keyBacklog.push(change)
      return
    }
    forwardReceiveKey(change)
  }

  // Registers an engine for our sending key, waiting while the worker sends under none yet.
  async function registerEngine() {
    const deadline = Date.now() + keyWaitMs
    for (;;) {
      check()
      try {
        const registered = await e2ee.engineKey(onEngineKey)
        engines.add(registered.engine)
        if (aborted || closed || !isActive()) {
          release(registered.engine)
          throw superseded()
        }
        return registered
      } catch (err) {
        if (err?.code !== 'E2EE_NO_ENGINE_KEY' || !/not-sending/.test(err?.message ?? '')) {
          throw err
        }
      }
      const left = deadline - Date.now()
      if (left <= 0) throw new Error('the encryption group gave no sending key in time')
      // Asked again at the next change of the worker's state, or once the time is up.
      await new Promise((resolve) => {
        const timer = timers.setTimeout(done, left)
        const off = e2ee.onStatusChange(done)
        function done() {
          abortWaiters.delete(done)
          timers.clearTimeout(timer)
          off?.()
          resolve()
        }
        abortWaiters.add(done)
      })
    }
  }
  const abortWaiters = new Set()

  function release(engine) {
    if (!engines.delete(engine)) return
    try {
      e2ee.releaseEngineKey(engine)
    } catch {
      // A worker that is gone holds nothing.
    }
  }

  // ---- transports and ICE ------------------------------------------------------------------

  function onIceState(body) {
    const which = body?.transport
    const state = transports[which]
    if (!state || closed) return
    if (isUp(body.state)) {
      state.up = true
      state.wasUp = true
      timers.clearTimeout(state.grace)
      state.grace = null
      if (which === 'send' && state.connected) connectWait?.resolve()
      tell('onStateChange')
      return
    }
    const wasUp = state.up
    state.up = false
    if (wasUp) tell('onStateChange')
    if (!live || failure) return
    if (body.state === 'failed') {
      restartIce(which, `the native ${which} transport failed`)
    } else if (body.state === 'disconnected' && state.wasUp && state.grace == null) {
      state.grace = timers.setTimeout(() => {
        state.grace = null
        if (!state.up) restartIce(which, `the native ${which} transport stayed disconnected`)
      }, iceGraceMs)
    }
  }

  function onConnected(body) {
    const state = transports[body?.transport]
    if (!state || closed) return
    state.connected = true
    // `connected` means the path is up, whatever ice_state said before.
    state.up = true
    state.wasUp = true
    if (body.transport === 'send') connectWait?.resolve()
    if (live && transports.receive.connected) clearDeadline()
    tell('onStateChange')
  }

  function restartIce(which, reason) {
    const state = transports[which]
    const id = transportId(which)
    if (!live || closed || failure || id == null || state.restart != null) return
    if (!node.canSignal()) {
      state.pending = true
      return
    }
    state.pending = false
    log.warn(`[nativeVoiceCall] ${reason}; restarting its ICE`)
    state.restart = timers.setTimeout(() => {
      state.restart = null
      if (closed || failure || state.up) return
      if (!node.canSignal()) {
        state.pending = true
        return
      }
      tell('onIceFailed', which)
    }, iceRestartTimeoutMs)
    Promise.resolve()
      .then(() => node.restartIce(id))
      .then((iceParameters) => {
        if (closed || failure || transportId(which) !== id) return
        return session.restartIce({ transport: which, ice_parameters: iceParameters })
      })
      .catch((err) =>
        log.warn(`[nativeVoiceCall] ICE restart of the ${which} transport:`, err?.message ?? err)
      )
  }

  function onIceRestart(body) {
    const state = transports[body?.transport]
    if (!state || closed || failure) return
    if (body.outcome === 'connected') {
      clearTransportTimers(state)
    } else if (body.outcome === 'failed') {
      clearTransportTimers(state)
      tell('onIceFailed', body.transport)
    }
  }

  function closeTransport(id) {
    if (id == null) return
    try {
      node.closeTransport(id)
    } catch (err) {
      log.warn('[nativeVoiceCall] Closing a transport:', err?.message ?? err)
    }
  }

  function waitSendConnected() {
    const state = transports.send
    if (state.connected && state.up) return Promise.resolve()
    return new Promise((resolve, reject) => {
      const timer = timers.setTimeout(
        () => finish(new Error('the native send transport did not connect in time')),
        connectTimeoutMs
      )
      const finish = (error) => {
        if (connectWait !== wait) return
        connectWait = null
        timers.clearTimeout(timer)
        if (error) reject(error)
        else resolve()
      }
      const wait = { resolve: () => finish(null), reject: (error) => finish(error) }
      connectWait = wait
    })
  }

  // ---- the process -------------------------------------------------------------------------

  function subscribe(handle) {
    if (aborted || closed || timedOut) return
    session = handle
    offs.push(
      handle.on('ice_state', onIceState),
      handle.on('connected', onConnected),
      handle.on('ice_restart', onIceRestart),
      handle.on('mic_speaking', (body) => {
        if (micDeviceLost) return
        speaking.sound = body?.sound === true
        speaking.talking = body?.talking === true
        reportSpeaking()
      }),
      handle.on('mic_level', () => {
        micLevelAt = now()
        inputLost = false
      }),
      handle.on('mic_device', (body) => {
        inputLost = body?.state === 'lost'
        if (body?.state === 'lost') micDeviceLost = true
        else if (body?.state === 'open') micDeviceLost = false
        // Nothing is captured while the input is lost: nobody speaks until mic_speaking says so
        // again.
        if (inputLost && (speaking.sound || speaking.talking)) {
          speaking.sound = false
          speaking.talking = false
          reportSpeaking()
        }
      }),
      handle.on('error', onSinkError),
      handle.on('video_sink_failed', onVideoSinkFailed),
      handle.on('video_sink_opened', (body) => {
        if (Number.isInteger(body?.sink) && sinkEntries.has(body.sink)) {
          tell('onVideoSinkOpened', { ...body })
        }
      }),
      handle.on('remote_talking', (body) => {
        if (body?.client == null) return
        tell('onRemoteTalking', { client: String(body.client), talking: body.talking === true })
      }),
      // The output lost and back is the process's to mend (it plays on the default meanwhile):
      // told, never a failure.
      handle.on('speaker_device', (body) => {
        speakerDevice = {
          state: body?.state ?? null,
          id: body?.id ?? null,
          name: body?.name ?? null
        }
        tell('onSpeakerDevice', { ...speakerDevice })
      })
    )
    // Written after open_voice, in the order they came.
    const backlog = keyBacklog
    keyBacklog = []
    for (const change of backlog) forwardReceiveKey(change)
    // A sending key that changed since open_voice was made.
    giveKey()
  }

  // Closes everything this call made. `keepSource`: the send transport and the source on it
  // stay at the node until closeSource (a Chromium source replacing it first).
  // Lets go of every key: the registrations released, the strings held dropped.
  function releaseKeys() {
    for (const engine of [...engines]) release(engine)
    if (receiveEngine != null) {
      try {
        e2ee.releaseReceiveKeys(receiveEngine)
      } catch {
        // A worker that is gone holds nothing.
      }
      receiveEngine = null
    }
    keyBacklog = []
    latestKey = null
    lastKey = null
  }

  function teardown({ keepSource = false } = {}) {
    if (!closed) {
      closed = true
      clearDeadline()
      for (const state of Object.values(transports)) clearTransportTimers(state)
      connectWait?.reject(new Error('native voice was closed'))
      for (const done of [...abortWaiters]) done()
      for (const off of offs.splice(0)) off?.()
      releaseKeys()
      stopOpen.abort()
      session?.close().catch(() => {})
      closeTransport(receiveId)
      receiveId = null
      closeTransport(pendingSendId)
      pendingSendId = null
    }
    if (!keepSource) closeSendSide()
  }

  function closeSendSide() {
    if (sourceId != null) {
      try {
        node.closeSource(sourceId)
      } catch (err) {
        log.warn('[nativeVoiceCall] Closing the source:', err?.message ?? err)
      }
      sourceId = null
    }
    closeTransport(sendId)
    sendId = null
  }

  // ---- open --------------------------------------------------------------------------------

  // One deadline for the whole open. Before CreateSource it gives the open up; from then on (and
  // once live) it asks only that the receive transport connected, else the call failed: by the
  // later of the deadline and the receive transport's own allowance.
  function clearDeadline() {
    timers.clearTimeout(deadlineTimer)
    deadlineTimer = null
    timers.clearTimeout(receiveTimer)
    receiveTimer = null
  }
  function onDeadline() {
    deadlineTimer = null
    if (closed) return
    if (!live && !committing) {
      timedOut = true
      log.warn(`[nativeVoiceCall] The open did not go live within ${openDeadlineMs} ms`)
      stopOpening(deadlineError())
      return
    }
    deadlinePassed = true
    checkReceive()
  }
  function onReceiveAllowance() {
    receiveTimer = null
    receiveAllowancePassed = true
    checkReceive()
  }
  function checkReceive() {
    if (closed || !deadlinePassed || !receiveAllowancePassed) return
    if (!transports.receive.connected) fail('receive-not-connected')
  }

  async function open() {
    deadlineTimer = timers.setTimeout(onDeadline, openDeadlineMs)
    check()
    // Both settled before going on, so one made while the other was refused is closed too.
    const creating = Promise.allSettled([
      node.createTransport('Send'),
      node.createTransport('Receive')
    ])
    let made
    try {
      made = await guard(creating)
    } catch (err) {
      // Given up before the node answered: what it makes is closed once it does.
      creating.then((results) => {
        for (const result of results) {
          if (result.status === 'fulfilled') closeTransport(result.value?.id)
        }
      })
      throw err
    }
    const [sent, received] = made
    const send = sent.status === 'fulfilled' ? sent.value : null
    const receive = received.status === 'fulfilled' ? received.value : null
    sendId = send?.id ?? null
    receiveId = receive?.id ?? null
    if (sent.status === 'rejected') throw sent.reason
    if (received.status === 'rejected') throw received.reason
    check()
    if (!send?.parameters || !receive?.parameters) {
      throw new Error('the voice node sent no transport parameters')
    }

    const key = await registerEngine()
    latestKey = { format: key.format, epoch: key.epoch, key: key.key }
    check()

    const registered = await e2ee.receiveKeys(onReceiveKey)
    receiveEngine = registered?.engine ?? null
    check()
    // A key withdrawn meanwhile is not opened with: the next one, within the deadline.
    await guard(waitForKey())
    check()

    const openedMuted = sendMuted()
    const opened = voice.openCall(
      {
        router_rtp_capabilities: node.routerCapabilities(),
        send: {
          transport: send.parameters,
          // The newest key (it may have changed since the registration), our kid and counter.
          e2ee: {
            ...latestKey,
            kid: key.kid,
            counter: key.counter,
            source: { tag: MIC_SOURCE_TAG }
          },
          opus: current.opus
        },
        receive: { transport: receive.parameters },
        input: current.input,
        output: current.output,
        settings: current.settings,
        volume: current.volume,
        muted: openedMuted,
        deafened: deafened === true,
        video: false
      },
      {
        onSession: subscribe,
        signal: stopOpen.signal,
        // Pictures here only where this sidecar hands them out; its voice either way.
        video: (hello) => {
          openedVideo = video === true && hello?.video?.surfaces === true
          return openedVideo
        }
      }
    )
    // Settled by the race below or not at all: a given-up open still rejects.
    opened.catch(() => {})
    lastKey = latestKey
    const handle = await guard(opened)
    if (aborted || closed) throw superseded()
    handle.onFailure((reason) => fail(reason))
    check()
    // Muted while it opened, or the key gone meanwhile.
    if (sendMuted() !== openedMuted) await handle.setMuted(sendMuted())

    const sendDtls = dtls(handle.opened?.send?.dtls_parameters)
    const receiveDtls = dtls(handle.opened?.receive?.dtls_parameters)
    const connecting = Promise.all([
      node.connectTransport(sendId, sendDtls),
      node.connectTransport(receiveId, receiveDtls)
    ])
    receiveTimer = timers.setTimeout(onReceiveAllowance, receiveConnectMs)
    await guard(connecting)
    check()
    await waitSendConnected()
    check()
    // Not live under a key that was withdrawn: the next one, within the deadline.
    await guard(waitForKey())
    check()

    committing = true
    sourceId = await node.createMicSource(sendId, handle.opened?.send?.rtp_parameters, replaces)
    // From here the source is on the node, so a failure is the live one.
    live = true
    if (transports.receive.connected) clearDeadline()
    if (aborted || closed || !isActive()) throw superseded()
    if (failure) {
      const reason = failure
      failure = null
      // The receive transport may have connected since it was found not connected.
      if (reason !== 'receive-not-connected' || !transports.receive.connected) fail(reason)
    }
    if (!failure) {
      handle.start().then((written) => {
        if (!written) fail('start-not-written')
      })
    }
    return call
  }

  // ---- profile change ----------------------------------------------------------------------

  // The settings changes of this call, in a row (see applySettings).
  let applyTurn = Promise.resolve()

  // A new send transport with a new engine, set_profile, the new transport connected, the new
  // source replacing the old one, start; then the old transport closed and its engine released.
  async function changeProfile(opus) {
    const oldSend = sendId
    const oldEngines = [...engines]
    try {
      const made = await node.createTransport('Send')
      pendingSendId = made?.id ?? null
      if (closed || failure) throw new Error('the call ended')
      if (!made?.parameters) throw new Error('the voice node sent no transport parameters')
      const key = await registerEngine()
      if (closed || failure) throw new Error('the call ended')
      // From the request on, the process's "send" events are the new transport's.
      Object.assign(transports.send, { up: false, connected: false, wasUp: false, pending: false })
      clearTransportTimers(transports.send)
      profileSendId = pendingSendId
      const answer = await session.setProfile({
        opus,
        transport: made.parameters,
        e2ee: {
          format: key.format,
          epoch: key.epoch,
          key: key.key,
          kid: key.kid,
          counter: key.counter,
          source: { tag: MIC_SOURCE_TAG }
        }
      })
      if (closed || failure) throw new Error('the call ended')
      await node.connectTransport(pendingSendId, dtls(answer?.dtls_parameters))
      await waitSendConnected()
      if (closed || failure) throw new Error('the call ended')
      const replacement = await node.createMicSource(
        pendingSendId,
        answer?.rtp_parameters,
        sourceId
      )
      // The new source is the microphone at the node now; the old one went with the swap.
      sourceId = replacement
      sendId = pendingSendId
      pendingSendId = null
      profileSendId = null
      current = { ...current, opus }
      const written = await session.start()
      closeTransport(oldSend)
      for (const old of oldEngines) release(old)
      if (!written) throw new Error('start was not written')
    } catch (err) {
      profileSendId = null
      if (closed) return
      // Not committed: the new transport goes, and the call keeps the old one and its source
      // until Chromium replaces it. Every engine goes with the call.
      if (pendingSendId != null) {
        closeTransport(pendingSendId)
        pendingSendId = null
      }
      log.warn('[nativeVoiceCall] The profile change failed:', err?.message ?? err)
      fail('profile-change-failed')
    }
  }

  // ---- the call's interface ----------------------------------------------------------------

  const usable = () => live && !closed && !failure && session != null

  // A picture's or a stream's sound's sink: CreateSink on the receive transport, `add(sink)`
  // (add_video_sink or add_sink, resolving whether it was written), and with `resume` the
  // sink's ConfigureSink. A refusal, or a failure of the sink, that came while it was received
  // rejects with `nativeRefused`; the call no longer able to take it (failed, its process gone,
  // or not live) with `callUnusable`; anything else that ends it rejects as receiveMic's does.
  async function receiveStream({ source, onSink, gone, add, resume = false }) {
    const unusable = (message) => Object.assign(new Error(message), { callUnusable: true })
    if (!usable() || receiveId == null) throw unusable('the native call is not live')
    const sink = await node.createSink(receiveId, source)
    onSink(sink.node)
    let added = false
    const entry = { source, pending: true, refused: false, stream: true, failed: null }
    const discard = () => {
      sinkEntries.delete(sink.node)
      if (added && !entry.refused && usable()) session.removeSink(sink.node).catch(() => {})
      node.closeNode(sink.node)
    }
    const wentError = () =>
      Object.assign(new Error(`source ${source} or its sink went`), {
        sourceGone: gone(),
        callUnusable: !usable()
      })
    if (!usable() || gone()) {
      discard()
      throw wentError()
    }
    sinkEntries.set(sink.node, entry)
    let written = false
    try {
      written = await add(sink)
    } catch (err) {
      // A body the process would not take: the stream goes the app's own way.
      discard()
      throw Object.assign(new Error(err?.message ?? String(err)), { nativeRefused: true })
    }
    added = written
    if (!written) {
      discard()
      throw unusable('the sink was not written to the voice process')
    }
    if (resume) {
      try {
        await node.resumeSink(sink.node)
      } catch (err) {
        discard()
        throw err
      }
    }
    entry.pending = false
    if (entry.refused || entry.failed) {
      const what = entry.refused ? 'refused' : `failed (${entry.failed})`
      discard()
      throw Object.assign(new Error(`the voice process ${what} sink ${sink.node}`), {
        nativeRefused: true
      })
    }
    if (!usable() || gone()) {
      discard()
      throw wentError()
    }
    return sink
  }

  const writeOrFail = (promise, reason) =>
    promise.then(
      (written) => written,
      (err) => {
        // Refused before it was written: a value the process does not take. The rule is to use
        // the app's own path, not something close to what was asked.
        log.warn(`[nativeVoiceCall] ${err?.message ?? err}`)
        fail(reason)
        return false
      }
    )

  call = {
    get session() {
      return session
    },
    get sourceId() {
      return sourceId
    },
    get live() {
      return live && !closed && !failure
    },
    // The reason of a failure that came, else null.
    get failed() {
      return failure
    },
    get sendConnected() {
      return transports.send.connected && transports.send.up
    },
    get receiveConnected() {
      return transports.receive.connected && transports.receive.up
    },
    // The settings the process runs with now (nativeVoiceSettingsFor's shape).
    get settings() {
      return current
    },
    // The decisions as told to onSpeaking (no sound while there is no key).
    get speaking() {
      return reportedSpeaking()
    },
    // Whether nothing is sent for want of a sending key.
    get keyless() {
      return noKey
    },
    get monitor() {
      return monitor
    },
    // The output the process last said it plays on (speaker_device), or null.
    get speakerDevice() {
      return speakerDevice ? { ...speakerDevice } : null
    },
    // Live, and the microphone's transport connected.
    ready() {
      return call.live && call.sendConnected
    },
    setMuted(next) {
      silenced = next === true
      if (!usable()) return Promise.resolve(false)
      return session.setMuted(sendMuted()).catch(() => false)
    },
    // Test Mic in a call: the processed microphone played here, nothing sent.
    setMonitor(on) {
      monitor = on === true
      if (!usable()) return Promise.resolve(false)
      return session.setMonitor(monitor).catch(() => false)
    },
    setGateThreshold(value) {
      const threshold = Number(value)
      if (!Number.isFinite(threshold) || !usable()) return Promise.resolve(false)
      const gate_threshold = clamp(threshold, 0, 100)
      if (current.settings.gate_threshold === gate_threshold) return Promise.resolve(true)
      current = { ...current, settings: { ...current.settings, gate_threshold } }
      return writeOrFail(session.setMic({ gate_threshold }), 'settings-not-taken')
    },
    // { input, output }: either a device id or 'default'; a side left out is unchanged.
    setDevices({ input, output } = {}) {
      if (!usable()) return Promise.resolve(false)
      const devices = {}
      if (input !== undefined && deviceOf(input) !== current.input) devices.input = deviceOf(input)
      if (output !== undefined && deviceOf(output) !== current.output) {
        devices.output = deviceOf(output)
      }
      if (Object.keys(devices).length === 0) return Promise.resolve(true)
      current = { ...current, ...devices }
      return session.setDevices(devices).catch(() => false)
    },
    // A change of the app's microphone settings: the chain's settings without a new source,
    // the devices, and the profile on a new transport with a new source replacing the old one.
    // One change at a time: a profile change is only in `current` once it is done, so a second
    // change that started meanwhile would see the same difference and change the profile again.
    applySettings(nextMicSettings) {
      const turn = applyTurn.then(async () => {
        if (!usable()) return
        const next = nativeVoiceSettingsFor(nextMicSettings)
        const changes = nativeSettingsChanges(current, next)
        if (changes.mic) {
          current = { ...current, settings: next.settings }
          const written = await writeOrFail(session.setMic(changes.mic), 'settings-not-taken')
          if (!written) return
        }
        if (changes.devices) await call.setDevices(changes.devices)
        if (changes.opus) await changeProfile(changes.opus)
      })
      applyTurn = turn.catch(() => {})
      return turn
    },
    // Silence once the input was lost or no mic_level came for meterStaleMs; live again with the
    // next one.
    meter() {
      const stale = inputLost || micLevelAt == null || now() - micLevelAt > meterStaleMs
      return nativeMeterReading(session?.lastMicLevel, current.settings.gate, { stale })
    },
    // One person's volume (0 to 2) and mute for us, on every sink of theirs (set_stream).
    setStream({ client, gain, muted }) {
      if (!usable()) return Promise.resolve(false)
      return session.setStream({ client, gain, muted })
    },
    // The output volume (0 to 2) and deafen (set_output).
    setOutput({ volume, deafened }) {
      if (!usable()) return Promise.resolve(false)
      return session.setOutput({ volume, deafened })
    },
    // Receives a remote microphone on the receive transport: CreateSink naming it, add_sink
    // written before ConfigureSink resumes the sink, with the person's volume and mute for us
    // (`gain` 0 to 2, `muted`). `onSink(sinkNode)` as soon as the node named the sink (so a
    // Closed for it can be matched); `gone()` whether the sink or its source went meanwhile.
    // Resolves with the sink's node; rejects with the sink closed.
    async receiveMic({
      sourceId: source,
      clientId,
      gain = 1,
      muted = false,
      onSink = () => {},
      gone = () => false
    }) {
      if (!usable() || receiveId == null) throw new Error('the native call is not live')
      const sink = await node.createSink(receiveId, source)
      onSink(sink.node)
      let added = false
      const entry = { source, pending: true, refused: false }
      const discard = () => {
        sinkEntries.delete(sink.node)
        if (added && !entry.refused && usable()) session.removeSink(sink.node).catch(() => {})
        node.closeNode(sink.node)
      }
      if (!usable() || gone()) {
        discard()
        throw Object.assign(new Error(`source ${source} or its sink went`), { sourceGone: gone() })
      }
      let written = false
      sinkEntries.set(sink.node, entry)
      try {
        written = await session.addSink({
          sink: sink.node,
          client: clientId,
          kind: 'microphone',
          rtp_parameters: sink.rtp_parameters,
          gain: Number.isFinite(Number(gain)) ? clamp(Number(gain), 0, 2) : 1,
          muted: muted === true
        })
      } catch (err) {
        discard()
        throw err
      }
      added = written
      if (!written) {
        discard()
        throw new Error('add_sink was not written')
      }
      try {
        await node.resumeSink(sink.node)
      } catch (err) {
        discard()
        throw err
      }
      entry.pending = false
      if (entry.refused) {
        // Refused while it was made: closed here, and made again by the caller's retry.
        discard()
        throw new Error('add_sink was refused')
      }
      if (!usable() || gone()) {
        discard()
        throw Object.assign(new Error(`source ${source} or its sink went`), { sourceGone: gone() })
      }
      return sink.node
    },
    // What the call receives pictures with: hello.video of a call opened with video, else null.
    get video() {
      return openedVideo ? (session?.hello?.video ?? null) : null
    },
    // Receives a remote picture (`kind` 'webcam' or 'stream', the latter with its `streamKey`) on
    // the receive transport: CreateSink naming it, then add_video_sink. The sink stays paused at
    // the node: its view role resumes it (ConfigureSink), always after add_video_sink was
    // written. `onSink` and `gone` as receiveMic's. Resolves with the Sink answer ({ node,
    // rtp_parameters }); rejects with the sink closed, `nativeRefused` set when the process
    // refused it or failed it at once (the caller moves the stream).
    async receiveVideo({
      sourceId: source,
      clientId,
      kind,
      streamKey = null,
      onSink = () => {},
      gone = () => false
    }) {
      return receiveStream({
        source,
        onSink,
        gone,
        add: (sink) =>
          session.addVideoSink({
            sink: sink.node,
            client: clientId,
            kind,
            ...(kind === 'stream' ? { stream_key: streamKey } : {}),
            rtp_parameters: sink.rtp_parameters
          })
      })
    },
    // Receives a stream's sound (a share's) on the receive transport: CreateSink, add_sink of kind
    // 'stream_audio' with its stream key and its volume and mute for us (`gain` 0 to 2, `muted`),
    // then ConfigureSink resumes it. As receiveVideo otherwise.
    async receiveStreamAudio({
      sourceId: source,
      clientId,
      streamKey,
      gain = 1,
      muted = false,
      onSink = () => {},
      gone = () => false
    }) {
      return receiveStream({
        source,
        onSink,
        gone,
        resume: true,
        add: (sink) =>
          session.addSink({
            sink: sink.node,
            client: clientId,
            kind: 'stream_audio',
            stream_key: streamKey,
            rtp_parameters: sink.rtp_parameters,
            gain: Number.isFinite(Number(gain)) ? clamp(Number(gain), 0, 2) : 1,
            muted: muted === true
          })
      })
    },
    // Stops receiving a sink of any kind: remove_sink (not for one the process refused), and the
    // sink closed at the node when we let it go (not when the node closed it).
    releaseSink(sinkNode, { closeSink = false } = {}) {
      sinkEntries.delete(sinkNode)
      if (usable() && !refusedSinks.has(sinkNode)) session.removeSink(sinkNode).catch(() => {})
      if (closeSink) node.closeNode(sinkNode)
    },
    releaseMic(sinkNode, options) {
      call.releaseSink(sinkNode, options)
    },
    // A stream's sound's volume (0 to 2) and mute for us (set_sink_audio).
    setSinkAudio({ sink, gain, muted }) {
      if (!usable()) return Promise.resolve(false)
      return session.setSinkAudio({ sink, gain, muted })
    },
    // The stream bus's gain (0 to 1) to reach over `ramp_ms` (set_stream_bus).
    setStreamBus({ gain, ramp_ms: rampMs }) {
      if (!usable()) return Promise.resolve(false)
      return session.setStreamBus({ gain, ramp_ms: rampMs })
    },
    // Both transports' ICE restarted (the network came back).
    restartIce(reason) {
      for (const which of ['send', 'receive']) {
        if (transports[which].wasUp) restartIce(which, reason)
      }
    },
    // The voice socket is back: restarts that had to wait for it.
    afterResume() {
      for (const which of ['send', 'receive']) {
        const state = transports[which]
        if (!state.pending) continue
        state.pending = false
        restartIce(which, 'deferred until the resume')
      }
    },
    close: teardown,
    // After close({ keepSource: true }): the send transport and its source.
    closeSource: closeSendSide
  }

  let aborter = null
  const result = open().catch((err) => {
    teardown()
    if (aborted) throw superseded()
    throw timedOut ? deadlineError() : err
  })
  aborter = () => {
    if (live || closed) return
    aborted = true
    // Reaches an open whose process is still starting too: nothing more is written to it, and
    // the window's slot is free at once.
    stopOpening(superseded())
    releaseKeys()
  }
  return {
    result,
    setMuted(next) {
      silenced = next === true
      if (session && !closed) session.setMuted(sendMuted()).catch(() => {})
    },
    abort: () => aborter?.()
  }
}
