// Which received pictures and streams' sounds the native call receives (its voice process
// decodes, presents and plays them), and what becomes of one that fails there. soup/index.js
// asks receivePath before it makes a sink and sends every failure of a native picture or a
// stream's sound to the one controller made by createNativeStreamFailures; nothing else
// decides either. No browser API here, so node:test drives it.
//   node --test src/renderer/src/lib/soup/nativeStreams.test.mjs
import { SourceType } from './protocol.js'

// What a picture or a stream's sound that fails in the voice process becomes:
//   true   it moves to Chromium's receive path with its other half (a share's picture and its
//          sound go together), and stays there for the rest of the call; the other streams stay
//          native. The process going moves every one.
//   false  its sink is closed at the node, its tile says that the stream failed, and watching
//          it again tries the native path again.
// The voice's own move when the process goes is not this switch's.
export const NATIVE_STREAM_FALLBACK = true

// The source list's codec names (protocol.js, VideoCodec) as the sidecar names them in
// hello.video.decode.
const SIDECAR_CODECS = Object.freeze({ H264: 'H264', H264High: 'H264High', Vp9: 'VP9', Av1: 'AV1' })

export function sidecarCodec(codec) {
  return Object.hasOwn(SIDECAR_CODECS, codec) ? SIDECAR_CODECS[codec] : null
}

// The kind a picture's sink is added with (add_video_sink's `kind`), or null for a source that is
// no picture.
export function videoSinkKind(sourceKind) {
  if (sourceKind === SourceType.Webcam) return 'webcam'
  if (sourceKind === SourceType.Stream) return 'stream'
  return null
}

// Whether the native call can take this picture: 'native' or 'chromium'.
//   picture  the channel's source of the picture ({ kind, codec }); for a stream's sound, its
//            stream's picture (a stream's sound goes where its picture goes)
//   video    what the call receives pictures with: hello.video ({ decode, surfaces }) of a call
//            opened with video whose window's frame channel is up, or null
// A share in H264, H264High, VP9 or AV1 with a decoder of either kind; a webcam in H264 with
// either, in VP9 with software (its spatial layers are decoded in software). A webcam in AV1 is
// sent in spatial layers, which the process does not receive; VP8 never. Everything else, and
// everything without `video`, stays with Chromium.
export function picturePath(picture, video) {
  if (video?.surfaces !== true || !Array.isArray(video.decode)) return 'chromium'
  const codec = sidecarCodec(picture?.codec)
  const decoders = codec ? video.decode.find((entry) => entry?.codec === codec) : null
  if (!decoders) return 'chromium'
  const either = decoders.hardware === true || decoders.software === true
  if (picture.kind === SourceType.Stream) return either ? 'native' : 'chromium'
  if (picture.kind === SourceType.Webcam) {
    if (codec === 'H264') return either ? 'native' : 'chromium'
    if (codec === 'VP9') return decoders.software === true ? 'native' : 'chromium'
  }
  return 'chromium'
}

// The test harness's own input to the choice of path: while set, every picture and stream's sound
// received from now on goes to Chromium whatever the call can decode, so a scenario can compare
// the two paths with voice native. Held in memory only; nothing a user can reach sets it (the test
// hooks, installed only under the harness, are its one setter).
let harnessReceiveOnChromium = false

export function setHarnessReceiveOnChromium(on) {
  harnessReceiveOnChromium = on === true
}

export function harnessKeepsReceiveOnChromium() {
  return harnessReceiveOnChromium
}

// The key a stream is kept off the native path by after a failure: a share's stream key (its
// picture and its sound share it, and a codec change keeps it), a webcam's source id.
export function streamFailureKey(source) {
  if (!source) return null
  return source.streamKey ?? source.node ?? null
}

