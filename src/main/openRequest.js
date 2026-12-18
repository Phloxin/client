// The body of the sidecar's `open` request (native/media-engine/PROTOCOL.md), from what the
// renderer asked: the protocol's fields and nothing more; the codec it opens with, the sound it
// sends, and the body of `set_codec`. Kept apart from mediaEngine.js, which imports Electron, so it can be tested
// (as previewRequest.js is).

// The codecs `open` may ask for (PROTOCOL.md, video.codec): H264High is H264 in the High
// profile, on the router's High entry.
export const OPEN_CODECS = new Set(['H264High', 'H264', 'AV1'])
// What gives way first on a tight link (video.degrade): anything else is left out, the
// sidecar's default then holds ('rate'), as a value it does not know would be a fatal open.
const DEGRADES = new Set(['size', 'rate'])

// The codecs the renderer asks to open with: video.codec ('H264' when absent), or video.codecs,
// its ordered list (best first), which it sends while no sidecar has said hello to it, so it
// cannot know which of them the sidecar has. Each one checked.
function wantedCodecs(video) {
  const codecs = Array.isArray(video?.codecs) ? video.codecs : [video?.codec ?? 'H264']
  if (codecs.length === 0 || !codecs.every((codec) => OPEN_CODECS.has(codec))) {
    throw new Error('open: the video codec is not H264High, H264 or AV1')
  }
  return codecs
}

// The codec `open` takes: of the renderer's (wantedCodecs), the first this sidecar's hello
// lists, or null when it lists none of them.
export function openCodec(params, helloCodecs) {
  const listed = Array.isArray(helloCodecs) ? helloCodecs : []
  return wantedCodecs(params?.video).find((codec) => listed.includes(codec)) ?? null
}

// The sound modes `open.audio` takes from the renderer, and the sidecar's test source, which it
// takes only when started with --test-hooks.
const AUDIO_MODES = new Set(['app', 'system', 'system-exclude-self'])
const TONE = 'tone'
// `app`'s targets: the shared window's source id on Windows, process ids on Linux, as the picker
// hands them to the Chromium capture. Only the list's shape is checked here: which targets are
// captured is the renderer's choice, as for audiocapture:start.
const MAX_AUDIO_TARGETS = 64
const MAX_TARGET_LENGTH = 256
// What the sidecar's Opus encoder takes (PROTOCOL.md, open.audio).
const MIN_AUDIO_BITRATE = 16_000
const MAX_AUDIO_BITRATE = 510_000
const AUDIO_PTIMES = new Set([10, 20])

const isIntegerIn = (value, min, max) => Number.isInteger(value) && value >= min && value <= max
const isTarget = (target) =>
  typeof target === 'string' && target.length > 0 && target.length <= MAX_TARGET_LENGTH

// The sidecar's test sound a native share asks for instead of the picker's, or null: 'tone' with
// PYLON_NATIVE_SHARE_AUDIO=tone under the e2e harness (PYLON_TEST=1) only, so that no other
// share sends a test tone or starts its sidecar with the test hooks.
//   env      the value of PYLON_NATIVE_SHARE_AUDIO (undefined when unset)
//   harness  whether PYLON_TEST is '1'
export function testAudioMode({ env, harness }) {
  if (harness !== true) return null
  return typeof env === 'string' && env.trim() === TONE ? TONE : null
}

// The sidecar's command line: its test hooks only for the test sound (testAudioMode).
export function sidecarArgs(testAudio) {
  return testAudio === TONE ? ['--test-hooks'] : []
}

// open's `audio` from what the renderer asked (params.audio), or null for none: absent or null,
// or a capture mode for a sidecar whose hello lists no audio backend, which cannot capture sound
// (the share's sound then goes as it did before sidecars had any). The test tone needs no
// backend: a sidecar that cannot make it says so in `opened`. Throws when the request is not one
// main sends.
//   allowTone   whether the sidecar runs with its test hooks (testAudioMode)
//   backends    the sidecar's hello.audio_backends; undefined before its hello, when only the
//               request is checked
//   excludePid  the process whose sound system-exclude-self leaves out: main's own
export function openAudio(params, { allowTone = false, backends, excludePid } = {}) {
  const audio = params?.audio
  if (audio == null) return null
  if (typeof audio !== 'object') throw new Error('open: the audio request is not an object')
  const { mode } = audio
  if (!AUDIO_MODES.has(mode) && !(allowTone && mode === TONE)) {
    throw new Error('open: the audio mode is not app, system or system-exclude-self')
  }
  let targets = null
  if (mode === 'app') {
    targets = audio.targets
    if (
      !Array.isArray(targets) ||
      targets.length === 0 ||
      targets.length > MAX_AUDIO_TARGETS ||
      !targets.every(isTarget)
    ) {
      throw new Error('open: the app audio targets are not a list of names')
    }
  }
  const captures = Array.isArray(backends) && backends.length > 0
  if (backends !== undefined && mode !== TONE && !captures) return null
  const body = { mode }
  if (targets) body.targets = [...targets]
  if (mode === 'system-exclude-self' && Number.isInteger(excludePid) && excludePid > 0) {
    body.exclude_pid = excludePid
  }
  // Left out unless set, and when out of range, so that the sidecar's default holds.
  const { bitrate, ptime_ms: ptimeMs } = audio
  if (isIntegerIn(bitrate, MIN_AUDIO_BITRATE, MAX_AUDIO_BITRATE)) body.bitrate = bitrate
  if (AUDIO_PTIMES.has(ptimeMs)) body.ptime_ms = ptimeMs
  return body
}

// `source` is main's own reading of the configured source (openSource in mediaEngine.js).
// `codec`: openCodec's choice once the sidecar said hello; until then the first one asked for.
// `audio`: openAudio's body, or null for a share whose sidecar sends no sound.
export function openBody(params, source, codec = null, audio = null) {
  const e2ee = params?.e2ee
  if (!e2ee || typeof e2ee !== 'object') throw new Error('open: no e2ee')
  const transport = params?.transport ?? {}
  const wanted = wantedCodecs(params?.video)
  if (codec != null && !wanted.includes(codec)) {
    throw new Error('open: the video codec was not asked for')
  }
  codec ??= wanted[0]
  const degrade = params?.video?.degrade
  return {
    router_rtp_capabilities: params?.router_rtp_capabilities,
    transport: {
      id: transport.id,
      ice_parameters: transport.ice_parameters,
      ice_candidates: transport.ice_candidates,
      dtls_parameters: transport.dtls_parameters
    },
    e2ee: {
      format: e2ee.format,
      epoch: e2ee.epoch,
      key: e2ee.key,
      kid: e2ee.kid,
      counter: e2ee.counter,
      source: { tag: e2ee.source?.tag, stream_key: e2ee.source?.stream_key ?? null }
    },
    source,
    video: {
      start_bitrate: params?.video?.start_bitrate,
      max_bitrate: params?.video?.max_bitrate,
      codec,
      // A share for motion gives way on size first.
      ...(DEGRADES.has(degrade) ? { degrade } : {})
    },
    ...(audio ? { audio } : {})
  }
}

// The body of `set_codec` (PROTOCOL.md), for a codec `open` takes.
export function setCodecBody(codec) {
  if (!OPEN_CODECS.has(codec)) {
    throw new Error('set_codec: the video codec is not H264High, H264 or AV1')
  }
  return { codec }
}
