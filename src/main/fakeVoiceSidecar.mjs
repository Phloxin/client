#!/usr/bin/env node
// A stand-in for pylon-media-host's voice process, for tests: it speaks the "Voice" part of
// native/media-engine/PROTOCOL.md over stdin and stdout, checks every request against what the
// document says (field names, required fields, types and ranges, client ids as decimal strings,
// the order rules of "Order, answers and errors") and answers as the document says, with made-up
// parameters. It captures nothing, plays nothing and opens no socket.
//
// Run as the sidecar: PYLON_MEDIA_HOST=<this file> (it is executable), or spawned by a test
// (fakeVoiceHarness.mjs). Scripted by the FAKE_VOICE environment variable, a JSON object; every
// field is optional:
//   hello            'voice' (default) | 'no-voice' | 'bad-voice' (voice without its lists) |
//                    'protocol-2' | 'silent' (never answers) | 'exit' (exits with status 3 at
//                    the hello)
//   open_voice       'answer' (default) | 'fatal' (a fatal error, closed, exit 1) | 'refuse' (an
//                    error that is not fatal) | 'silent' (never answers) | 'exit' (status 3)
//   open_voice_preview  as open_voice
//   devices          'answer' (default) | 'refuse' | 'silent'
//   set_profile      'answer' (default) | 'refuse'
//   close            'exit' (default: closed, then exit 0) | 'ignore' (ignores close and the end
//                    of stdin, so only a kill ends it)
//   stats_ms         the stats interval from the open's answer, default 1000; 0 sends none
//   mic_level_ms     the mic_level interval from the open's answer, default 40; 0 sends none
//   connect          default true: ice_state and connected for each transport after the open;
//                    'send': for the send transport only (the receive one never comes up)
//   add_sink         'add' (default) | 'refuse' (every add_sink refused, an error with `sink`)
//   restart_ice      'connected' (default: ice_restart connected 5 ms later) | 'silent'
//   answer_delay_ms  how long the open's answer waits, default 0; lines that come meanwhile are
//                    read after it, as the sidecar handles each request before the next
//   inputs, outputs  the device lists `devices` answers with
//   strict           default true: a field the document does not have is refused as an error
//                    that is not fatal (`<request>: unknown field <name>`); the real sidecar
//                    ignores them, a test wants to know
//   voice            the hello's voice lists, default every value the document names
//   record           a file each request line is appended to, as read (it carries test keys
//                    only: never point a real sidecar's traffic at it)
//
// With an IPC channel (a test spawned it with one), it sends { received: <request object> } for
// every request line it read, in order, and { protocol_error: <message> } for every error it
// sent, and takes:
//   { emit: { <name>: <body> } }  writes that message (t_ms added)
//   { stall: true }               stops sending stats and mic_level
//   { fatal: <message> }          a fatal error, closed { reason: "error" }, exit 1
//   { exit: <status> }            exits at once, writing nothing
//   { fatal_exit: <message> }     a fatal error and closed { reason: "error" }, then exit 1 at
//                                 once, without waiting for stdout to drain
import { appendFileSync } from 'node:fs'

const config = (() => {
  try {
    return JSON.parse(process.env.FAKE_VOICE || '{}')
  } catch {
    return {}
  }
})()
const strict = config.strict !== false
const startedAt = performance.now()
const tMs = () => Math.round((performance.now() - startedAt) * 1000) / 1000

const VOICE = config.voice ?? {
  opus: ['speech', 'hifi'],
  noise_suppression: ['off', 'rnnoise', 'standard'],
  echo_reference: ['own', 'loopback']
}
const INPUTS = config.inputs ?? [
  { id: 'fake_input.analog-stereo', name: 'Fake Microphone', default: true }
]
const OUTPUTS = config.outputs ?? [
  { id: 'fake_output.analog-stereo', name: 'Fake Speaker', default: true }
]

let said = false
let kind = null // null, 'preview', 'call'
let opened = false
let started = false
let profileWaiting = false
let exiting = false
// Lines read while an answer is being made, handled after it.
let holding = false
const held = []
let micTimer = null
let statsTimer = null
const sinks = new Map() // sink -> { client }
const mids = new Set()

function send(name, body = {}) {
  if (exiting && name !== 'closed') return
  process.stdout.write(JSON.stringify({ [name]: { ...body, t_ms: tMs() } }) + '\n')
}

