// What the tests of video and of a stream's sound through the fake voice sidecar share: a router
// that has video, the RTP parameters of a video sink and of an audio sink as the node's `Sink`
// answer gives them, and a way to read the fake's state back. For node tests only.
import { callParams } from './fakeVoiceHarness.mjs'

const EXTENSIONS = {
  mid: 'urn:ietf:params:rtp-hdrext:sdes:mid',
  transportCc: 'http://www.ietf.org/id/draft-holmer-rmcat-transport-wide-cc-extensions-01',
  absSendTime: 'http://www.webrtc.org/experiments/rtp-hdrext/abs-send-time'
}

// The router's capabilities: Opus, H264 (Constrained Baseline), VP9 and AV1 with their RTX, and
// the header extensions with one id each.
export const VIDEO_ROUTER = {
  codecs: [
    { kind: 'audio', mimeType: 'audio/opus', clockRate: 48000, channels: 2 },
    { kind: 'video', mimeType: 'video/H264', clockRate: 90000, preferredPayloadType: 96 },
    { kind: 'video', mimeType: 'video/rtx', clockRate: 90000, parameters: { apt: 96 } },
    { kind: 'video', mimeType: 'video/VP9', clockRate: 90000, preferredPayloadType: 98 },
    { kind: 'video', mimeType: 'video/rtx', clockRate: 90000, parameters: { apt: 98 } },
    { kind: 'video', mimeType: 'video/AV1', clockRate: 90000, preferredPayloadType: 100 },
    { kind: 'video', mimeType: 'video/rtx', clockRate: 90000, parameters: { apt: 100 } }
  ],
  headerExtensions: [
    { kind: 'audio', uri: EXTENSIONS.mid, preferredId: 4 },
    { kind: 'video', uri: EXTENSIONS.mid, preferredId: 4 },
    { kind: 'video', uri: EXTENSIONS.transportCc, preferredId: 5 },
    { kind: 'video', uri: EXTENSIONS.absSendTime, preferredId: 2 }
  ]
}

// A router that numbers the mid extension 4 for audio and 9 for video.
export const SPLIT_ID_ROUTER = {
  ...VIDEO_ROUTER,
  headerExtensions: [
    { kind: 'audio', uri: EXTENSIONS.mid, preferredId: 4 },
    { kind: 'video', uri: EXTENSIONS.mid, preferredId: 9 }
  ]
}

const PAYLOAD_TYPES = { 'video/H264': 96, 'video/VP9': 98, 'video/AV1': 100 }

// The `Sink` answer's rtp_parameters for a video sink: the codec and its RTX, one encoding.
//   mime, parameters   the codec; mid; ssrc, rtxSsrc  the encoding's
//   scalabilityMode    the encoding's (absent: none)
//   rtx                false leaves the RTX codec out
export function videoRtp({
  mime = 'video/AV1',
  parameters = {},
  mid = '6',
  ssrc = 2204811763,
  rtxSsrc = 3119920471,
  scalabilityMode,
  rtx = true
} = {}) {
  const payloadType = PAYLOAD_TYPES[mime] ?? 120
  const codecs = [{ mimeType: mime, payloadType, clockRate: 90000, parameters }]
  if (rtx) {
    codecs.push({
      mimeType: 'video/rtx',
      payloadType: payloadType + 1,
      clockRate: 90000,
      parameters: { apt: payloadType }
    })
  }
  return {
    mid,
    codecs,
    headerExtensions: [],
    encodings: [
      {
        ssrc,
        ...(rtx ? { rtx: { ssrc: rtxSsrc } } : {}),
        ...(scalabilityMode ? { scalabilityMode } : {})
      }
    ],
    rtcp: { cname: 'x', reducedSize: true }
  }
}

// The `Sink` answer's rtp_parameters for an audio sink (a microphone or a stream's sound).
export function audioRtp({ mid = '3', ssrc = 30419112 } = {}) {
  return {
    mid,
    codecs: [{ mimeType: 'audio/opus', payloadType: 100, clockRate: 48000, channels: 2 }],
    headerExtensions: [],
    encodings: [{ ssrc }],
    rtcp: { cname: 'x', reducedSize: true }
  }
}

// open_voice's parameters for a call that receives pictures.
export const videoCallParams = (overrides = {}) =>
  callParams({ router_rtp_capabilities: VIDEO_ROUTER, video: true, ...overrides })

// The fake's state as its requests left it (see fakeVoiceSidecar.mjs, `{ state: true }`).
export function askState(rig, timeoutMs = 15_000) {
  const child = rig.latest()
  return new Promise((resolve, reject) => {
    const on = (message) => {
      if (!message?.state) return
      clearTimeout(timer)
      child.off('message', on)
      resolve(message.state)
    }
    const timer = setTimeout(() => {
      child.off('message', on)
      reject(new Error('the fake gave no state in time'))
    }, timeoutMs)
    child.on('message', on)
    child.send({ state: true })
  })
}
