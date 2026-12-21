#!/usr/bin/env node
// A stand-in for pylon-media-host's voice process, for tests: it speaks the "Voice" part of
// native/media-engine/PROTOCOL.md over stdin and stdout, checks every request against what the
// document says (field names, required fields, types and ranges, client ids as decimal strings,
// the order rules of "Order, answers and errors") and answers as the document says, with made-up
// parameters. It captures nothing, plays nothing and opens no socket.
//
// Video: it takes add_video_sink and answers it with video_sink_opened (what the request and its
// own configuration imply), keeps the rows of `stats`, and accepts frame_channel (recording the
// name). It sends NO PICTURES: a picture is a GPU surface handed over a socket, which Node cannot
// make, so nothing here can stand in for the pictures themselves or for what the host does with
// them. Whatever depends on a picture (frames_presented, width, height, a decoder that fails on
// real data) is told to it by a test: see `sink_stats` and `fail_video_sink` below.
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
//   add_video_sink   'add' (default) | 'refuse' (every add_video_sink refused, an error with `sink`)
//   video            the hello's video: { decode: [{ codec, hardware, software }], surfaces }, by
//                    default all four codecs with both decoders and surfaces true; null: no video
//                    key in the hello (and frame_channel is an unknown message)
//   video_decoder    'hardware' (default) | 'software': what decodes a stream the hello lists a
//                    hardware decoder for (VP9 with spatial layers is always software)
//   video_sink_opened  'answer' (default: 5 ms after the add) | 'silent' (never)
//   video_sink_failed  a reason ('decoder', 'stream', 'surfaces', 'internal'): every added video
//                    sink fails with it at once, instead of opening
//   frame_channel    'connect' (default) | 'refuse' (an error: nobody listens on the name)
//   platform         'linux' (default) | 'windows': the system whose frame_channel body it takes,
//                    one `name`, or a `name` and a `secret`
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
// sent. On its input it also takes one line that is not the protocol's, { test_flush: { id } },
// answered with { flushed: <id> } over IPC once every line before it has been handled and every
// message before it sent there (fakeVoiceHarness.mjs, flush). Over IPC it takes:
//   { emit: { <name>: <body> } }  writes that message (t_ms added)
//   { stall: true }               stops sending stats and mic_level
//   { fatal: <message> }          a fatal error, closed { reason: "error" }, exit 1
//   { exit: <status> }            exits at once, writing nothing
//   { fail_video_sink: { sink, reason, message? } }
//                                 video_sink_failed for that sink (once: a sink fails at most
//                                 once), its stats row `failed` from then on
//   { video_software: <sink> }    another decoder takes the sink over: video_sink_opened again,
//                                 in software
//   { sink_stats: { sink, ...fields } }
//                                 fields (of the protocol's row) merged into that sink's stats
//                                 row from now on, a counter a test wants moving
//   { state: true }               answers { state: {...} } over IPC: the call's video flag, every
//                                 sink with its kind, gain and mute as the requests left them,
//                                 the stream bus's last request, the frame channel's name
//   { fatal_exit: <message> }     a fatal error and closed { reason: "error" }, then exit 1 once
//                                 the kernel took every byte (the host may not have read them)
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
const FULL_VIDEO = {
  decode: ['H264', 'H264High', 'VP9', 'AV1'].map((codec) => ({
    codec,
    hardware: true,
    software: true
  })),
  surfaces: true
}
const VIDEO = config.video === undefined ? FULL_VIDEO : config.video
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
// Every sink, of every kind: sink -> { client, kind, stream_key, video, gain, muted, claims,
// codec, decoder, hardware, failed, opened (video_sink_opened sent) }
const sinks = new Map()
// What the sinks hold: 'mid <mid>', 'ssrc <n>', so that no two sinks share one.
const claimed = new Set()
const sinkStatsOverlay = new Map() // sink -> fields merged into its stats row
let callVideo = false // open_voice's video
let sessionCodecs = new Set() // the router's video codecs a call with video takes
let routerExtensionsFit = true
let streamBus = null // the last set_stream_bus: { gain, ramp_ms }
let frameChannel = null // the name the last frame_channel connected to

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
// frame_channel's body as the system it plays takes it, and the refusal of any other.
const WINDOWS = config.platform === 'windows'
const FRAME_CHANNEL_BODY = WINDOWS
  ? 'the body is {"name": <the window\'s pipe name>, "secret": <32 lowercase hex digits>}'
  : 'the body is {"name": <the host\'s socket name>}'