function tell(message) {
  if (process.send && process.connected) process.send(message)
}

function error(message, { fatal = false, sink } = {}) {
  tell({ protocol_error: message })
  send('error', { message, fatal, ...(sink != null ? { sink } : {}) })
  if (fatal) end('error', 1)
}

function end(reason, status) {
  if (exiting) return
  stopTickers()
  send('closed', { reason })
  exiting = true
  // stdout drained, then gone.
  process.stdout.write('', () => process.exit(status))
}

function stopTickers() {
  clearInterval(micTimer)
  clearInterval(statsTimer)
  micTimer = null
  statsTimer = null
}

// ---- checks, as PROTOCOL.md words them -------------------------------------------------------

class Refused extends Error {}
const refuse = (request, what) => {
  throw new Refused(`${request}: ${what}`)
}
const isObject = (v) => v != null && typeof v === 'object' && !Array.isArray(v)

function only(request, body, allowed) {
  if (!strict) return
  for (const name of Object.keys(body)) {
    if (!allowed.includes(name)) refuse(request, `unknown field ${name}`)
  }
}
function need(request, body, name) {
  if (body[name] === undefined) refuse(request, `missing field \`${name}\``)
  return body[name]
}
function bool(request, name, v) {
  if (typeof v !== 'boolean') refuse(request, `${name} is not a boolean`)
}
function num(request, name, v, min, max) {
  if (typeof v !== 'number' || !(v >= min && v <= max)) refuse(request, `${name} is out of range`)
}
function int(request, name, v, min, max) {
  if (!Number.isInteger(v) || v < min || v > max) refuse(request, `${name} is out of range`)
}
function obj(request, name, v) {
  if (!isObject(v)) refuse(request, `${name} is not an object`)
}
function key(request, name, v) {
  if (typeof v !== 'string' || !/^[A-Za-z0-9+/]{22}==$/.test(v))
    refuse(request, 'key is not base64')
}
function client(request, name, v) {
  if (typeof v !== 'string' || !/^\d{1,20}$/.test(v) || BigInt(v) > 2n ** 64n - 1n) {
    refuse(request, `${name} is not a client id`)
  }
}
function device(request, name, v) {
  obj(request, name, v)
  only(request, v, ['device'])
  if (typeof v.device !== 'string' || v.device === '') refuse(request, `${name}.device is missing`)
}
function listed(request, name, v, list) {
  if (!list.includes(v)) refuse(request, `${name} ${typeof v === 'string' ? v : '?'} is not listed`)
}
const SETTINGS = [
  'echo_cancellation',
  'echo_reference',
  'noise_suppression',
  'gain_control',
  'gate',
  'gate_threshold'
]
function settings(request, v, { all }) {
  obj(request, 'settings', v)
  only(request, v, SETTINGS)
  for (const name of SETTINGS) {
    if (v[name] === undefined) {
      if (all) refuse(request, `missing field \`${name}\``)
      continue
    }
    if (name === 'echo_reference') listed(request, name, v[name], VOICE.echo_reference)
    else if (name === 'noise_suppression') listed(request, name, v[name], VOICE.noise_suppression)
    else if (name === 'gate_threshold') num(request, name, v[name], 0, 100)
    else bool(request, name, v[name])
  }
}
function e2ee(request, name, v) {
  if (v === null) refuse(request, 'e2ee null is refused without --insecure-plain')
  obj(request, name, v)
  only(request, v, ['format', 'epoch', 'key', 'kid', 'counter', 'source'])
  int(request, 'format', need(request, v, 'format'), 1, 1)
  int(request, 'epoch', need(request, v, 'epoch'), 0, 255)
  key(request, 'key', need(request, v, 'key'))
  int(request, 'kid', need(request, v, 'kid'), 1, 255)
  int(request, 'counter', need(request, v, 'counter'), 0, 2 ** 32 - 1)
  const source = need(request, v, 'source')
  obj(request, 'source', source)
  if (source.tag !== 1 || source.stream_key != null) refuse(request, 'e2ee is not the microphone')
}
function transport(request, name, v) {
  obj(request, name, v)
  for (const field of ['id', 'ice_parameters', 'ice_candidates', 'dtls_parameters']) {
    if (v[field] === undefined) refuse(request, `${name}.${field} is missing`)
  }
}

