// The native media engine's voice process, from the renderer: a pylon-media-host the main
// process runs for this window (main/voiceHost.js) that carries the voice of a call (the
// microphone and its chain, sent on a send transport of its own; the others' microphones,
// received on a receive transport of its own, decrypted, mixed and played), or, with no call,
// the microphone alone for the settings' meter and Test Mic (the preview). Its protocol is the
// "Voice" part of native/media-engine/PROTOCOL.md; every request there is a function here and
// every message an event.
//
// This knows nothing of the voice socket: callers create the transports and sinks at the node
// and pass their parameters in, and forward what comes out (voice_opened's, profile_set's) to
// the node themselves.
//
// One voice process per window at a time. A call that starts while a preview runs closes the
// preview's process and starts its own; a preview cannot start while a call is open (in a call
// the meter reads the call's mic_level and Test Mic is set_monitor). After a call a new preview
// is a new process.
//
// Opening is all or nothing: native voice off, no sidecar, a sidecar without voice, a value the
// sidecar's hello lists do not have, a refused or failed open all end in the one rejected
// promise, with nothing left running. Once open, a session fails at most once, by its failure
// signal (onFailure): the process exited, a fatal error, `closed`, or no `stats` for
// STATS_STALL_MS. Devices that come and go and errors that are not fatal never fail it.
//
// What is written carries our sending key and the others' receive keys: no request, nor any
// part of one, is logged or put in an error here.

export const STATS_STALL_MS = 5_000
// How long voice_opened, voice_preview_opened and profile_set may take.
export const ANSWER_TIMEOUT_MS = 10_000
// The sidecar answers `devices` within 5 s; one more second for the way there and back.
export const DEVICES_TIMEOUT_MS = 6_000

// Every message a voice process sends (PROTOCOL.md, "Voice: sidecar to host"), and `exit`,
// main's word that the process is gone ({ code, signal }).
export const NATIVE_VOICE_EVENTS = Object.freeze([
  'voice_opened',
  'voice_preview_opened',
  'devices',
  'devices_changed',
  'mic_level',
  'mic_speaking',
  'mic_device',
  'speaker_device',
  'remote_talking',
  'video_sink_opened',
  'video_sink_failed',
  'profile_set',
  'ice_restart',
  'ice_state',
  'connected',
  'stats',
  'error',
  'closed',
  'exit'
])
const EVENT_NAMES = new Set(NATIVE_VOICE_EVENTS)

// The requests that are answered, and their answers.
const ANSWERS = Object.freeze({
  open_voice: 'voice_opened',
  open_voice_preview: 'voice_preview_opened',
  devices: 'devices',
  set_profile: 'profile_set'
})

// The source tag of a Microphone in the frame's AAD (e2ee/index.js, SOURCE_TAG).
const MIC_SOURCE_TAG = 1
const MAX_CLIENT_ID = 2n ** 64n - 1n
const MAX_SINK = 2 ** 32 - 1
const BASE64_16_BYTES = /^[A-Za-z0-9+/]{22}==$/
// The kinds of source an audio sink and a video sink receive, the plain one first and the one
// that has a stream key second (PROTOCOL.md, `add_sink` and `add_video_sink`).
const AUDIO_SINK_KINDS = Object.freeze(['microphone', 'stream_audio'])
const VIDEO_SINK_KINDS = Object.freeze(['webcam', 'stream'])

// ---- request bodies ------------------------------------------------------------------------
// Each takes the request's fields as PROTOCOL.md names them and returns the body written: only
// those fields, the required ones checked, client ids as decimal strings. A field that does not
// fit throws `<request>: <field> ...`, never with its value.

const isObject = (value) => value != null && typeof value === 'object' && !Array.isArray(value)

function refuse(request, what) {
  throw new Error(`${request}: ${what}`)
}

// A client's snowflake as the decimal string the protocol takes, from a string of digits, a
// bigint or a safe integer; null for anything else, or out of 0 to 2^64 - 1.
export function clientIdString(value) {
  let id = null
  if (typeof value === 'bigint') id = value
  else if (typeof value === 'number' && Number.isSafeInteger(value)) id = BigInt(value)
  else if (typeof value === 'string' && /^\d{1,20}$/.test(value)) id = BigInt(value)
  return id != null && id >= 0n && id <= MAX_CLIENT_ID ? id.toString() : null
}

function clientField(request, field, value) {
  const id = clientIdString(value)
  if (id == null) refuse(request, `${field} is not a client id`)
  return id
}

function boolField(request, field, value) {
  if (typeof value !== 'boolean') refuse(request, `${field} is not a boolean`)
  return value
}

