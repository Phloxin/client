// Which video codecs a screen share tries, best first, on Chromium's path (soup/screenShare.js)
// and on the native engine's (soup/nativeShare.js). Kept apart from screenShare.js so it can be
// tested on its own.
//   node --test src/renderer/src/lib/soup/nativeCodec.test.mjs
//
// The person's choice (the picker's Preferred Codec, else PREFER_SCREENSHARE_CODEC) is a
// preference: it puts its codecs first, and a share still steps down from them as one without a
// choice does. Codecs are named as the voice node names them (VideoCodec: Av1, Vp9, H264High,
// H264, Vp8); the sidecar's own names differ for AV1 (sidecarCodecName).

// The codecs the sidecar can send, by its protocol's names, and their mime types.
const NATIVE_CODEC_MIME = Object.freeze({
  H264High: 'video/h264',
  H264: 'video/h264',
  AV1: 'video/av1'
})
// VideoCodec → the sidecar's name for it.
const SIDECAR_CODEC = Object.freeze({ H264High: 'H264High', H264: 'H264', Av1: 'AV1' })
// Every choice the picker or PREFER_SCREENSHARE_CODEC can express, and the codecs it means,
// best first: H.264 is High, then Baseline.
const PREFERENCE_CODECS = Object.freeze({
  H264: ['H264High', 'H264'],
  AV1: ['Av1'],
  VP9: ['Vp9'],
  VP8: ['Vp8']
})
// Without a preference. Chromium: AV1 and VP9 for their temporal layers, H264 only after them.
// Native: H264 only; AV1 there is had by asking for it.
const CHROMIUM_ORDER = Object.freeze(['Av1', 'Vp9', 'H264High', 'H264', 'Vp8'])
const NATIVE_ORDER = Object.freeze(['H264High', 'H264'])

function preferenceName(value) {
  const name = typeof value === 'string' ? value.trim().toUpperCase() : ''
  return Object.hasOwn(PREFERENCE_CODECS, name) ? name : null
}

// The preference: 'H264', 'AV1', 'VP9', 'VP8' or null. The picker's choice when it is not
// automatic, else the variable.
export function screenPreference(codecPref, envCodec) {
  return preferenceName(codecPref) ?? preferenceName(envCodec)
}

// Of the preferred codecs, those this session saw come up as a software encoder on Chromium's
// path, which therefore go behind the others (screenCodecOrder). Empty without a preference.
export function preferredCodecsSeenSoftware({
  codecPref = 'auto',
  envCodec = null,
  softwareSeen = []
} = {}) {
  const preferred = PREFERENCE_CODECS[screenPreference(codecPref, envCodec)] ?? []
  const software = new Set(softwareSeen)
  return preferred.filter((name) => software.has(name))
}

// Which of the session's software marks a share that measured a software encoder on Chromium's
// path sets as it steps down: 'H264High', 'Av1Vp9' (AV1 and VP9 together), or null for none.
//   codec          the codec of the producer that measured it (a VideoCodec name)
//   firstOfShare   whether that producer was the share's first
// High is marked only by a share that started on it. A High producer made by a step-down
// within a share can come up software for a reason that says nothing of a share that starts on
// High (Chromium's GPU process has been seen to die as an AV1 share started, and the High
// producer made after it got OpenH264), and one such share must not keep High off for the rest
// of the session: the next share that starts on High measures it again. The step down from it
// to Baseline still happens. The AV1/VP9 mark keeps its rule: any producer that measured it
// sets it.
export function screenSoftwareMark(codec, { firstOfShare = false } = {}) {
  if (codec === 'H264High') return firstOfShare ? 'H264High' : null
  return 'Av1Vp9'
}