// `kind` is one of `kinds`; `stream_key` is the second one's, a string, and absent or null with
// the first.
function kindAndStreamKey(request, b, kinds) {
  const kind = need(request, b, 'kind')
  if (!kinds.includes(kind)) refuse(request, 'kind is not ' + kinds.join(' or '))
  if (kind === kinds[1]) {
    if (typeof b.stream_key !== 'string' || b.stream_key === '') {
      refuse(request, 'missing field `stream_key`')
    }
  } else if (b.stream_key != null) {
    refuse(request, 'stream_key is only for kind ' + kinds[1])
  }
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
      'deafened',
      'video'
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
    bool(r, 'video', need(r, b, 'video'))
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
    only(r, b, ['sink', 'client', 'kind', 'stream_key', 'rtp_parameters', 'gain', 'muted'])
    int(r, 'sink', need(r, b, 'sink'), 1, 2 ** 32 - 1)
    client(r, 'client', need(r, b, 'client'))
    kindAndStreamKey(r, b, ['microphone', 'stream_audio'])
    obj(r, 'rtp_parameters', need(r, b, 'rtp_parameters'))
    if (b.gain !== undefined) num(r, 'gain', b.gain, 0, 2)
    if (b.muted !== undefined) bool(r, 'muted', b.muted)
  },
  add_video_sink(b) {
    const r = 'add_video_sink'
    only(r, b, ['sink', 'client', 'kind', 'stream_key', 'rtp_parameters'])
    int(r, 'sink', need(r, b, 'sink'), 1, 2 ** 32 - 1)
    client(r, 'client', need(r, b, 'client'))
    kindAndStreamKey(r, b, ['webcam', 'stream'])
    obj(r, 'rtp_parameters', need(r, b, 'rtp_parameters'))
  },
  set_sink_audio(b) {
    const r = 'set_sink_audio'
    only(r, b, ['sink', 'gain', 'muted'])
    int(r, 'sink', need(r, b, 'sink'), 1, 2 ** 32 - 1)
    if (b.gain !== undefined) num(r, 'gain', b.gain, 0, 2)
    if (b.muted !== undefined) bool(r, 'muted', b.muted)
  },
  set_stream_bus(b) {
    const r = 'set_stream_bus'
    only(r, b, ['gain', 'ramp_ms'])
    num(r, 'gain', need(r, b, 'gain'), 0, 1)
    num(r, 'ramp_ms', need(r, b, 'ramp_ms'), 0, 10_000)
  },
  frame_channel(b) {
    const r = 'frame_channel'
    const fields = WINDOWS ? ['name', 'secret'] : ['name']
    // Exactly the system's fields, whatever `strict` says: a `secret` on Linux is a body other than
    // one name, as the sidecar refuses it.
    if (!isObject(b) || Object.keys(b).length !== fields.length || !fields.every((n) => n in b)) {
      refuse(r, FRAME_CHANNEL_BODY)
    }
    if (WINDOWS && !/^[0-9a-f]{32}$/.test(b.secret)) refuse(r, FRAME_CHANNEL_BODY)
    if (typeof b.name !== 'string') refuse(r, FRAME_CHANNEL_BODY)
    if (!/^[\x20-\x7e]{1,107}$/.test(b.name)) refuse(r, 'not a frame channel name')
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
  'add_video_sink',
  'remove_sink',
  'set_stream',
  'set_sink_audio',
  'set_stream_bus',
  'set_output',
  'recv_key',
  'recv_key_remove',
  'restart_ice'
])
// The requests that name a sink: their errors say which.
const SINK_REQUESTS = new Set(['add_sink', 'add_video_sink', 'remove_sink', 'set_sink_audio'])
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

const NO_DROPS = () => ({ no_key: 0, auth: 0, replay: 0, no_trailer: 0, malformed: 0 })