function numberField(request, field, value, min, max) {
  if (typeof value !== 'number' || !Number.isFinite(value) || value < min || value > max) {
    refuse(request, `${field} is not a number from ${min} to ${max}`)
  }
  return value
}

function integerField(request, field, value, min, max) {
  if (!Number.isInteger(value) || value < min || value > max) {
    refuse(request, `${field} is not an integer from ${min} to ${max}`)
  }
  return value
}

function stringField(request, field, value) {
  if (typeof value !== 'string' || value === '') refuse(request, `${field} is not a string`)
  return value
}

function objectField(request, field, value) {
  if (!isObject(value)) refuse(request, `${field} is not an object`)
  return value
}

function keyField(request, field, value) {
  if (typeof value !== 'string' || !BASE64_16_BYTES.test(value)) {
    refuse(request, `${field} is not base64 of 16 bytes`)
  }
  return value
}

// `{ device }` from `{ device: "default" | id }` or the string itself.
function deviceField(request, field, value) {
  const device = typeof value === 'string' ? value : isObject(value) ? value.device : undefined
  if (typeof device !== 'string' || device === '') refuse(request, `${field} is not a device`)
  return { device }
}

const SETTINGS = Object.freeze({
  echo_cancellation: (request, field, value) => boolField(request, field, value),
  echo_reference: (request, field, value) => stringField(request, field, value),
  noise_suppression: (request, field, value) => stringField(request, field, value),
  gain_control: (request, field, value) => boolField(request, field, value),
  gate: (request, field, value) => boolField(request, field, value),
  gate_threshold: (request, field, value) => numberField(request, field, value, 0, 100)
})

// The chain's settings: every one with `all` (open_voice, open_voice_preview), any of them
// otherwise (set_mic). A field that is not a setting is refused, so a misspelt one is not
// dropped unnoticed.
function settingsFields(request, prefix, fields, { all }) {
  if (!isObject(fields)) refuse(request, `${prefix || 'the settings'} is not an object`)
  for (const name of Object.keys(fields)) {
    if (!(name in SETTINGS) && fields[name] !== undefined) {
      // Named only when it is letters and underscores, as the sidecar names an unknown message.
      const said = /^[A-Za-z_]{1,40}$/.test(name) ? name : 'a field'
      refuse(request, `${prefix}${said} is not a setting`)
    }
  }
  const out = {}
  for (const [name, check] of Object.entries(SETTINGS)) {
    if (fields[name] === undefined) {
      if (all) refuse(request, `${prefix}${name} is missing`)
      continue
    }
    out[name] = check(request, `${prefix}${name}`, fields[name])
  }
  return out
}

// The microphone's frame encryption: open.e2ee's fields bound as the microphone (tag 1, no
// stream key), or null.
function micE2ee(request, field, value) {
  if (value === null) return null
  if (!isObject(value)) refuse(request, `${field} is not an object or null`)
  const { source } = value
  if (source != null) {
    if (!isObject(source) || source.tag !== MIC_SOURCE_TAG || source.stream_key != null) {
      refuse(request, `${field}.source is not the microphone's`)
    }
  }
  return {
    format: integerField(request, `${field}.format`, value.format, 1, 255),
    epoch: integerField(request, `${field}.epoch`, value.epoch, 0, 255),
    key: keyField(request, `${field}.key`, value.key),
    kid: integerField(request, `${field}.kid`, value.kid, 1, 255),
    counter: integerField(request, `${field}.counter`, value.counter, 0, 2 ** 32 - 1),
    source: { tag: MIC_SOURCE_TAG }
  }
}

//   router_rtp_capabilities  the router's, untouched
//   send      { transport (untouched), e2ee (object or null), opus }
//   receive   { transport (untouched) }
//   input, output  { device } or the device string
//   settings  every field of the chain's settings
//   volume    optional, 0 to 2
//   muted, deafened  required
//   video     required: whether this call receives pictures here (openCall's `video` option
//             may decide it from the sidecar's hello instead)
export function openVoiceBody(params) {
  const request = 'open_voice'
  objectField(request, 'the request', params)
  const send = objectField(request, 'send', params.send)
  const receive = objectField(request, 'receive', params.receive)
  if (send.e2ee === undefined) refuse(request, 'send.e2ee is missing')
  const body = {
    router_rtp_capabilities: objectField(
      request,
      'router_rtp_capabilities',
      params.router_rtp_capabilities
    ),
    send: {
      transport: objectField(request, 'send.transport', send.transport),
      e2ee: micE2ee(request, 'send.e2ee', send.e2ee),
      opus: stringField(request, 'send.opus', send.opus)
    },
    receive: { transport: objectField(request, 'receive.transport', receive.transport) },
    input: deviceField(request, 'input', params.input),
    output: deviceField(request, 'output', params.output),
    settings: settingsFields(request, 'settings.', params.settings, { all: true }),
    muted: boolField(request, 'muted', params.muted),
    deafened: boolField(request, 'deafened', params.deafened),
    video: boolField(request, 'video', params.video)
  }
  if (params.volume !== undefined) body.volume = numberField(request, 'volume', params.volume, 0, 2)
  return body
}

