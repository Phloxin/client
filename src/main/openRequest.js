// The body of the sidecar's `open` request (native/media-engine/PROTOCOL.md), from what the
// renderer asked: the protocol's fields and nothing more; the codec it opens with, and the body
// of `set_codec`. Kept apart from mediaEngine.js, which imports Electron, so it can be tested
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

// `source` is main's own reading of the configured source (openSource in mediaEngine.js).
// `codec`: openCodec's choice once the sidecar said hello; until then the first one asked for.
export function openBody(params, source, codec = null) {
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
    }
  }
}

// The body of `set_codec` (PROTOCOL.md), for a codec `open` takes.
export function setCodecBody(codec) {
  if (!OPEN_CODECS.has(codec)) {
    throw new Error('set_codec: the video codec is not H264High, H264 or AV1')
  }
  return { codec }
}