// A sink's row of `stats`, every field the protocol names: what a sink that has received nothing
// has, with what a test merged over it.
function sinkRow(sink, entry) {
  const base = {
    sink,
    client: entry.client,
    kind: entry.kind,
    stream_key: entry.stream_key ?? null
  }
  const row = entry.video
    ? {
        ...base,
        codec: entry.codec,
        decoder: entry.opened ? entry.decoder : null,
        hardware: entry.opened ? entry.hardware : null,
        failed: entry.failed ?? false,
        width: null,
        height: null,
        packets: 0,
        bytes: 0,
        bitrate_bps: 0,
        packets_lost: 0,
        loss_fraction: null,
        nacks: 0,
        plis: 0,
        key_frames: 0,
        decrypt_drops: NO_DROPS(),
        frames_received: 0,
        frames_decoded: 0,
        frames_presented: 0,
        frames_dropped: { incomplete: 0, behind: 0, decode: 0, late: 0, no_surface: 0 },
        received_fps: 0,
        decoded_fps: 0,
        presented_fps: 0,
        jitter_ms: 0,
        buffer_delay_ms: null,
        decode_ms_median: null,
        decode_ms_max: null,
        sync_offset_ms: null,
        surfaces_held: 0
      }
    : {
        ...base,
        packets: 0,
        bytes: 0,
        loss_fraction: null,
        nacks: 0,
        decrypt_drops: NO_DROPS(),
        lost: 0,
        fec_recovered: 0,
        concealed_ms: 0,
        delay_ms: 0,
        target_delay_ms: 0,
        jitter_ms: 0,
        underruns: 0,
        sync_hold_ms: null
      }
  return { ...row, ...(sinkStatsOverlay.get(sink) ?? {}) }
}

function receiveStats() {
  const rows = (video) =>
    [...sinks].filter(([, entry]) => entry.video === video).map(([id, entry]) => sinkRow(id, entry))
  return {
    ms_since_open: 0,
    dtls_version: 'DTLS1_2',
    sinks: rows(false),
    video_sinks: rows(true)
  }
}

// ---- video sinks ---------------------------------------------------------------------------

// The codec a video sink's RTP parameters name, as the protocol's table takes it:
// { name, mime, spatial } or a refusal.
function videoCodec(r, rtp) {
  const codecs = Array.isArray(rtp.codecs) ? rtp.codecs : []
  const isMime = (codec) => typeof codec?.mimeType === 'string'
  const media = codecs.find(
    (c) => isMime(c) && /^video\//i.test(c.mimeType) && !/^video\/rtx$/i.test(c.mimeType)
  )
  if (!media) refuse(r, 'the RTP parameters have no video codec')
  const mime = media.mimeType.toLowerCase()
  const parameters = isObject(media.parameters) ? media.parameters : {}
  const mode = rtp.encodings?.[0]?.scalabilityMode
  const spatial = typeof mode === 'string' && /^(L[2-9]|S)/i.test(mode)
  const notReceived = (what) => refuse(r, `${what} is not received here`)
  if (mime === 'video/vp8') notReceived('VP8')
  if (mime === 'video/h265') notReceived('H265')
  if (mime === 'video/h264') {
    if (Number(parameters['packetization-mode']) !== 1)
      notReceived(`H264 in packetization-mode ${parameters['packetization-mode'] ?? null}`)
    const high = /^64/i.test(String(parameters['profile-level-id'] ?? ''))
    return { name: high ? 'H264High' : 'H264', mime, spatial: false, media }
  }
  if (mime === 'video/vp9') {
    if (parameters['profile-id'] !== undefined && Number(parameters['profile-id']) !== 0) {
      notReceived(`VP9 profile ${parameters['profile-id']}`)
    }
    return { name: 'VP9', mime, spatial, media }
  }
  if (mime === 'video/av1') {
    if (parameters.profile !== undefined && Number(parameters.profile) !== 0) {
      notReceived(`AV1 profile ${parameters.profile}`)
    }
    if (spatial) notReceived('AV1 with spatial layers')
    return { name: 'AV1', mime, spatial: false, media }
  }
  return notReceived(media.mimeType)
}