//   input     { device } or the device string
//   output    optional, where the monitor plays
//   settings  every field of the chain's settings
//   opus      optional, 'speech' when absent
//   monitor   optional, false when absent
export function openVoicePreviewBody(params) {
  const request = 'open_voice_preview'
  objectField(request, 'the request', params)
  const body = {
    input: deviceField(request, 'input', params.input),
    settings: settingsFields(request, 'settings.', params.settings, { all: true })
  }
  if (params.output !== undefined) body.output = deviceField(request, 'output', params.output)
  if (params.opus !== undefined) body.opus = stringField(request, 'opus', params.opus)
  if (params.monitor !== undefined) body.monitor = boolField(request, 'monitor', params.monitor)
  return body
}

// { format, epoch, key }: our own sending key.
export function keyBody(params) {
  const request = 'key'
  objectField(request, 'the request', params)
  return {
    format: integerField(request, 'format', params.format, 1, 255),
    epoch: integerField(request, 'epoch', params.epoch, 0, 255),
    key: keyField(request, 'key', params.key)
  }
}

export function setMutedBody(muted) {
  return { muted: boolField('set_muted', 'muted', muted) }
}

// Any of the chain's settings; an empty object changes nothing.
export function setMicBody(fields) {
  return settingsFields('set_mic', '', fields, { all: false })
}

// { opus, transport (the new send transport's, untouched), e2ee (object or null) }
export function setProfileBody(params) {
  const request = 'set_profile'
  objectField(request, 'the request', params)
  if (params.e2ee === undefined) refuse(request, 'e2ee is missing')
  return {
    opus: stringField(request, 'opus', params.opus),
    transport: objectField(request, 'transport', params.transport),
    e2ee: micE2ee(request, 'e2ee', params.e2ee)
  }
}

// { input?, output? }, each { device } or the device string.
export function setDevicesBody(params) {
  const request = 'set_devices'
  objectField(request, 'the request', params)
  const body = {}
  if (params.input !== undefined) body.input = deviceField(request, 'input', params.input)
  if (params.output !== undefined) body.output = deviceField(request, 'output', params.output)
  return body
}

// A sink's stream key: required with the kind that has one (the second of `kinds`), absent or
// null with the other, and then left out of the body.
function streamKeyFor(request, kinds, kind, value) {
  if (kind === kinds[1]) return { stream_key: stringField(request, 'stream_key', value) }
  if (value != null) refuse(request, `stream_key is only for kind ${kinds[1]}`)
  return {}
}

function sinkKindField(request, kinds, value) {
  if (!kinds.includes(value)) refuse(request, `kind is not ${kinds.join(' or ')}`)
  return value
}

// { sink, client, kind, stream_key?, rtp_parameters (the Sink answer's, untouched), gain?,
//   muted? }: one remote source's Opus, a microphone ('microphone') or a stream's sound
// ('stream_audio', with its stream_key).
export function addSinkBody(params) {
  const request = 'add_sink'
  objectField(request, 'the request', params)
  const kind = sinkKindField(request, AUDIO_SINK_KINDS, params.kind)
  const body = {
    sink: integerField(request, 'sink', params.sink, 1, MAX_SINK),
    client: clientField(request, 'client', params.client),
    kind,
    ...streamKeyFor(request, AUDIO_SINK_KINDS, kind, params.stream_key),
    rtp_parameters: objectField(request, 'rtp_parameters', params.rtp_parameters)
  }
  if (params.gain !== undefined) body.gain = numberField(request, 'gain', params.gain, 0, 2)
  if (params.muted !== undefined) body.muted = boolField(request, 'muted', params.muted)
  return body
}

// { sink, client, kind, stream_key?, rtp_parameters (the Sink answer's, untouched) }: one remote
// picture, a webcam ('webcam') or a stream ('stream', with its stream_key).
export function addVideoSinkBody(params) {
  const request = 'add_video_sink'
  objectField(request, 'the request', params)
  const kind = sinkKindField(request, VIDEO_SINK_KINDS, params.kind)
  return {
    sink: integerField(request, 'sink', params.sink, 1, MAX_SINK),
    client: clientField(request, 'client', params.client),
    kind,
    ...streamKeyFor(request, VIDEO_SINK_KINDS, kind, params.stream_key),
    rtp_parameters: objectField(request, 'rtp_parameters', params.rtp_parameters)
  }
}