const CHECKS = {
  open_voice(b) {
    only('open_voice', b, [
      'router_rtp_capabilities',
      'send',
      'receive',
      'input',
      'output',
      'settings',
      'volume',
      'muted',
      'deafened'
    ])
    const r = 'open_voice'
    obj(r, 'router_rtp_capabilities', need(r, b, 'router_rtp_capabilities'))
    const sendField = need(r, b, 'send')
    obj(r, 'send', sendField)
    only(r, sendField, ['transport', 'e2ee', 'opus'])
    transport(r, 'send.transport', need(r, sendField, 'transport'))
    e2ee(r, 'send.e2ee', need(r, sendField, 'e2ee'))
    listed(r, 'opus', need(r, sendField, 'opus'), VOICE.opus)
    const receiveField = need(r, b, 'receive')
    obj(r, 'receive', receiveField)
    only(r, receiveField, ['transport'])
    transport(r, 'receive.transport', need(r, receiveField, 'transport'))
    device(r, 'input', need(r, b, 'input'))
    device(r, 'output', need(r, b, 'output'))
    settings(r, need(r, b, 'settings'), { all: true })
    if (b.volume !== undefined) num(r, 'volume', b.volume, 0, 2)
    bool(r, 'muted', need(r, b, 'muted'))
    bool(r, 'deafened', need(r, b, 'deafened'))
  },
  open_voice_preview(b) {
    const r = 'open_voice_preview'
    only(r, b, ['input', 'output', 'settings', 'opus', 'monitor'])
    device(r, 'input', need(r, b, 'input'))
    if (b.output !== undefined) device(r, 'output', b.output)
    settings(r, need(r, b, 'settings'), { all: true })
    if (b.opus !== undefined) listed(r, 'opus', b.opus, VOICE.opus)
    if (b.monitor !== undefined) bool(r, 'monitor', b.monitor)
  },
  start(b) {
    only('start', b, [])
  },
  key(b) {
    const r = 'key'
    only(r, b, ['format', 'epoch', 'key'])
    int(r, 'format', need(r, b, 'format'), 1, 1)
    int(r, 'epoch', need(r, b, 'epoch'), 0, 255)
    key(r, 'key', need(r, b, 'key'))
  },
  set_muted(b) {
    only('set_muted', b, ['muted'])
    bool('set_muted', 'muted', need('set_muted', b, 'muted'))
  },
  set_mic(b) {
    settings('set_mic', b, { all: false })
  },
  set_profile(b) {
    const r = 'set_profile'
    only(r, b, ['opus', 'transport', 'e2ee'])
    listed(r, 'opus', need(r, b, 'opus'), VOICE.opus)
    transport(r, 'transport', need(r, b, 'transport'))
    e2ee(r, 'e2ee', need(r, b, 'e2ee'))
  },
  devices(b) {
    only('devices', b, [])
  },
  set_devices(b) {
    only('set_devices', b, ['input', 'output'])
    if (b.input !== undefined) device('set_devices', 'input', b.input)
    if (b.output !== undefined) device('set_devices', 'output', b.output)
  },
  add_sink(b) {
    const r = 'add_sink'
    only(r, b, ['sink', 'client', 'rtp_parameters', 'gain', 'muted'])
    int(r, 'sink', need(r, b, 'sink'), 1, 2 ** 32 - 1)
    client(r, 'client', need(r, b, 'client'))
    obj(r, 'rtp_parameters', need(r, b, 'rtp_parameters'))
    if (b.gain !== undefined) num(r, 'gain', b.gain, 0, 2)
    if (b.muted !== undefined) bool(r, 'muted', b.muted)
  },
  remove_sink(b) {
    only('remove_sink', b, ['sink'])
    int('remove_sink', 'sink', need('remove_sink', b, 'sink'), 1, 2 ** 32 - 1)
  },
  set_stream(b) {
    const r = 'set_stream'
    only(r, b, ['client', 'gain', 'muted'])
    client(r, 'client', need(r, b, 'client'))
    if (b.gain !== undefined) num(r, 'gain', b.gain, 0, 2)
    if (b.muted !== undefined) bool(r, 'muted', b.muted)
  },
  set_output(b) {
    only('set_output', b, ['volume', 'deafened'])
    if (b.volume !== undefined) num('set_output', 'volume', b.volume, 0, 2)
    if (b.deafened !== undefined) bool('set_output', 'deafened', b.deafened)
  },
  recv_key(b) {
    const r = 'recv_key'
    only(r, b, ['sender', 'format', 'epoch', 'key'])
    client(r, 'sender', need(r, b, 'sender'))
    int(r, 'format', need(r, b, 'format'), 1, 1)
    int(r, 'epoch', need(r, b, 'epoch'), 0, 255)
    key(r, 'key', need(r, b, 'key'))
  },
  recv_key_remove(b) {
    const r = 'recv_key_remove'
    only(r, b, ['sender', 'epoch'])
    if (b.sender !== undefined) client(r, 'sender', b.sender)
    if (b.epoch !== undefined) int(r, 'epoch', b.epoch, 0, 255)
  },
  restart_ice(b) {
    const r = 'restart_ice'
    only(r, b, ['transport', 'ice_parameters'])
    const which = need(r, b, 'transport')
    if (which !== 'send' && which !== 'receive') refuse(r, 'transport is not send or receive')
    const ice = need(r, b, 'ice_parameters')
    obj(r, 'ice_parameters', ice)
    if (typeof ice.usernameFragment !== 'string' || typeof ice.password !== 'string') {
      refuse(r, 'ice_parameters without usernameFragment or password')
    }
  },
  set_monitor(b) {
    only('set_monitor', b, ['on'])
    bool('set_monitor', 'on', need('set_monitor', b, 'on'))
  }
}