// What a refused add_video_sink was refused for, from the session's state and the request, or
// throws Refused. Returns { codec, hardware } of the decoder the sink will have.
function videoSinkChecks(body) {
  const r = 'add_video_sink'
  if (!callVideo) refuse(r, 'this call receives no video')
  const rtp = body.rtp_parameters
  if (sinks.has(body.sink)) refuse(r, `sink ${body.sink} is added already`)
  const found = videoCodec(r, rtp)
  const listed = VIDEO?.decode.find((entry) => entry.codec === found.name)
  const usable = listed && (found.spatial ? listed.software : listed.hardware || listed.software)
  if (!usable) refuse(r, `${found.name} is not decoded here`)
  if (!sessionCodecs.has(found.mime)) {
    refuse(r, `consumer payload type ${found.media.payloadType} is not a video codec the session took from the router`)
  }
  if (!routerExtensionsFit) {
    refuse(r, "the router's video extension ids do not fit the session's: the router numbers one extension two ways")
  }
  const rtx = rtp.codecs.find(
    (c) => /^video\/rtx$/i.test(c?.mimeType ?? '') && c.parameters?.apt === found.media.payloadType
  )
  if (!rtx) refuse(r, 'consumer has no RTX')
  const encoding = rtp.encodings?.[0]
  if (typeof rtp.mid !== 'string' || !Number.isInteger(encoding?.ssrc)) {
    refuse(r, 'the RTP parameters have no mid or SSRC')
  }
  if (!Number.isInteger(encoding.rtx?.ssrc)) refuse(r, 'consumer has no usable encodings[0].rtx.ssrc')
  const hardware =
    behaviour('video_decoder', 'hardware') === 'hardware' && listed.hardware && !found.spatial
  return { codec: found.name, hardware }
}

const DECODER_NAMES = { H264: 'h264', H264High: 'h264', VP9: 'vp9', AV1: 'av1' }
function decoderOf(codec, hardware) {
  if (hardware) return `${DECODER_NAMES[codec]} (vaapi)`
  return codec === 'AV1' ? 'libdav1d' : DECODER_NAMES[codec]
}

function sendVideoSinkOpened(sink) {
  const entry = sinks.get(sink)
  if (!entry || entry.failed) return
  entry.opened = true
  send('video_sink_opened', {
    sink,
    codec: entry.codec,
    decoder: entry.decoder,
    hardware: entry.hardware
  })
}

function failVideoSink(sink, reason, message) {
  const entry = sinks.get(sink)
  if (!entry?.video || entry.failed) return
  if (!['decoder', 'stream', 'surfaces', 'internal'].includes(reason)) {
    throw new Error(`the fake has no video_sink_failed reason ${reason}`)
  }
  entry.failed = reason
  send('video_sink_failed', { sink, reason, message: message ?? `the fake failed it (${reason})` })
}