//   path           'native' or 'chromium'
//   codecPref      the picker's 'auto', 'h264' or 'av1'
//   envCodec       PREFER_SCREENSHARE_CODEC as the preload gives it ('H264', 'AV1', 'VP9',
//                  'VP8'), or null
//   allowed(name)  whether the channel takes video in that codec
//   canSend(name)  whether this path can produce that codec: on Chromium an entry in the
//                  device's send capabilities, natively the sidecar's hello.codecs. While no
//                  sidecar has said hello, true: the main process checks it at `open`
//   softwareSeen   the codecs this session saw come up as a software encoder on Chromium's
//                  path. Each goes behind every codec not seen so, whatever the preference,
//                  except VP8, which is always last on Chromium's path: it is a software
//                  encoder too, and worse than VP9. The native path has hardware encoders only
//                  and ignores it
// Returns the codecs to try, best first. On the native path an empty list means the native
// engine cannot carry this share.
export function screenCodecOrder({
  path,
  codecPref = 'auto',
  envCodec = null,
  allowed = () => true,
  canSend = () => true,
  softwareSeen = []
} = {}) {
  const preference = screenPreference(codecPref, envCodec)
  let order
  if (path === 'native') {
    // A preference for a codec the sidecar has not got leaves H264, still native.
    order = preference === 'AV1' ? ['Av1', ...NATIVE_ORDER] : [...NATIVE_ORDER]
  } else {
    const preferred = PREFERENCE_CODECS[preference] ?? []
    const ranked = [...preferred, ...CHROMIUM_ORDER.filter((name) => !preferred.includes(name))]
    const software = new Set(softwareSeen)
    // VP8 is a software encoder and the weakest codec here: last, unless it is what was asked for.
    const last = preferred.includes('Vp8') ? [] : ['Vp8']
    const rest = ranked.filter((name) => !last.includes(name))
    order = [
      ...rest.filter((name) => !software.has(name)),
      ...rest.filter((name) => software.has(name)),
      ...last
    ]
  }
  return order.filter((name) => allowed(name) && canSend(name))
}

// The codec a native share changes to when the sidecar's encoder did not open in `failed` (the
// sidecar's name for it): the first after it in `order` (the VideoCodec names the share started
// with, best first) that the channel still allows, or null when there is none. One not in
// `order` has none after it.
export function nextNativeCodec(order, failed, allowed = () => true) {
  const list = Array.isArray(order) ? order : []
  const index = list.findIndex((name) => sidecarCodecName(name) === failed)
  if (index < 0) return null
  return list.slice(index + 1).find((name) => allowed(name)) ?? null
}

// The Windows sidecar opens the encoder of the share's first codec inside `open`, so an encoder
// that will not open in that codec fails the open, fatally, and that sidecar ends with its
// capture. Its message then reads "open: source: h264_qsv on <adapter>: open h264_qsv: <FFmpeg's
// error>" (h264_nvenc alike). An FFmpeg without the encoder, options it did not take, or no Quick
// Sync device fail the open in other words, and no other codec would open there either.
const WINDOWS_ENCODER_DID_NOT_OPEN = /\bopen: source: (h264_qsv|h264_nvenc) on .+: open \1: /

// The codec a native share whose `open` failed is opened again in, on a new sidecar: on Windows,
// when the encoder would not open in `failed` (the sidecar's name for the codec asked for), the
// next of `order` the channel still allows (nextNativeCodec). Null for any other platform (Linux
// hears of it as encoder_failed and changes codec on the same capture; a new sidecar there would
// be a second portal dialog), any other failure, or no codec left: the share goes to Chromium.
//   platform   the app's process.platform (the preload's)
//   message    the failed open's error message, as the renderer got it
export function nativeOpenRetryCodec({
  platform,
  message,
  order,
  failed,
  allowed = () => true
} = {}) {
  if (platform !== 'win32') return null
  if (typeof message !== 'string' || !WINDOWS_ENCODER_DID_NOT_OPEN.test(message)) return null
  return nextNativeCodec(order, failed, allowed)
}

// VideoCodec → the sidecar's name for it, or null for one it cannot send.
export function sidecarCodecName(codec) {
  return Object.hasOwn(SIDECAR_CODEC, codec) ? SIDECAR_CODEC[codec] : null
}

// The sidecar's 'H264High', 'H264' or 'AV1' → its mime type, or null.
export function nativeCodecMime(codec) {
  return Object.hasOwn(NATIVE_CODEC_MIME, codec) ? NATIVE_CODEC_MIME[codec] : null
}

// The sidecar's codec name as the share's labels show codecs (streamStats.js codecLabel).
export function nativeCodecLabel(codec) {
  return codec === 'H264High' ? 'H264 High' : codec
}