// The requests that belong to a call, and those of a preview and a call.
const CALL_ONLY = new Set([
  'start',
  'key',
  'set_muted',
  'set_profile',
  'add_sink',
  'remove_sink',
  'set_stream',
  'set_output',
  'recv_key',
  'recv_key_remove',
  'restart_ice'
])
const SESSION_ONLY = new Set(['set_mic', 'set_devices', 'set_monitor'])
const SHARE_REQUESTS = new Set([
  'capture',
  'open',
  'set_max_bitrate',
  'set_codec',
  'preview',
  'test_drop_media',
  'test_end_audio'
])

// ---- answers -------------------------------------------------------------------------------

const fingerprint = (n) => ({
  role: 'client',
  fingerprints: [{ algorithm: 'sha-256', value: `${n}F:00:11:22:33` }]
})
let nextSsrc = 1000
function micRtp(opus) {
  return {
    mid: '0',
    codecs: [
      {
        mimeType: 'audio/opus',
        payloadType: 100,
        clockRate: 48000,
        channels: 2,
        parameters: {
          minptime: 10,
          useinbandfec: 1,
          'sprop-stereo': opus === 'hifi' ? 1 : 0,
          usedtx: opus === 'hifi' ? 0 : 1,
          ptime: 20
        },
        rtcpFeedback: [{ type: 'transport-cc' }]
      }
    ],
    headerExtensions: [],
    encodings: [{ ssrc: nextSsrc++, maxBitrate: opus === 'hifi' ? 128000 : 96000 }],
    rtcp: { cname: 'FakeCnameFakeCname00', reducedSize: true }
  }
}
const named = (list, id) => {
  const found = list.find((d) => d.id === id) ?? list.find((d) => d.default) ?? list[0]
  return found ? { id: found.id, name: found.name } : null
}

function startTickers() {
  const micMs = config.mic_level_ms ?? 40
  const statsMs = config.stats_ms ?? 1000
  if (micMs > 0) {
    micTimer = setInterval(
      () =>
        send('mic_level', {
          level: 12.5,
          gate_open: true,
          gate_gain: 1,
          threshold: 15,
          input_dbfs: -50,
          output_dbfs: -52
        }),
      micMs
    )
  }
  if (statsMs > 0) {
    const openedAt = performance.now()
    statsTimer = setInterval(
      () =>
        send('stats', {
          ms_since_open: Math.round(performance.now() - openedAt),
          capture: { overruns: 0, reopens: 0 },
          chain: { erle_db: null, drift_ppm: null },
          mic: null,
          receive:
            kind === 'call' ? { ms_since_open: 0, dtls_version: 'DTLS1_2', sinks: [] } : null,
          speaker: null
        }),
      statsMs
    )
  }
}