// The one place a failure of a native picture or stream's sound is decided. soup/index.js gives
// what it does with its sinks:
//   release(sourceId)     the sink of that source goes, here, in the process and at the node; its
//                         picture's track ends. Nothing for a source held on no path
//   receive(sourceId)     receives that source again if it is still wanted, by receivePath
//   showFailed(sourceId)  the tile of that picture says that its stream failed, and its watch goes
//   partnerOf(sourceId)   the source ids of the other half of the same stream (a share's picture
//                         for its sound, and the other way round)
//   keyOf(sourceId)       streamFailureKey of that source, or null when it is gone
// `fallback`: NATIVE_STREAM_FALLBACK unless a test injects another.
export function createNativeStreamFailures({
  fallback = NATIVE_STREAM_FALLBACK,
  release,
  receive,
  showFailed,
  partnerOf = () => [],
  keyOf = () => null,
  log = console
}) {
  // Stream keys and webcam source ids that stay with Chromium for the rest of this call.
  const keptOff = new Set()
  // The keys that moved to Chromium because the process went. A new call tries them natively
  // again, so they are not kept off; only the overlay says that they moved.
  const movedWithCall = new Set()
  // Why each key of either set moved, for the overlay.
  const reasons = new Map()
  // How often each key failed in this call, with either setting: a sink made natively lands only
  // if its key did not fail while it was made.
  const failureCounts = new Map()

  function counted(key) {
    if (key != null) failureCounts.set(key, (failureCounts.get(key) ?? 0) + 1)
  }

  function settle(ids) {
    for (const id of ids) release(id)
    if (fallback) {
      for (const id of ids) receive(id)
      return
    }
    for (const id of ids) showFailed(id)
  }

  return {
    get fallback() {
      return fallback
    },
    // A picture or a stream's sound of the native call failed there (a refused add_video_sink
    // or add_sink, video_sink_failed, the frame channel gone): it and the other half of its
    // stream move or fail together.
    failed(sourceId, reason) {
      const ids = [sourceId, ...partnerOf(sourceId).filter((id) => id !== sourceId)]
      const key = keyOf(sourceId)
      counted(key)
      if (fallback && key != null) {
        keptOff.add(key)
        reasons.set(key, reason)
      }
      log.warn(
        `[nativeStreams] Source ${sourceId} failed in the voice process (${reason}); ` +
          (fallback ? 'its stream moves to Chromium' : 'its stream is closed')
      )
      settle(ids)
    },
    // The voice process went: every picture and stream's sound it held (`sourceIds`) moves or
    // fails. Their sinks went with its transport.
    callGone(sourceIds, reason) {
      const ids = [...new Set(sourceIds)]
      if (ids.length === 0) return
      for (const key of new Set(ids.map((id) => keyOf(id)))) {
        counted(key)
        if (fallback && key != null) {
          movedWithCall.add(key)
          if (!keptOff.has(key)) reasons.set(key, reason)
        }
      }
      log.warn(
        `[nativeStreams] The voice process went (${reason}) with ${ids.length} stream sink(s); ` +
          (fallback ? 'they move to Chromium' : 'they are closed')
      )
      settle(ids)
    },
    // Whether a source of this key stays with Chromium for the rest of the call.
    keptOff(key) {
      return key != null && keptOff.has(key)
    },
    // Whether a source of this key moved to Chromium after a failure (its own, or the process's)
    // and has not tried the native path again since. The overlay says so.
    fellBack(key) {
      return key != null && (keptOff.has(key) || movedWithCall.has(key))
    },
    // Why a source of this key fell back (fellBack), or null.
    reasonOf(key) {
      return (key != null && reasons.get(key)) || null
    },
    // How often a source of this key failed in this call. A sink made natively compares it from
    // before it was asked for to when it lands: a failure of its stream meanwhile keeps it off.
    failuresOf(key) {
      return (key != null && failureCounts.get(key)) || 0
    },
    // A new native call: every stream may try the native path again.
    reset() {
      keptOff.clear()
      movedWithCall.clear()
      reasons.clear()
      failureCounts.clear()
    }
  }
}