// { sink (a stream's sound), gain?, muted? }
export function setSinkAudioBody(params) {
  const request = 'set_sink_audio'
  objectField(request, 'the request', params)
  const body = { sink: integerField(request, 'sink', params.sink, 1, MAX_SINK) }
  if (params.gain !== undefined) body.gain = numberField(request, 'gain', params.gain, 0, 2)
  if (params.muted !== undefined) body.muted = boolField(request, 'muted', params.muted)
  return body
}

// { gain (the stream bus's gain to reach, 0 to 1), ramp_ms (0 to 10000) }: both required.
export function setStreamBusBody(params) {
  const request = 'set_stream_bus'
  objectField(request, 'the request', params)
  return {
    gain: numberField(request, 'gain', params.gain, 0, 1),
    ramp_ms: numberField(request, 'ramp_ms', params.ramp_ms, 0, 10_000)
  }
}

export function removeSinkBody(sink) {
  return { sink: integerField('remove_sink', 'sink', sink, 1, MAX_SINK) }
}

// { client, gain?, muted? }
export function setStreamBody(params) {
  const request = 'set_stream'
  objectField(request, 'the request', params)
  const body = { client: clientField(request, 'client', params.client) }
  if (params.gain !== undefined) body.gain = numberField(request, 'gain', params.gain, 0, 2)
  if (params.muted !== undefined) body.muted = boolField(request, 'muted', params.muted)
  return body
}

// { volume?, deafened? }
export function setOutputBody(params) {
  const request = 'set_output'
  objectField(request, 'the request', params)
  const body = {}
  if (params.volume !== undefined) body.volume = numberField(request, 'volume', params.volume, 0, 2)
  if (params.deafened !== undefined) {
    body.deafened = boolField(request, 'deafened', params.deafened)
  }
  return body
}

// { sender, format, epoch (the epoch byte), key }
export function recvKeyBody(params) {
  const request = 'recv_key'
  objectField(request, 'the request', params)
  return {
    sender: clientField(request, 'sender', params.sender),
    format: integerField(request, 'format', params.format, 1, 255),
    epoch: integerField(request, 'epoch', params.epoch, 0, 255),
    key: keyField(request, 'key', params.key)
  }
}

// { sender?, epoch? }: neither removes every key.
export function recvKeyRemoveBody(params = {}) {
  const request = 'recv_key_remove'
  objectField(request, 'the request', params)
  const body = {}
  if (params.sender !== undefined) body.sender = clientField(request, 'sender', params.sender)
  if (params.epoch !== undefined) body.epoch = integerField(request, 'epoch', params.epoch, 0, 255)
  return body
}

// { transport: 'send' | 'receive', ice_parameters (IceRestarted's, untouched) }
export function restartIceBody(params) {
  const request = 'restart_ice'
  objectField(request, 'the request', params)
  if (params.transport !== 'send' && params.transport !== 'receive') {
    refuse(request, 'transport is not send or receive')
  }
  return {
    transport: params.transport,
    ice_parameters: objectField(request, 'ice_parameters', params.ice_parameters)
  }
}

export function setMonitorBody(on) {
  return { on: boolField('set_monitor', 'on', on) }
}

// Whether `message`, an error's, is the refusal of `request`: it starts with the request's
// name and a colon or a space (PROTOCOL.md, "Order, answers and errors").
export function refusalOf(message, request) {
  return (
    typeof message === 'string' &&
    (message.startsWith(`${request}:`) || message.startsWith(`${request} `))
  )
}

// The values of a body the sidecar's hello lists must have: what it cannot take is refused
// here, so that the call uses the app's own path rather than a value close to it.
function unlisted(hello, { opus, settings, video }) {
  const voice = hello.voice
  if (video === true && hello.video?.surfaces !== true) return 'video'
  if (opus !== undefined && !voice.opus.includes(opus)) return `opus ${opus}`
  if (settings?.noise_suppression !== undefined) {
    if (!voice.noise_suppression.includes(settings.noise_suppression)) {
      return `noise_suppression ${settings.noise_suppression}`
    }
  }
  if (settings?.echo_reference !== undefined) {
    if (!voice.echo_reference.includes(settings.echo_reference)) {
      return `echo_reference ${settings.echo_reference}`
    }
  }
  return null
}

const SESSION_LISTENER_ERROR = '[nativeVoice] A listener failed:'

// ---- the window's voice --------------------------------------------------------------------