function connectTransports() {
  if (config.connect === false) return
  setTimeout(() => {
    for (const which of config.connect === 'send' ? ['send'] : ['send', 'receive']) {
      send('ice_state', { state: 'checking', transport: which })
      send('ice_state', { state: 'completed', transport: which })
      send('connected', { transport: which })
    }
  }, 5)
}

function behaviour(name, fallback) {
  return config[name] ?? fallback
}

function openSession(name, body) {
  const mode = behaviour(name, 'answer')
  if (mode === 'exit') process.exit(3)
  if (mode === 'silent') {
    kind = name === 'open_voice' ? 'call' : 'preview'
    return
  }
  if (mode === 'fatal') {
    error(`${name}: the router has no 48 kHz stereo Opus`, { fatal: true })
    return
  }
  if (mode === 'refuse') {
    error(`${name}: already open`)
    return
  }
  const answer = () => {
    if (exiting) return
    if (name === 'open_voice') {
      kind = 'call'
      opened = true
      send('voice_opened', {
        send: { dtls_parameters: fingerprint(1), rtp_parameters: micRtp(body.send.opus) },
        receive: { dtls_parameters: fingerprint(2) },
        input: named(INPUTS, body.input.device),
        output: named(OUTPUTS, body.output.device)
      })
      connectTransports()
    } else {
      kind = 'preview'
      send('voice_preview_opened', {
        input: named(INPUTS, body.input.device),
        output: body.monitor ? named(OUTPUTS, body.output?.device ?? 'default') : null
      })
    }
    stopTickers()
    startTickers()
  }
  const delay = config.answer_delay_ms ?? 0
  if (delay > 0) {
    // As the sidecar does: a request is handled, its answer included, before the next line is
    // read.
    holding = true
    setTimeout(() => {
      answer()
      holding = false
      while (!holding && held.length > 0) onRequest(held.shift())
    }, delay)
  } else {
    answer()
  }
}

function handle(name, body) {
  switch (name) {
    case 'open_voice':
      if (kind === 'call') return error('open_voice: already open')
      return openSession(name, body)
    case 'open_voice_preview':
      if (kind === 'preview') return error('open_voice_preview: already open')
      if (kind === 'call') return error('open_voice_preview: a call is open')
      return openSession(name, body)
    case 'start':
      if (started && !profileWaiting) return error('start: already started')
      started = true
      profileWaiting = false
      return
    case 'devices': {
      const mode = behaviour('devices', 'answer')
      if (mode === 'refuse') return error('devices: the lists cannot be read')
      if (mode === 'silent') return
      return send('devices', { inputs: INPUTS, outputs: OUTPUTS })
    }
    case 'set_devices':
      if (body.input) send('mic_device', { state: 'open', ...named(INPUTS, body.input.device) })
      if (body.output) {
        send('speaker_device', { state: 'open', ...named(OUTPUTS, body.output.device) })
      }
      return
    case 'set_profile': {
      if (profileWaiting) return error('set_profile: a profile change is waiting for start')
      if (behaviour('set_profile', 'answer') === 'refuse') {
        return error('set_profile: the transport cannot be used')
      }
      profileWaiting = true
      return send('profile_set', {
        opus: body.opus,
        dtls_parameters: fingerprint(3),
        rtp_parameters: micRtp(body.opus)
      })
    }
    case 'add_sink': {
      if (behaviour('add_sink', 'add') === 'refuse') {
        return error(`add_sink: sink ${body.sink} cannot be used`, { sink: body.sink })
      }
      if (sinks.has(body.sink)) {
        return error(`add_sink: sink ${body.sink} is added already`, { sink: body.sink })
      }
      const mid = body.rtp_parameters.mid
      if (mid != null && mids.has(mid)) {
        return error(`add_sink: sink ${body.sink} has mid ${mid} already`, { sink: body.sink })
      }
      sinks.set(body.sink, { client: body.client, mid })
      if (mid != null) mids.add(mid)
      return
    }
    case 'remove_sink': {
      const sink = sinks.get(body.sink)
      if (!sink) return error(`remove_sink: sink ${body.sink} is not added`, { sink: body.sink })
      sinks.delete(body.sink)
      mids.delete(sink.mid)
      return
    }
    case 'restart_ice':
      if (behaviour('restart_ice', 'connected') === 'silent') return
      return setTimeout(
        () => send('ice_restart', { transport: body.transport, outcome: 'connected' }),
        5
      )
    case 'set_monitor':
      if (kind === 'preview' && body.on) {
        send('speaker_device', { state: 'open', ...named(OUTPUTS, 'default') })
      }
      return
    default:
      // key, set_muted, set_mic, set_stream, set_output, recv_key, recv_key_remove: no answer.
      return
  }
}