// The consumer's mid and SSRCs, which no other sink may have; refused with `request` naming it.
function claim(request, sink, rtp) {
  const claims = []
  if (rtp.mid != null) claims.push(`mid ${rtp.mid}`)
  for (const encoding of Array.isArray(rtp.encodings) ? rtp.encodings : []) {
    if (encoding?.ssrc != null) claims.push(`ssrc ${encoding.ssrc}`)
    if (encoding?.rtx?.ssrc != null) claims.push(`ssrc ${encoding.rtx.ssrc}`)
  }
  const clash = claims.find((c) => claimed.has(c))
  if (clash) return { error: `${request}: sink ${sink} has ${clash} already` }
  for (const c of claims) claimed.add(c)
  return { claims }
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
          receive: kind === 'call' ? receiveStats() : null,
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

// The router's video codecs a call with video takes: video/H264, video/VP9 and video/AV1.
function routerVideoCodecs(capabilities) {
  const taken = new Set()
  for (const codec of Array.isArray(capabilities?.codecs) ? capabilities.codecs : []) {
    const mime = typeof codec?.mimeType === 'string' ? codec.mimeType.toLowerCase() : ''
    if (['video/h264', 'video/vp9', 'video/av1'].includes(mime)) taken.add(mime)
  }
  return taken
}

// Whether the router gives each header extension one id and each id one extension.
function extensionIdsFit(capabilities) {
  const idsOf = new Map()
  const urisOf = new Map()
  const extensions = Array.isArray(capabilities?.headerExtensions)
    ? capabilities.headerExtensions
    : []
  for (const { uri, preferredId } of extensions) {
    if (!idsOf.has(uri)) idsOf.set(uri, new Set())
    idsOf.get(uri).add(preferredId)
    if (!urisOf.has(preferredId)) urisOf.set(preferredId, new Set())
    urisOf.get(preferredId).add(uri)
  }
  return [...idsOf.values(), ...urisOf.values()].every((set) => set.size === 1)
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
      callVideo = body.video === true
      sessionCodecs = routerVideoCodecs(body.router_rtp_capabilities)
      routerExtensionsFit = extensionIdsFit(body.router_rtp_capabilities)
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
      if (body.video === true && !VIDEO) {
        return error('open_voice: this sidecar receives no video', { fatal: true })
      }
      if (body.video === true && VIDEO.surfaces !== true) {
        return error('open_voice: no picture can be handed out on this machine', { fatal: true })
      }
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
      const claimed = claim('add_sink', body.sink, body.rtp_parameters)
      if (claimed.error) return error(claimed.error, { sink: body.sink })
      sinks.set(body.sink, {
        client: body.client,
        kind: body.kind,
        stream_key: body.stream_key ?? null,
        video: false,
        gain: body.gain ?? 1,
        muted: body.muted ?? false,
        claims: claimed.claims
      })
      return
    }
    case 'add_video_sink': {
      if (behaviour('add_video_sink', 'add') === 'refuse') {
        return error(`add_video_sink: sink ${body.sink} cannot be used`, { sink: body.sink })
      }
      let chosen
      try {
        chosen = videoSinkChecks(body)
      } catch (err) {
        if (!(err instanceof Refused)) throw err
        return error(err.message, { sink: body.sink })
      }
      const claimed = claim('add_video_sink', body.sink, body.rtp_parameters)
      if (claimed.error) return error(claimed.error, { sink: body.sink })
      sinks.set(body.sink, {
        client: body.client,
        kind: body.kind,
        stream_key: body.stream_key ?? null,
        video: true,
        claims: claimed.claims,
        codec: chosen.codec,
        hardware: chosen.hardware,
        decoder: decoderOf(chosen.codec, chosen.hardware),
        opened: false,
        failed: false
      })
      const failWith = behaviour('video_sink_failed', null)
      if (failWith) return setTimeout(() => failVideoSink(body.sink, failWith), 5)
      if (behaviour('video_sink_opened', 'answer') === 'answer') {
        setTimeout(() => sendVideoSinkOpened(body.sink), 5)
      }
      return
    }
    case 'remove_sink': {
      const sink = sinks.get(body.sink)
      if (!sink) return error(`remove_sink: sink ${body.sink} is not added`, { sink: body.sink })
      sinks.delete(body.sink)
      sinkStatsOverlay.delete(body.sink)
      for (const c of sink.claims) claimed.delete(c)
      return
    }
    case 'set_stream':
      for (const entry of sinks.values()) {
        if (entry.client !== body.client || entry.kind !== 'microphone') continue
        if (body.gain !== undefined) entry.gain = body.gain
        if (body.muted !== undefined) entry.muted = body.muted
      }
      return
    case 'set_sink_audio': {
      const sink = sinks.get(body.sink)
      const refusal = !sink
        ? `set_sink_audio: sink ${body.sink} is not added`
        : sink.video
          ? `set_sink_audio: sink ${body.sink} is a video sink`
          : sink.kind === 'microphone'
            ? `set_sink_audio: sink ${body.sink} is a microphone`
            : null
      if (refusal) return error(refusal, { sink: body.sink })
      if (body.gain !== undefined) sink.gain = body.gain
      if (body.muted !== undefined) sink.muted = body.muted
      return
    }
    case 'set_stream_bus':
      streamBus = { gain: body.gain, ramp_ms: body.ramp_ms }
      return
    case 'frame_channel':
      if (behaviour('frame_channel', 'connect') === 'refuse') {
        return error('frame_channel: no one listens on that name')
      }
      frameChannel = body.name
      return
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
      // key, set_muted, set_mic, set_output, recv_key, recv_key_remove: no answer.
      return
  }
}