//   bridge()   window.api.nativeVoice, or a stand-in with its functions (status, start,
//              request, close, onEvent)
//   timers     { setTimeout, clearTimeout }
//   log        { log, warn }
export function createNativeVoice({
  bridge = () => (typeof window === 'undefined' ? null : (window.api?.nativeVoice ?? null)),
  timers = globalThis,
  log = console,
  statsStallMs = STATS_STALL_MS,
  answerTimeoutMs = ANSWER_TIMEOUT_MS,
  devicesTimeoutMs = DEVICES_TIMEOUT_MS
} = {}) {
  // pid -> session, for routing the processes' messages
  const sessions = new Map()
  // This window's session: from the moment an open starts until it closed or failed.
  let slot = null
  // The processes of sessions that closed or failed and are not gone yet: main starts no other
  // for the window meanwhile, so an open waits for them.
  const leaving = new Set()
  const track = (gone) => {
    leaving.add(gone)
    gone.finally(() => leaving.delete(gone))
    return gone
  }
  // The open session as onNativeVoiceSession tells it.
  let told = null
  const sessionListeners = new Set()
  let unsubscribeBridge = null

  const api = () => {
    const found = bridge()
    if (!found) throw new Error('native voice: no bridge to the main process')
    return found
  }

  function listenToBridge() {
    if (unsubscribeBridge) return
    unsubscribeBridge = api().onEvent((event) => {
      const session = sessions.get(event?.pid)
      session?.receive(event.name, event.body ?? {})
    })
  }

  function tellSession() {
    const open = slot?.state === 'open' ? slot.handle : null
    if (open === told) return
    told = open
    for (const listener of [...sessionListeners]) {
      try {
        listener(open)
      } catch (err) {
        log.warn(SESSION_LISTENER_ERROR, err?.message ?? err)
      }
    }
  }

  function createSession(kind) {
    // 'starting' (process and hello), 'opening' (the open written, its answer awaited), 'open',
    // 'closing', 'closed' or 'failed'.
    let state = 'starting'
    let pid = null
    let hello = null
    let opened = null
    let failure = null
    // Whether the failure signal fired (only an open session's failure does).
    let signalled = false
    let lastMicLevel = null
    let lastStats = null
    let statsTimer = null
    let gone = null
    // main's start of the process, while it is under way or once it ended.
    let startPromise = null
    const listeners = new Map()
    const failureListeners = new Set()
    // answer name -> [{ resolve, reject, timer }], oldest first
    const waits = new Map()

    const ended = () => state === 'closing' || state === 'closed' || state === 'failed'
    // Closes the process (main: close, then a kill after 2 s); resolves once it is gone.
    const closeProcess = () =>
      Promise.resolve(pid == null ? undefined : api().close(pid)).catch(() => {})

    const stopWatchdog = () => {
      timers.clearTimeout(statsTimer)
      statsTimer = null
    }
    const watchStats = () => {
      stopWatchdog()
      statsTimer = timers.setTimeout(() => {
        statsTimer = null
        fail('engine-stalled')
      }, statsStallMs)
    }

    const settleOldest = (answer, error, value) => {
      const queue = waits.get(answer)
      const wait = queue?.shift()
      if (!wait) return
      timers.clearTimeout(wait.timer)
      if (error) wait.reject(error)
      else wait.resolve(value)
    }
    const failWaits = (error) => {
      for (const answer of [...waits.keys()]) {
        while (waits.get(answer)?.length) settleOldest(answer, error)
      }
    }

    // Writes { [name]: body }. Resolves true once main wrote it, false when the session has
    // ended or the process is gone.
    const write = (name, body) => {
      if (pid == null || ended()) return Promise.resolve(false)
      let sent
      try {
        sent = api().request(pid, name, body)
      } catch {
        return Promise.resolve(false)
      }
      return Promise.resolve(sent).then(
        (written) => written === true,
        () => false
      )
    }

    // Writes a request whose answer is waited for: resolves with the answer, rejects on a
    // refusal that names the request, the session's end or the time limit.
    const ask = (name, body, timeoutMs) => {
      const answer = ANSWERS[name]
      if (!waits.has(answer)) waits.set(answer, [])
      const queue = waits.get(answer)
      const wait = { resolve: null, reject: null, timer: null }
      const drop = (error) => {
        const at = queue.indexOf(wait)
        if (at === -1) return
        queue.splice(at, 1)
        timers.clearTimeout(wait.timer)
        wait.reject(error)
      }
      const waited = new Promise((resolve, reject) => {
        wait.resolve = resolve
        wait.reject = reject
      })
      wait.timer = timers.setTimeout(
        () => drop(new Error(`${name}: no ${answer} in time`)),
        timeoutMs
      )
      queue.push(wait)
      write(name, body).then((written) => {
        if (!written) drop(new Error(`${name}: the voice process is gone`))
      })
      return waited
    }

    const emit = (name, body) => {
      const set = listeners.get(name)
      if (!set) return
      for (const listener of [...set]) {
        try {
          listener(body)
        } catch (err) {
          log.warn(SESSION_LISTENER_ERROR, err?.message ?? err)
        }
      }
    }

    // The process can no longer carry the voice. Before the open's answer this fails the open
    // (its caller rejects); once open it is the failure signal, once.
    // `detail`: what the waits fail with, when there is more to say than the reason (a fatal
    // error's message, which never repeats a request).
    function fail(reason, detail = null) {
      if (ended()) return
      const wasOpen = state === 'open'
      state = 'failed'
      failure = reason
      stopWatchdog()
      failWaits(new Error(detail ?? reason))
      if (!wasOpen) return
      signalled = true
      log.warn(`[nativeVoice ${pid}] The voice process failed: ${reason}`)
      // Nothing is left running: one that is stuck is closed and killed.
      gone = track(closeProcess())
      if (slot === session) slot = null
      tellSession()
      for (const listener of [...failureListeners]) {
        try {
          listener(reason)
        } catch (err) {
          log.warn(SESSION_LISTENER_ERROR, err?.message ?? err)
        }
      }
    }

    // A message of this session's process. Its subscribers hear every message, those after a
    // close or a failure included, up to the process's exit.
    function receive(name, body) {
      switch (name) {
        case 'stats':
          lastStats = body
          if (state === 'open') watchStats()
          break
        case 'mic_level':
          lastMicLevel = body
          break
        case 'voice_opened':
        case 'voice_preview_opened':
        case 'devices':
        case 'profile_set':
          settleOldest(name, null, body)
          break
        case 'error':
          if (!body.fatal) {
            log.warn(`[nativeVoice ${pid}] ${body.message}`)
            for (const [request, answer] of Object.entries(ANSWERS)) {
              if (refusalOf(body.message, request)) settleOldest(answer, new Error(body.message))
            }
          }
          break
        case 'exit':
          sessions.delete(pid)
          break
      }
      if (EVENT_NAMES.has(name)) emit(name, body)
      if (name === 'error' && body.fatal) {
        fail('engine-error', typeof body.message === 'string' ? body.message : null)
      } else if (name === 'closed') fail(`engine-closed-${body.reason}`)
      else if (name === 'exit') {
        fail('engine-exited')
        if (state === 'closing') state = 'closed'
      }
    }

    // Closes the session and its process (close, then a kill after 2 s). Resolves once the
    // process is gone. Never the failure signal.
    function close() {
      if (state === 'closed') return Promise.resolve()
      if (state === 'closing' || state === 'failed') return gone ?? Promise.resolve()
      const wasStarting = state === 'starting'
      state = 'closing'
      stopWatchdog()
      failWaits(new Error('native voice was closed'))
      if (slot === session) slot = null
      tellSession()
      // A process still starting is closed once its start resolved (openSession closes it
      // too); a start that failed left nothing running.
      if (wasStarting || pid == null) {
        gone = track(
          (startPromise ?? Promise.resolve())
            .then(
              () => closeProcess(),
              () => {}
            )
            .then(() => {
              state = 'closed'
            })
        )
        return gone
      }
      gone = track(
        closeProcess().then(() => {
          state = 'closed'
        })
      )
      return gone
    }

    const request = (name, build, arg) => {
      let body
      try {
        body = build(arg)
      } catch (err) {
        return Promise.reject(err)
      }
      return write(name, body)
    }
    const listed = (name, values) => {
      const missing = hello ? unlisted(hello, values) : null
      return missing ? new Error(`${name}: this sidecar does not take ${missing}`) : null
    }

    // What its users hold.
    const handle = {
      get pid() {
        return pid
      },
      // 'call' or 'preview'.
      kind,
      // hello's { protocol, engine, voice: { opus, noise_suppression, echo_reference }, video },
      // video being null or { decode: [{ codec, hardware, software }], surfaces }.
      get hello() {
        return hello
      },
      // voice_opened's or voice_preview_opened's body, once it came.
      get opened() {
        return opened
      },
      get state() {
        return state
      },
      // The failure signal's reason once it fired, else null.
      get failure() {
        return signalled ? failure : null
      },
      // The latest mic_level and stats bodies, or null before the first.
      get lastMicLevel() {
        return lastMicLevel
      },
      get lastStats() {
        return lastStats
      },
      // handler(body) for each `name` message (NATIVE_VOICE_EVENTS). Returns the unsubscribe.
      on(name, handler) {
        if (!EVENT_NAMES.has(name)) throw new Error(`native voice has no event ${name}`)
        if (!listeners.has(name)) listeners.set(name, new Set())
        listeners.get(name).add(handler)
        return () => listeners.get(name)?.delete(handler)
      },
      // handler(reason) once, when the open session fails: 'engine-exited', 'engine-error',
      // 'engine-closed-<closed.reason>' or 'engine-stalled'. A session that failed already
      // calls it on a later turn. Returns the unsubscribe.
      onFailure(handler) {
        if (signalled) {
          queueMicrotask(() => {
            if (failureListeners.has(handler)) handler(failure)
          })
        }
        failureListeners.add(handler)
        return () => failureListeners.delete(handler)
      },
      start: () => write('start', {}),
      setKey: (params) => request('key', keyBody, params),
      setMuted: (muted) => request('set_muted', setMutedBody, muted),
      setMic: (fields) => {
        let body
        try {
          body = setMicBody(fields)
        } catch (err) {
          return Promise.reject(err)
        }
        const refused = listed('set_mic', { settings: body })
        return refused ? Promise.reject(refused) : write('set_mic', body)
      },
      // Resolves with profile_set's body; rejects on a refusal, the end or no answer in time.
      setProfile: (params) => {
        let body
        try {
          body = setProfileBody(params)
        } catch (err) {
          return Promise.reject(err)
        }
        const refused = listed('set_profile', { opus: body.opus })
        if (refused) return Promise.reject(refused)
        if (pid == null || ended()) {
          return Promise.reject(new Error('set_profile: the voice process is gone'))
        }
        return ask('set_profile', body, answerTimeoutMs)
      },
      // Resolves with the devices answer's body ({ inputs, outputs, t_ms }); devices_changed
      // follow as events.
      devices: () => {
        if (pid == null || ended()) {
          return Promise.reject(new Error('devices: the voice process is gone'))
        }
        return ask('devices', {}, devicesTimeoutMs)
      },
      setDevices: (params) => request('set_devices', setDevicesBody, params),
      // A microphone or a stream's sound (addSinkBody).
      addSink: (params) => request('add_sink', addSinkBody, params),
      // A webcam's or a stream's picture (addVideoSinkBody): its pictures come on the frame
      // channel, video_sink_opened and video_sink_failed as events.
      addVideoSink: (params) => request('add_video_sink', addVideoSinkBody, params),
      // A sink of either kind.
      removeSink: (sink) => request('remove_sink', removeSinkBody, sink),
      setStream: (params) => request('set_stream', setStreamBody, params),
      setSinkAudio: (params) => request('set_sink_audio', setSinkAudioBody, params),
      setStreamBus: (params) => request('set_stream_bus', setStreamBusBody, params),
      setOutput: (params) => request('set_output', setOutputBody, params),
      recvKey: (params) => request('recv_key', recvKeyBody, params),
      recvKeyRemove: (params) => request('recv_key_remove', recvKeyRemoveBody, params),
      restartIce: (params) => request('restart_ice', restartIceBody, params),
      setMonitor: (on) => request('set_monitor', setMonitorBody, on),
      close
    }

    const session = {
      kind,
      handle,
      receive,
      ask,
      fail,
      close,
      listed,
      get state() {
        return state
      },
      set state(next) {
        state = next
      },
      get pid() {
        return pid
      },
      // What ended it before it opened, if a failure did.
      get reason() {
        return failure
      },
      started(startedPid, startedHello) {
        pid = startedPid
        hello = startedHello
        sessions.set(pid, session)
      },
      starting(promise) {
        startPromise = promise
      },
      opened(answer) {
        opened = answer
        state = 'open'
        watchStats()
      },
      closeProcess
    }
    return session
  }

  async function openSession(kind, params, { onSession, signal, video } = {}) {
    const request = kind === 'call' ? 'open_voice' : 'open_voice_preview'
    // Checked before anything is started.
    const body = kind === 'call' ? openVoiceBody(params) : openVoicePreviewBody(params)
    if (video !== undefined && (kind !== 'call' || typeof video !== 'function')) {
      throw new Error('native voice: the video option is a function of the hello, for a call')
    }
    if (signal?.aborted) throw new Error('native voice did not open (it was given up)')
    if (slot?.kind === 'call') {
      throw new Error(
        kind === 'call' ? 'native voice: a call is already open' : 'native voice: a call is open'
      )
    }
    if (slot && kind === 'preview') throw new Error('native voice: a preview is already open')
    const previous = slot
    const session = createSession(kind)
    slot = session
    // Given up at any step: the session closes (its slot free at once, its process closed once
    // started), so nothing more is written to it.
    const giveUp = () => void session.close()
    signal?.addEventListener('abort', giveUp, { once: true })
    try {
      return await openStarted(kind, request, body, session, previous, onSession, video)
    } finally {
      signal?.removeEventListener('abort', giveUp)
    }
  }

  async function openStarted(kind, request, body, session, previous, onSession, videoFor) {
    // A call takes the window's one voice process: the preview's goes first, and any other of
    // the window's that is still going.
    if (previous) await previous.close()
    while (leaving.size > 0) await Promise.all([...leaving])
    const failOpen = async (reason) => {
      if (session.state !== 'closing') session.state = 'failed'
      if (slot === session) slot = null
      await track(session.closeProcess())
      throw new Error(`native voice did not open (${reason})`)
    }
    let started
    try {
      if (session.state !== 'starting') throw new Error('it was closed')
      listenToBridge()
      const start = Promise.resolve(api().start())
      session.starting(start)
      started = await start
    } catch (err) {
      if (session.state === 'starting') session.state = 'failed'
      if (slot === session) slot = null
      throw new Error(`native voice did not open (${err?.message ?? err})`)
    }
    session.started(started.pid, started.hello)
    if (session.state !== 'starting') return failOpen('it was closed')
    if (videoFor) {
      let video
      try {
        video = videoFor(started.hello) === true
      } catch (err) {
        return failOpen(err?.message ?? String(err))
      }
      body = { ...body, video }
    }
    const missing = session.listed(request, {
      opus: kind === 'call' ? body.send.opus : body.opus,
      settings: body.settings,
      video: kind === 'call' ? body.video : undefined
    })
    if (missing) return failOpen(missing.message)
    session.state = 'opening'
    const answer = session.ask(request, body, answerTimeoutMs)
    // Requests made from here on are written after the open, in the order made.
    try {
      onSession?.(session.handle)
    } catch (err) {
      log.warn(SESSION_LISTENER_ERROR, err?.message ?? err)
    }
    let opened
    try {
      opened = await answer
    } catch (err) {
      return failOpen(err?.message ?? String(err))
    }
    if (session.state !== 'opening') return failOpen(session.reason ?? 'it was closed')
    session.opened(opened)
    log.log(`[nativeVoice ${session.pid}] Voice ${kind === 'call' ? 'call' : 'preview'} open`)
    tellSession()
    return session.handle
  }

  return {
    // Main's word on native voice (preload's nativeVoice.status): { enabled, available,
    // settingShown, setting, override, voice, video }. All off when it cannot be asked.
    async status() {
      try {
        const status = await bridge()?.status?.()
        return {
          enabled: status?.enabled === true,
          available: status?.available === true,
          settingShown: status?.settingShown === true,
          setting: status?.setting === true,
          override: ['on', 'off', 'invalid'].includes(status?.override) ? status.override : null,
          voice: isObject(status?.voice) ? status.voice : null,
          video: isObject(status?.video) ? status.video : null
        }
      } catch {
        return {
          enabled: false,
          available: false,
          settingShown: false,
          setting: false,
          override: null,
          voice: null,
          video: null
        }
      }
    },
    // Opens the voice of a call: a new voice process (a preview's is closed first), its hello,
    // open_voice with openVoiceBody(params). Resolves with the session once voice_opened came
    // (session.opened is its body). Rejects, with nothing left running, on anything that keeps
    // it from opening. `onSession(session)` is called once open_voice is written: requests
    // made on the session from then on are written after it, in order, before its answer.
    // `signal` (an AbortSignal) gives the open up at any step: it rejects, nothing more is
    // written, and the window's slot is free at once. `video(hello)`, when given, decides
    // open_voice's `video` once the sidecar said hello, in place of params.video: a call that
    // takes pictures only where the sidecar can hand them out keeps its voice where it cannot.
    openCall: (params, options = {}) => openSession('call', params, options),
    // Opens the microphone with no call: open_voice_preview with openVoicePreviewBody(params).
    // As openCall; rejects while a call or another preview is open.
    openPreview: (params, options = {}) => openSession('preview', params, options),
    // The open session of this window, or null.
    current: () => (slot?.state === 'open' ? slot.handle : null),
    // handler(session or null) each time the open session of this window changes. Returns the
    // unsubscribe.
    onSession(handler) {
      sessionListeners.add(handler)
      return () => sessionListeners.delete(handler)
    }
  }
}

const windowVoice = createNativeVoice()

export const nativeVoiceStatus = () => windowVoice.status()
export const openNativeVoiceCall = (params, options) => windowVoice.openCall(params, options)
export const openNativeVoicePreview = (params, options) => windowVoice.openPreview(params, options)
export const currentNativeVoice = () => windowVoice.current()
export const onNativeVoiceSession = (handler) => windowVoice.onSession(handler)