function onRequest(line) {
  if (!line.trim()) return
  if (config.record) appendFileSync(config.record, line + '\n')
  let message
  try {
    message = JSON.parse(line)
  } catch {
    return error('line 1 column 1: not JSON')
  }
  tell({ received: message })
  const keys = isObject(message) ? Object.keys(message) : []
  if (keys.length !== 1) return error('a request has exactly one key')
  const [name] = keys
  const body = message[name]
  if (name === 'close') return closeRequested('close')
  if (name === 'hello') {
    if (said) return error('hello: a second hello')
    said = true
    if (!isObject(body) || body.protocol !== 1) {
      return error(`hello: protocol ${body?.protocol} is not 1`, { fatal: true })
    }
    const mode = behaviour('hello', 'voice')
    if (mode === 'silent') return
    if (mode === 'exit') process.exit(3)
    const hello = {
      protocol: mode === 'protocol-2' ? 2 : 1,
      engine: '0.0.0-fake',
      codecs: ['H264']
    }
    hello.sources = []
    hello.audio_backends = []
    if (mode === 'voice') hello.voice = VOICE
    if (mode === 'bad-voice') hello.voice = { opus: ['speech'] }
    return send('hello', hello)
  }
  if (!said) return error(`${name} before hello`)
  if (SHARE_REQUESTS.has(name)) return error(`${name}: not in a voice process`)
  const check = CHECKS[name]
  if (!check) return error(/^[a-z_]+$/.test(name) ? `unknown message ${name}` : 'unknown message')
  if (CALL_ONLY.has(name) && !opened) return error(`${name} before voice_opened`)
  if (SESSION_ONLY.has(name) && kind == null) return error(`${name} before voice_opened`)
  if (!isObject(body)) {
    const fatal = name === 'open_voice' || name === 'open_voice_preview'
    return error(`${name}: the fields do not fit the message`, { fatal })
  }
  try {
    check(body)
  } catch (err) {
    if (!(err instanceof Refused)) throw err
    const fatal = name === 'open_voice' || name === 'open_voice_preview'
    const sink = name === 'add_sink' || name === 'remove_sink' ? body.sink : undefined
    return error(err.message, { fatal, sink: Number.isInteger(sink) ? sink : undefined })
  }
  handle(name, body)
}

function closeRequested(reason) {
  if (config.close === 'ignore') return
  end(reason, 0)
}

if (process.send) {
  process.on('message', (message) => {
    if (!isObject(message)) return
    if (message.emit && isObject(message.emit)) {
      const [name] = Object.keys(message.emit)
      send(name, message.emit[name] ?? {})
    }
    if (message.stall) stopTickers()
    if (typeof message.fatal === 'string') error(message.fatal, { fatal: true })
    if (Number.isInteger(message.exit)) process.exit(message.exit)
    if (typeof message.fatal_exit === 'string') {
      tell({ protocol_error: message.fatal_exit })
      send('error', { message: message.fatal_exit, fatal: true })
      send('closed', { reason: 'error' })
      process.exit(1)
    }
  })
  // The channel must not keep a fake whose host is gone alive.
  process.channel?.unref?.()
}

let buffer = ''
process.stdin.setEncoding('utf8')
process.stdin.on('data', (chunk) => {
  buffer += chunk
  let end
  while ((end = buffer.indexOf('\n')) !== -1) {
    const line = buffer.slice(0, end)
    buffer = buffer.slice(end + 1)
    if (holding) held.push(line)
    else onRequest(line)
  }
})
process.stdin.on('end', () => {
  if (holding) held.push('{"close":{}}')
  else closeRequested('end_of_input')
})
// A fake told to ignore its close stays alive until it is killed.
if (config.close === 'ignore') setInterval(() => {}, 60_000)