function onRequest(line) {
  if (!line.trim()) return
  let message
  try {
    message = JSON.parse(line)
  } catch {
    message = undefined
  }
  // A test's barrier (fakeVoiceHarness.mjs, flush): not a request of the protocol, never recorded
  // or checked. Every line before it has been handled and every message before it told.
  if (isObject(message) && Object.keys(message).length === 1 && isObject(message.test_flush)) {
    tell({ flushed: message.test_flush.id ?? null })
    return
  }
  if (config.record) appendFileSync(config.record, line + '\n')
  if (message === undefined) return error('line 1 column 1: not JSON')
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
    if (mode === 'voice' && VIDEO) hello.video = VIDEO
    if (mode === 'bad-voice') hello.voice = { opus: ['speech'] }
    return send('hello', hello)
  }
  if (!said) {
    return error(name === 'frame_channel' ? 'hello must come first' : `${name} before hello`)
  }
  if (SHARE_REQUESTS.has(name)) return error(`${name}: not in a voice process`)
  // A sidecar without video does not have frame_channel at all.
  const check =
    name === 'frame_channel' && !(VIDEO && behaviour('hello', 'voice') === 'voice')
      ? undefined
      : CHECKS[name]
  if (!check) return error(/^[a-z_]+$/.test(name) ? `unknown message ${name}` : 'unknown message')
  if (CALL_ONLY.has(name) && !opened) return error(`${name} before voice_opened`)
  if (SESSION_ONLY.has(name) && kind == null) return error(`${name} before voice_opened`)
  if (!isObject(body) && name !== 'frame_channel') {
    const fatal = name === 'open_voice' || name === 'open_voice_preview'
    return error(`${name}: the fields do not fit the message`, { fatal })
  }
  try {
    check(body)
  } catch (err) {
    if (!(err instanceof Refused)) throw err
    const fatal = name === 'open_voice' || name === 'open_voice_preview'
    const sink = SINK_REQUESTS.has(name) ? body.sink : undefined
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
    if (isObject(message.fail_video_sink)) {
      const { sink, reason, message: why } = message.fail_video_sink
      failVideoSink(sink, reason, why)
    }
    if (Number.isInteger(message.video_software)) {
      const entry = sinks.get(message.video_software)
      if (entry?.video) {
        entry.hardware = false
        entry.decoder = decoderOf(entry.codec, false)
        sendVideoSinkOpened(message.video_software)
      }
    }
    if (isObject(message.sink_stats)) {
      const { sink, ...fields } = message.sink_stats
      sinkStatsOverlay.set(sink, { ...(sinkStatsOverlay.get(sink) ?? {}), ...fields })
    }
    if (message.state) {
      tell({
        state: {
          call_video: callVideo,
          stream_bus: streamBus,
          frame_channel: frameChannel,
          sinks: [...sinks].map(([sink, entry]) => ({
            sink,
            client: entry.client,
            kind: entry.kind,
            stream_key: entry.stream_key,
            video: entry.video,
            gain: entry.gain ?? null,
            muted: entry.muted ?? null,
            failed: entry.failed ?? false
          }))
        }
      })
    }
    if (typeof message.fatal === 'string') error(message.fatal, { fatal: true })
    if (Number.isInteger(message.exit)) process.exit(message.exit)
    if (typeof message.fatal_exit === 'string') {
      tell({ protocol_error: message.fatal_exit })
      send('error', { message: message.fatal_exit, fatal: true })
      send('closed', { reason: 'error' })
      // Exits once the kernel has taken every byte, as a process that writes with blocking
      // writes does; the host may still have a long last line unread. Exiting at once would cut
      // a line longer than the pipe holds short, because a pipe's writes here are asynchronous.
      process.stdout.write('', () => process.exit(1))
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
