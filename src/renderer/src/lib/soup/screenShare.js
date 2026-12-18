import { startScreenAudio, onScreenAudioError } from '../screenAudio'
import { detachRtpSender } from '../mediaRecovery'
import { MUSIC_AUDIO_BITRATE } from '../micAudioProfile'
import { screenCodecOptionsFor, screenEncodingFor } from '../screenVideoProfile'
import { createSerialQueue } from '../serialQueue'
import {
  SCREEN_MUTE_STALL_MS,
  SCREEN_RECOVERY_STABILITY_MS,
  nextRecoveryDelay,
  screenRecoveryDecision,
  shouldRecoverOnMuteStall
} from './screenShareRecovery'
import { codecLabel, computeOutboundVideoSample } from '../streamStats'
import {
  NativeCaptureEndedError,
  captureNativeScreen,
  nativeEngineStatus,
  nativeShareSource,
  startNativeShare
} from './nativeShare'
import { nativeShareAudioRequest } from './nativeShareAudio'
import {
  nativeOpenRetryCodec,
  nextNativeCodec,
  preferredCodecsSeenSoftware,
  screenCodecOrder,
  screenSoftwareMark,
  sidecarCodecName
} from './nativeCodec'
import {
  videoCodecForMime,
  videoCodecMime,
  videoCodecOf,
  videoCodecOfRtpParameters
} from './protocol'
import { SHARE_RATE_INTERVAL_MS, chromiumRateSample, createShareRateLog } from './shareRate'
import { releaseShareStream, setShareStreamKey } from './shareStream'
import { stopStreamTracks } from './streamTracks'

let getDevice = () => null
let getProducerTransport = () => null
let getCallbacks = () => ({})
let closeServerProducer = async () => {}
// Whether the channel takes video in this codec, by its VideoCodec name: H264High
// and H264 are told apart (see VoiceChannelState.allowsVideoCodec).
let videoCodecAllowed = () => true
// A screen share publishes into a stream the backend authorized: createStream
// asks for one and resolves with its key, and releaseStream hands it back when
// the share stops (soup/index.js, "Our own stream"). Cameras need neither.
let createStream = async () => {
  throw new Error('Screen streams are not configured')
}
let releaseStream = () => {}
// The owner's pause of one of our sources on the server (SetSourcePaused).
let setSourcePaused = async () => false
let localProducerIds = new Set()
// A native share's own send transport on the session: soup/index.js's
// available, routerCapabilities and create.
let auxTransport = null

export function configureScreenShare(dependencies = {}) {
  if (dependencies.auxTransport) auxTransport = dependencies.auxTransport
  if (dependencies.getDevice) getDevice = dependencies.getDevice
  if (dependencies.getProducerTransport) getProducerTransport = dependencies.getProducerTransport
  if (dependencies.getCallbacks) getCallbacks = dependencies.getCallbacks
  if (dependencies.closeServerProducer) closeServerProducer = dependencies.closeServerProducer
  if (dependencies.videoCodecAllowed) videoCodecAllowed = dependencies.videoCodecAllowed
  if (dependencies.createStream) createStream = dependencies.createStream
  if (dependencies.releaseStream) releaseStream = dependencies.releaseStream
  if (dependencies.setSourcePaused) setSourcePaused = dependencies.setSourcePaused
  if (dependencies.localProducerIds) localProducerIds = dependencies.localProducerIds
}

// One live share per kind: a screen share and a camera can run side by side.
// Both slots share the claim and produce queues, so the two never produce at once.
const shares = { screen: null, camera: null }
const enqueueShareClaim = createSerialQueue()
const enqueueShareProduce = createSerialQueue()

// Native capture dying mid-share (utility process crash, PipeWire/WASAPI
// device loss) degrades the share to video-only instead of tearing it down:
// close the audio producer, surface the reason to the active channel UI.
onScreenAudioError(({ message }) => {
  console.error('[Soup] Screen audio capture failed:', message)
  const ctx = shares.screen
  if (!ctx) return

  const audioProducer = ctx.audioProducer
  ctx.audioProducer = null
  if (audioProducer) {
    closeLocalProducer(audioProducer)
    void closeServerProducer(audioProducer.id)
  }

  const nativeAudio = ctx.nativeAudio
  const audioTrack = ctx.audioTrack
  ctx.nativeAudio = null
  ctx.audioTrack = null
  audioTrack?.stop()
  nativeAudio?.stop().catch(() => {})
  if (isActiveShare(ctx) && ctx.producer) {
    getCallbacks().onScreenAudioError?.(message)
  }
})

// ─── Video codec + encoder tuning helpers (screen + camera) ──────
// SVC layering. 'L3' = 3 spatial layers (quarter → full res), 'T3' = 3
// temporal (fps) layers; '_KEY' shares the keyframe across spatial layers for
// cleaner switching. setVideoStreamRoles() forwards a given consumer only the
// layer its view needs. Cameras always use the full mode (native resolution,
// no picker choice).
const VIDEO_SCALABILITY_MODE = 'L3T3_KEY'

// Screen shares deliberately have only temporal SVC (never spatial SVC or
// simulcast): sharp text needs the whole bitrate budget at full resolution.
// AV1/VP9 may support up to three temporal layers; H.264 must always remain
// plain because MediaFoundation rejects scalabilityMode on its screen encoder.
const SCREEN_SVC_RUNGS = ['L1T3', 'L1T2', 'plain']
const SCREEN_SVC_VERDICT_PREFIX = 'screenSvcVerdict:'

function screenCodecMime(codec) {
  return codec?.mimeType?.toLowerCase() ?? ''
}

function supportsScreenTemporalSvc(codec) {
  return /^video\/(av1|vp9)$/i.test(codec?.mimeType ?? '')
}

function screenSvcRungsFor(codec, startRung) {
  const rungs = supportsScreenTemporalSvc(codec) ? SCREEN_SVC_RUNGS : ['plain']
  const startIndex = startRung == null ? 0 : rungs.indexOf(startRung)
  return startIndex >= 0 ? rungs.slice(startIndex) : rungs
}

// Chromium's WebRTC sender is the only path that can use temporal SVC. Keep
// screenEncodingFor() bitrate/framerate-only: the native AV1 screen encoder
// reuses that helper with its intentionally plain RTP encoding.
function chromiumScreenEncodingFor(codec, rung, { width, height, fps, optimizeFor }) {
  const encoding = screenEncodingFor({ width, height, fps, codec, optimizeFor })
  const scalabilityMode = supportsScreenTemporalSvc(codec) && rung !== 'plain' ? rung : undefined
  return scalabilityMode ? { ...encoding, scalabilityMode } : encoding
}

// A video codec from the loaded device's sending capabilities, by VideoCodec
// name. The codec passed to produce() MUST come from sendRtpCapabilities: the
// legacy rtpCapabilities getter aliases the receiving capabilities, whose H.264
// profile variants may not match what this device can send. The router lists
// H264 twice: H264High is the entry whose profile is High, H264 one that is not,
// whatever their order. undefined when there is none.
function sendCapabilityCodec(name) {
  const mime = videoCodecMime(name)
  if (!mime) return undefined
  return getDevice()?.sendRtpCapabilities?.codecs?.find(
    (c) => c.kind === 'video' && c.mimeType?.toLowerCase() === mime && videoCodecOf(c) === name
  )
}

// The same, by mime type, which names the plain codec: video/h264 is never the
// High entry, so a camera keeps H264's Baseline entry.
//
// A codec the channel doesn't allow counts as no match: the voice server
// refuses video in a codec that some member can't decode.
function findVideoCodec(mime) {
  const name = videoCodecForMime(mime)
  if (!name || !videoCodecAllowed(name)) return undefined
  return sendCapabilityCodec(name)
}

// The video codec a producer actually negotiated (its first non-RTX codec).
function negotiatedVideoMime(producer) {
  return producer?.rtpParameters?.codecs?.find((c) => !c.mimeType?.toLowerCase().endsWith('/rtx'))
    ?.mimeType
}

// Set once a share's measured encoder came up software for AV1/VP9 (see
// maybeDowngradeScreenCodec): future shares then start on H.264 directly instead
// of re-running ~9s of libaom pain each time. This is the capability check —
// driven by the encoder the machine actually produced, not GPU-model sniffing.
// ponytail: sticky for this renderer session once set; cleared by
// resetScreenCodecPreference() when the encoder landscape changes (e.g. the
// hardware-acceleration toggle) so AV1 is re-probed.
const SCREEN_H264_KEY = 'screenPreferH264'
const SCREEN_H264_CACHE_VERSION_KEY = 'screenPreferH264Version'
// The same for H.264 High: set once a share that started on High measured a
// software encoder, so later shares start on Baseline (screenSoftwareMark).
const SCREEN_H264_HIGH_SOFTWARE_KEY = 'screenSoftwareH264High'

function screenSvcVerdictKey(codec) {
  const mime = screenCodecMime(codec)
  return supportsScreenTemporalSvc(codec) && mime ? `${SCREEN_SVC_VERDICT_PREFIX}${mime}` : null
}

// sessionStorage may be unavailable in unusual/private renderer contexts, so
// every access is guarded; these caches are best-effort optimizations only.
function sessionVerdict(key) {
  return {
    get() {
      try {
        return sessionStorage.getItem(key)
      } catch {
        return null
      }
    },
    set(value) {
      try {
        sessionStorage.setItem(key, value)
      } catch {
        // Ignore; callers re-probe when the cache is missing.
      }
    },
    clear() {
      try {
        sessionStorage.removeItem(key)
      } catch {
        // Ignore; the next renderer session re-probes.
      }
    }
  }
}

function cachedScreenSvcRung(codec) {
  const key = screenSvcVerdictKey(codec)
  if (!key) return null
  const rung = sessionVerdict(key).get()
  return screenSvcRungsFor(codec).includes(rung) ? rung : null
}

function cacheScreenSvcRung(codec, rung) {
  const key = screenSvcVerdictKey(codec)
  if (!key || !screenSvcRungsFor(codec).includes(rung)) return
  sessionVerdict(key).set(rung)
}

function clearScreenSvcRungStorage() {
  try {
    const keys = []
    for (let index = 0; index < sessionStorage.length; index++) {
      const key = sessionStorage.key(index)
      if (key?.startsWith(SCREEN_SVC_VERDICT_PREFIX)) keys.push(key)
    }
    for (const key of keys) sessionStorage.removeItem(key)
  } catch {
    // Best-effort cleanup; ignore when storage is unavailable.
  }
}

// This is an optimization, not durable hardware capability knowledge. GPU
// process startup, driver state, and feature flags can differ across app
// launches (especially the first launch after an update), so a software result
// must not permanently pin future processes to H.264. Keep the optimization for
// later shares in this renderer, but force every fresh renderer to probe AV1.
function clearScreenCodecPreferenceStorage() {
  try {
    // Remove values written by older builds which incorrectly persisted this
    // decision across app restarts.
    localStorage.removeItem(SCREEN_H264_KEY)
    localStorage.removeItem(SCREEN_H264_CACHE_VERSION_KEY)
    sessionStorage.removeItem(SCREEN_H264_KEY)
    sessionStorage.removeItem(SCREEN_H264_HIGH_SOFTWARE_KEY)
  } catch {
    // localStorage is unavailable only in unusual/private renderer contexts;
    // the normal codec probe still works without the optimization cache.
  }
  clearScreenSvcRungStorage()
}

clearScreenCodecPreferenceStorage()

function hasScreenCodecPreference() {
  return sessionVerdict(SCREEN_H264_KEY).get() === '1'
}

// The codecs this session saw come up as a software encoder (soup/nativeCodec.js,
// softwareSeen): AV1 and VP9 together, as one verdict, and H.264 High on its own.
function screenSoftwareSeen() {
  return [
    ...(hasScreenCodecPreference() ? ['Av1', 'Vp9'] : []),
    ...(sessionVerdict(SCREEN_H264_HIGH_SOFTWARE_KEY).get() === '1' ? ['H264High'] : [])
  ]
}

// Forget the session's "AV1 is software here → use H.264" verdict, and the one
// for H.264 High, so the next share re-probes them from scratch. Call when
// something that changes which encoders exist has changed — notably toggling
// hardware acceleration, after which AV1 that was software may now be hardware
// (or vice-versa).
export function resetScreenCodecPreference() {
  try {
    sessionStorage.removeItem(SCREEN_H264_KEY)
    sessionStorage.removeItem(SCREEN_H264_HIGH_SOFTWARE_KEY)
    localStorage.removeItem(SCREEN_H264_KEY)
    localStorage.removeItem(SCREEN_H264_CACHE_VERSION_KEY)
  } catch {
    // Ignore storage failures; the next renderer session will still probe AV1.
  }
  clearScreenSvcRungStorage()
}

// The preferred screen codec from PREFER_SCREENSHARE_CODEC=H264|AV1|VP9|VP8
// (normalized in preload), or null. Like the picker's choice, which wins over it
// when it isn't 'auto', it only puts its codec first: a share steps down from it
// as from any other (soup/nativeCodec.js).
const ENV_SCREEN_CODEC =
  (typeof window !== 'undefined' && window.api?.preferScreenshareCodec) || null

// The screen share's codecs on Chromium's path, best first, as device entries
// (soup/nativeCodec.js has the order): the preferred codec's first, AV1, VP9,
// H.264 High, H.264, VP8 after, each only where the channel allows it and the
// device can send it, and those this session saw as a software encoder last.
// Chromium AV1/VP9 starts on a temporal-SVC rung and falls through L1T3 → L1T2 →
// plain when needed; H.264 always stays plain. Sender stats remain the final
// HW/SW verdict because a positive MediaCapabilities answer is not reliable on
// Windows/RDNA3.
function screenCodecNames(ctx) {
  return screenCodecOrder({
    path: 'chromium',
    codecPref: ctx?.codecPref,
    envCodec: ENV_SCREEN_CODEC,
    allowed: videoCodecAllowed,
    canSend: (name) => sendCapabilityCodec(name) != null,
    softwareSeen: screenSoftwareSeen()
  })
}

function screenCodecCandidates(ctx) {
  const names = screenCodecNames(ctx)
  // Said once a share: a preferred codec that a software verdict of this session
  // moved back.
  const skipped = preferredCodecsSeenSoftware({
    codecPref: ctx?.codecPref,
    envCodec: ENV_SCREEN_CODEC,
    softwareSeen: screenSoftwareSeen()
  }).filter((name) => names.includes(name))
  if (skipped.length > 0 && !skipped.includes(names[0]) && ctx && !ctx.softwareSkipLogged) {
    ctx.softwareSkipLogged = true
    console.log(
      `[Soup] Preferred screen codec ${skipped.join('/')} skipped: it came up as a software ` +
        'encoder earlier in this session'
    )
  }
  return names.map(sendCapabilityCodec)
}

// Camera codec verdicts are deliberately independent from screen verdicts. A
// renderer that had to use software AV1 for screenshare may still have a good
// hardware VP9 camera encoder (and vice versa). Keep this session-only so a
// different Chromium/GPU process gets a fresh probe.
const CAMERA_H264_KEY = 'cameraPreferH264'

function hasCameraCodecPreference() {
  return sessionVerdict(CAMERA_H264_KEY).get() === '1'
}

export function resetCameraCodecPreference() {
  sessionVerdict(CAMERA_H264_KEY).clear()
}

function cacheCameraCodecPreference() {
  sessionVerdict(CAMERA_H264_KEY).set('1')
}

// Webcam prefers VP9 for real spatial layer rationing, unless this renderer has
// already measured a software/struggling VP9 encoder. H.264 is the efficient
// hardware fallback and gets two simulcast encodings; AV1 remains a last
// compatibility fallback only.
function pickCameraCodec() {
  const vp9 = findVideoCodec('video/vp9')
  const h264 = findVideoCodec('video/h264')
  const av1 = findVideoCodec('video/av1')
  if (hasCameraCodecPreference() && h264) return h264
  return vp9 ?? h264 ?? av1 ?? findVideoCodec('video/vp8')
}

// Log the codec the SFU actually negotiated, and warn when it's one without
// spatial SVC. VP8/H264 have no spatial layers, so 'L3T3_KEY' degrades to
// temporal-only and setVideoStreamRoles() can't tier thumbnail/focus resolution.
function logNegotiatedVideoCodec(producer, scalabilityMode) {
  const mimeType = negotiatedVideoMime(producer)
  console.log('[Soup] Video codec negotiated:', mimeType)

  // Spatial layer count is the 'L' number in the mode (e.g. 'L3T3_KEY' → 3).
  const spatialLayers = Number(/^L(\d+)/.exec(scalabilityMode ?? '')?.[1] ?? 1)
  if (spatialLayers > 1 && /^video\/(vp8|h264)$/i.test(mimeType ?? '')) {
    console.warn(
      `[Soup] ${mimeType} has no spatial SVC — thumbnail/focus resolution tiering ` +
        'will not work (temporal layers only).'
    )
  }
}

// Poll the video sender's outbound-rtp stats every 3s and report to onStats:
// codec + whether the encoder is hardware or software (encoderImplementation, e.g.
// 'libaom' = software AV1) for the sharer's HW/SW tile badge, and qualityLimitationReason
// ('cpu' = the encoder can't keep up) which drives maybeDowngradeScreenCodec.
// Also logged in dev. onReport, when given, gets each report as it is (the screen share's
// frame rate line, shareRate.js). Returns a stop function, which the share keeps as
// ctx.statsStop.
function startEncoderStatsLog(producer, onStats, onReport) {
  const sender = producer.rtpSender
  if (!sender?.getStats) return
  const previousByOutboundId = new Map()
  const id = setInterval(async () => {
    try {
      const stats = await sender.getStats()
      try {
        onReport?.(stats)
      } catch {
        // The line never costs the share's own statistics.
      }
      const sample = computeOutboundVideoSample(stats, previousByOutboundId)
      if (!sample) return

      if (import.meta.env.DEV) {
        console.log(
          `[Soup] encoder: ${sample.implementation ?? '?'} ` +
            `(${sample.activeEncodings} active encoding${sample.activeEncodings === 1 ? '' : 's'})` +
            ` | limited by: ${sample.qualityLimitationReason ?? '?'}` +
            ` | ${sample.width ?? '?'}x${sample.height ?? '?'}` +
            `@${Math.round(sample.fps ?? 0)}fps` +
            (sample.encodeMsPerFrame != null
              ? ` | ${sample.encodeMsPerFrame.toFixed(1)}ms/frame`
              : '') +
            (sample.sendKbps != null ? ` | ${sample.sendKbps.toFixed(0)}kbps` : '') +
            (sample.rttMs != null ? ` | RTT ${sample.rttMs.toFixed(0)}ms` : '')
        )
      }

      onStats?.({ codec: codecLabel(producer.rtpParameters), ...sample })
    } catch {
      // getStats can reject transiently around teardown — ignore.
    }
  }, 3000)
  return () => clearInterval(id)
}

// ─── Adaptive screen-share SVC fallback ──────────────────────────
// AV1/VP9 start at L1T3 and use an explicit rung state machine. A hard
// produce()/setParameters() failure tries the next rung with the same capture
// track; a software verdict first steps down within the codec, and only a plain
// AV1/VP9 share falls to H.264 (High, then Baseline), preferred or not. H.264 High
// falls to Baseline, the last step. Sustained CPU pressure retains its existing
// direct H.264 fallback. Each successful rung is cached per session.
const CPU_STRIKES_TO_DOWNGRADE = 3 // ~3 polls × 3s ≈ 9s of sustained cpu limiting
const SCREEN_FALLBACK_BASE_COOLDOWN_MS = 5000
const SCREEN_FALLBACK_MAX_COOLDOWN_MS = 300_000

function shareSupersededError() {
  const error = new Error('Screen share request was superseded')
  error.code = 'SCREEN_SHARE_SUPERSEDED'
  return error
}

function isShareSupersededError(error) {
  return error?.code === 'SCREEN_SHARE_SUPERSEDED'
}

// The voice server refused the source for want of a publish lease (the stream
// expired, ended, or was never ours). No other rung or codec changes that, so
// the fallbacks stop here instead of renegotiating every candidate.
function isStreamDeniedError(error) {
  return error?.denied === true
}

function isActiveShare(ctx) {
  return shares[ctx.type] === ctx && !ctx.stopped
}

// Closes one of our producers here and forgets its id; the server's side is the caller's.
function closeLocalProducer(producer) {
  producer.close()
  localProducerIds.delete(producer.id)
}

// Ends a capture's sidecar that no native share took over.
function closeNativeCapture(pid) {
  void window.api?.mediaEngine?.close?.(pid).catch(() => {})
}

// getDisplayMedia's video constraints for the share's requested size and rate.
function displayVideoConstraints({ width, height, fps }) {
  return {
    frameRate: { ideal: fps, max: fps },
    width: { ideal: width, max: width },
    height: { ideal: height, max: height }
  }
}

// The capture's own size and rate, else the ones asked for; the rate never above the one asked for.
function applyCaptureSettings(ctx, track) {
  const { width, height, fps } = ctx.requestedVideo
  const settings = track.getSettings()
  ctx.width = settings.width > 0 ? settings.width : width
  ctx.height = settings.height > 0 ? settings.height : height
  ctx.fps = settings.frameRate > 0 ? Math.min(settings.frameRate, fps) : fps
}

// A codec entry's identity among a share's candidates: its VideoCodec name, which
// tells H.264 High from Baseline though both have one mime type.
function screenCodecKey(codec) {
  return videoCodecOf(codec) ?? (screenCodecMime(codec) || '__default__')
}

function screenRungKey(codec, rung) {
  return `${screenCodecKey(codec)}:${rung}`
}

function isScreenRungRejected(ctx, codec, rung) {
  return ctx.rejectedScreenRungs?.has(screenRungKey(codec, rung))
}

function rejectScreenRung(ctx, codec, rung) {
  ctx.rejectedScreenRungs?.add(screenRungKey(codec, rung))
}

function resetScreenFallbackCooldown(ctx) {
  ctx.fallbackFailureCount = 0
  ctx.fallbackCooldownUntil = 0
}

function armScreenFallbackCooldown(ctx) {
  const failureCount = ctx.fallbackFailureCount ?? 0
  const delay = Math.min(
    SCREEN_FALLBACK_MAX_COOLDOWN_MS,
    SCREEN_FALLBACK_BASE_COOLDOWN_MS * 2 ** Math.min(failureCount, 8)
  )
  ctx.fallbackFailureCount = failureCount + 1
  ctx.fallbackCooldownUntil = Date.now() + delay
  console.warn(`[Soup] Screen fallback cooling down for ${delay}ms`)
}

function screenFallbackIsCoolingDown(ctx) {
  return Date.now() < (ctx.fallbackCooldownUntil ?? 0)
}

// Serialize mediasoup produce operations across both local share slots.
// If ownership changes during the await, close only the producer just created;
// never call a global teardown that could belong to the successor share.
function produceForShare(ctx, options) {
  let rejectedAttemptSender = null
  const result = enqueueShareProduce(async () => {
    try {
      if (!isActiveShare(ctx)) throw shareSupersededError()
      const producer = await ctx.transport.produce({
        ...options,
        // Chrome creates the transceiver before later SDP work can reject. The
        // callback is invoked before that work, so keep the sender outside the
        // mediasoup Producer as a cleanup handle for handler-level failures.
        onRtpSender: (sender) => {
          rejectedAttemptSender = sender
          options.onRtpSender?.(sender)
        }
      })
      if (!isActiveShare(ctx)) {
        await discardUnadoptedShareProducer(producer)
        throw shareSupersededError()
      }
      return producer
    } catch (error) {
      if (rejectedAttemptSender) {
        try {
          await detachRtpSender(rejectedAttemptSender)
        } catch (detachError) {
          console.warn('[Soup] Failed to detach rejected screen RTP sender:', detachError)
        }
      }
      throw error
    }
  })

  return result
}

function screenEncodingCapabilityError(codec) {
  const error = new Error(
    `No viable screen encoding rung for ${codec?.mimeType ?? 'the default codec'}`
  )
  error.code = 'SCREEN_ENCODING_CAPABILITY_REJECTED'
  return error
}

// MediaCapabilities is only a negative pre-hint. Positive answers are known to
// be unreliable on Windows/RDNA3, so every accepted rung still goes through the
// sender-stats verdict. A preferred codec gets the hint as any other does.
async function hasNegativeScreenEncodingCapabilityHint(ctx, codec, encoding) {
  if (!supportsScreenTemporalSvc(codec)) return false
  const mediaCapabilities = globalThis.navigator?.mediaCapabilities
  if (typeof mediaCapabilities?.encodingInfo !== 'function') return false

  try {
    const info = await mediaCapabilities.encodingInfo({
      type: 'webrtc',
      video: {
        contentType: codec.mimeType,
        width: Math.max(1, Math.round(ctx.width)),
        height: Math.max(1, Math.round(ctx.height)),
        framerate: encoding.maxFramerate,
        bitrate: encoding.maxBitrate,
        ...(encoding.scalabilityMode ? { scalabilityMode: encoding.scalabilityMode } : {})
      }
    })
    const negative = info?.supported === false || info?.powerEfficient === false
    if (negative) {
      console.warn(
        `[Soup] Skipping ${codec.mimeType} ${encoding.scalabilityMode ?? 'plain'} screen rung ` +
          'from negative MediaCapabilities hint'
      )
    }
    return negative
  } catch {
    // Unsupported query fields or browser errors are deliberately not a verdict.
    return false
  }
}

function screenProducerOptions(ctx, codec, encoding) {
  let sender = null
  return {
    track: ctx.track,
    codec,
    encodings: [encoding],
    // A failed produce/parameter attempt must not end the capture track: the
    // next SVC rung reuses it, and stopShareContext() remains its sole owner.
    stopTracks: false,
    codecOptions: screenCodecOptionsFor(encoding),
    onRtpSender: (rtpSender) => {
      sender = rtpSender
    },
    appData: {
      produced: 'ScreenShare',
      streamKey: ctx.streamKey,
      // A fallback's candidate takes over the current source on the server.
      replaces: ctx.producer?.id ?? null,
      beforeServerProduce: async (rtpParameters) => {
        await setSenderDegradationPreference(
          sender,
          ctx.optimizeFor === 'motion' ? 'maintain-framerate' : 'maintain-resolution',
          { strict: true }
        )
        confirmScreenRung(rtpParameters, sender, encoding)
      }
    }
  }
}

async function discardUnadoptedShareProducer(producer) {
  try {
    producer.close()
  } finally {
    await closeServerProducer(producer.id)
  }
}

function screenRungExhaustedError(codec) {
  const error = new Error(
    `All screen encoding rungs were rejected for ${codec?.mimeType ?? 'the default codec'}`
  )
  error.code = 'SCREEN_ENCODING_RUNGS_EXHAUSTED'
  return error
}

// Try a codec's temporal-SVC ladder from the requested rung down to plain.
// Each candidate is fully configured before it is returned, so a failed
// produce()/setParameters() never consumes the shared capture track or becomes
// the active producer.
async function produceScreenWithFallback(ctx, codec, { startRung } = {}) {
  const firstRung = startRung ?? cachedScreenSvcRung(codec) ?? screenSvcRungsFor(codec)[0]
  const rungs = screenSvcRungsFor(codec, firstRung).filter(
    (rung) => !isScreenRungRejected(ctx, codec, rung)
  )
  if (rungs.length === 0) throw screenRungExhaustedError(codec)
  let lastError = null

  for (const rung of rungs) {
    const encoding = chromiumScreenEncodingFor(codec, rung, ctx)
    if (await hasNegativeScreenEncodingCapabilityHint(ctx, codec, encoding)) {
      rejectScreenRung(ctx, codec, rung)
      lastError = screenEncodingCapabilityError(codec)
      continue
    }

    let producer
    try {
      producer = await produceForShare(ctx, screenProducerOptions(ctx, codec, encoding))
      if (!isActiveShare(ctx) || ctx.track?.readyState === 'ended') {
        throw shareSupersededError()
      }
      cacheScreenSvcRung(codec, rung)
      return { producer, codec, rung, encoding }
    } catch (error) {
      if (producer) await discardUnadoptedShareProducer(producer)
      if (isShareSupersededError(error) || isStreamDeniedError(error)) throw error
      rejectScreenRung(ctx, codec, rung)
      lastError = error
      console.warn(
        `[Soup] Screen ${codec?.mimeType ?? 'default'} ${rung} rung failed; trying the next rung:`,
        error
      )
    }
  }

  throw lastError ?? screenEncodingCapabilityError(codec)
}

// Each codec once, by its VideoCodec name: H.264 High and Baseline are two
// candidates though they share a mime type.
function uniqueCodecs(codecs) {
  const seen = new Set()
  return codecs.filter((codec) => {
    if (!codec) return false
    // Preserve mediasoup's default-codec path for routers that advertise none
    // of our explicit AV1/VP9/H.264 candidates.
    const key = screenCodecKey(codec)
    if (seen.has(key)) return false
    seen.add(key)
    return true
  })
}

// Try each candidate codec in order until one produces. Superseded errors abort
// the whole walk; any other failure is warned and remembered so the last one is
// rethrown when no codec works.
async function produceWithCodecFallback(codecs, attemptFn, { label, noCodecMessage }) {
  let lastError = null

  for (const codec of codecs) {
    try {
      return await attemptFn(codec)
    } catch (error) {
      if (isShareSupersededError(error) || isStreamDeniedError(error)) throw error
      lastError = error
      console.warn(`[Soup] ${label} codec ${codec?.mimeType ?? 'default'} could not start:`, error)
    }
  }

  throw lastError ?? new Error(noCodecMessage)
}

// A pre-produce failure may mean AV1/VP9 is advertised but unavailable in this
// Chromium process. Exhaust that codec's rung ladder first, then try the next
// candidate (screenCodecCandidates), a preferred codec's as much as any other.
function produceInitialScreenWithFallback(ctx, candidates = screenCodecCandidates(ctx)) {
  const codecs = uniqueCodecs(candidates)
  return produceWithCodecFallback(codecs, (codec) => produceScreenWithFallback(ctx, codec), {
    label: 'Screen',
    noCodecMessage: 'No supported screen-share video codec is available'
  })
}

// Make a freshly produced candidate the context's active producer: stop the old
// stats poller, apply the caller's per-type ctx state, then close the previous
// producer locally. The candidate was produced with appData.replaces, so the
// server already swapped it in for the previous source and closed that one.
function adoptShareProducer(ctx, candidate, { applyState, scalabilityMode, onStats, rateLine }) {
  const previous = ctx.producer
  ctx.statsStop?.()
  ctx.statsStop = null
  ctx.producer = candidate.producer
  applyState?.(ctx, candidate)
  localProducerIds.add(candidate.producer.id)

  if (previous && previous !== candidate.producer) {
    closeLocalProducer(previous)
    ctx.onProducerReplaced?.({
      previousProducerId: previous.id,
      producerId: candidate.producer.id,
      codec: codecLabel(candidate.producer.rtpParameters)
    })
  }

  // The server starts a replacement with its predecessor's pause, but a pause
  // or resume that raced the swap reached the old source too late (the server
  // drops a request on a closed source). Once the share has been paused at all,
  // restate it on the successor.
  if (ctx.paused != null) {
    if (ctx.paused) candidate.producer.pause()
    else candidate.producer.resume()
    if (previous && previous !== candidate.producer) {
      void setSourcePaused(candidate.producer.id, ctx.paused)
    }
  }

  logNegotiatedVideoCodec(candidate.producer, scalabilityMode)
  // The screen share's frame rate line (shareRate.js), from the same poll's reports: a line
  // once 5 seconds have passed since the last one. Each producer starts its own.
  const rate = rateLine
    ? createShareRateLog({
        path: 'Chromium',
        codec: codecLabel(candidate.producer.rtpParameters),
        minIntervalMs: SHARE_RATE_INTERVAL_MS
      })
    : null
  ctx.statsStop = startEncoderStatsLog(
    candidate.producer,
    (stats) => {
      // A getStats() call already in flight for the replaced producer may finish
      // after its interval is cleared. Do not let that stale software verdict skip
      // a freshly selected SVC rung.
      if (ctx.producer !== candidate.producer) return
      onStats(ctx, stats)
    },
    rate &&
      ((report) => {
        // The same for the line: none for a replaced producer or a share that stopped.
        if (ctx.producer !== candidate.producer || !isActiveShare(ctx)) return
        rate.offer(chromiumRateSample(report))
      })
  )
}

function adoptScreenProducer(ctx, candidate) {
  // Whether this is the share's first producer. One that takes over from another
  // (a step-down, a move to an allowed codec, a native share moved to Chromium)
  // is not.
  const first = ctx.producer == null
  adoptShareProducer(ctx, candidate, {
    applyState: (share, adopted) => {
      share.screenCodec = adopted.codec
      share.screenSvcRung = adopted.rung
      share.screenFirstProducer = first
      share.cpuStrikes = 0
      resetScreenFallbackCooldown(share)
    },
    scalabilityMode: candidate.encoding.scalabilityMode,
    onStats: screenStatsHandler,
    rateLine: true
  })
}

function nextScreenSvcRung(ctx) {
  const rungs = screenSvcRungsFor(ctx.screenCodec)
  const current = rungs.includes(ctx.screenSvcRung) ? ctx.screenSvcRung : 'plain'
  const index = rungs.indexOf(current)
  if (index < 0) return null
  return (
    rungs.slice(index + 1).find((rung) => !isScreenRungRejected(ctx, ctx.screenCodec, rung)) ?? null
  )
}

async function stepDownScreenSvcRung(ctx, reason) {
  const nextRung = nextScreenSvcRung(ctx)
  if (!nextRung) return false

  try {
    const candidate = await produceScreenWithFallback(ctx, ctx.screenCodec, { startRung: nextRung })
    if (!isActiveShare(ctx)) {
      await discardUnadoptedShareProducer(candidate.producer)
      throw shareSupersededError()
    }
    adoptScreenProducer(ctx, candidate)
    console.log(
      `[Soup] Screen ${ctx.screenCodec?.mimeType ?? 'default'} stepped down to ${candidate.rung} ` +
        `(${reason}) [id:${candidate.producer.id}]`
    )
    return true
  } catch (error) {
    if (isShareSupersededError(error)) throw error
    console.warn('[Soup] Screen SVC rungs exhausted; considering codec fallback:', error)
    return false
  }
}

async function stopShareContext(ctx, { notifyServer = true } = {}) {
  if (!ctx || ctx.stopped) return ctx?.stopPromise
  ctx.stopped = true
  if (shares[ctx.type] === ctx) shares[ctx.type] = null

  // Remove the watchdogs first so stopping the tracks below doesn't look
  // like a capture failure and trigger recovery.
  clearScreenRecoveryTimers(ctx)
  detachScreenTrackWatch(ctx)
  detachWindowFollow(ctx)

  ctx.statsStop?.()
  ctx.statsStop = null
  // A native capture still in the portal's dialog goes with the share.
  ctx.cancelNativeCapture?.()

  const videoProducer = ctx.producer
  const audioProducer = ctx.audioProducer
  ctx.producer = null
  ctx.audioProducer = null

  const producerIds = []
  for (const producer of [videoProducer, audioProducer]) {
    if (!producer) continue
    closeLocalProducer(producer)
    producerIds.push(producer.id)
  }

  const ownedTracks = new Set(ctx.stream?.getTracks?.() ?? [])
  if (ctx.track) ownedTracks.add(ctx.track)
  if (ctx.audioTrack) ownedTracks.add(ctx.audioTrack)
  const nativeAudio = ctx.nativeAudio
  ctx.stream = null
  ctx.track = null
  ctx.audioTrack = null
  ctx.nativeAudio = null
  for (const track of ownedTracks) track.stop()

  if (notifyServer) {
    void Promise.all(producerIds.map((id) => closeServerProducer(id)))
    // The stream is handed back with op 11, once. Without
    // notifyServer the session is gone, and the stream with it.
    releaseShareStream(ctx, releaseStream)
  }

  ctx.stopPromise = (async () => {
    if (!nativeAudio) return
    await nativeAudio
      .stop()
      .catch((error) =>
        console.warn('[Soup] Failed to stop owned native screen audio cleanly:', error)
      )
  })()
  return ctx.stopPromise
}

// Take ctx's slot, stopping the share of the same kind first; the other kind's
// share keeps running.
function claimShareContext(ctx) {
  return enqueueShareClaim(async () => {
    if (shares[ctx.type]) await stopShareContext(shares[ctx.type])
    shares[ctx.type] = ctx
  })
}

// Composed stats sink for the screen producer: feeds the UI badge and the downgrade.
function screenStatsHandler(ctx, stats) {
  if (!isActiveShare(ctx)) return
  ctx.onEncoderStats?.(stats)
  void maybeDowngradeScreenCodec(ctx, stats)
}

// The codec the share's producer sends (a VideoCodec name), or null.
function screenShareCodecName(ctx) {
  return videoCodecOfRtpParameters(ctx.producer?.rtpParameters)
}

// The codec a screen share steps down to when its encoder is software or cannot
// keep up: from H.264 High to Baseline; from AV1, VP9 or VP8 to H.264, High where
// it can be sent and has not come up software in this session, else Baseline.
// Baseline is the lightest: nothing below it. A device entry, or undefined.
function nextScreenCodec(ctx) {
  const current = screenShareCodecName(ctx)
  if (current === 'H264') return undefined
  const names = screenCodecNames(ctx)
  const software = new Set(screenSoftwareSeen())
  const next =
    current === 'H264High'
      ? names.find((name) => name === 'H264')
      : names.find((name) => (name === 'H264High' || name === 'H264') && !software.has(name))
  return next ? sendCapabilityCodec(next) : undefined
}

async function downgradeScreenCodec(ctx, { softwareEncoder, reason }) {
  const from = screenShareCodecName(ctx)
  const firstOfShare = ctx.screenFirstProducer === true
  const next = nextScreenCodec(ctx)
  if (!next) return false

  const candidate = await produceScreenWithFallback(ctx, next, { startRung: 'plain' })
  if (!isActiveShare(ctx)) {
    await discardUnadoptedShareProducer(candidate.producer)
    throw shareSupersededError()
  }
  adoptScreenProducer(ctx, candidate)

  // Only an observed software encoder proves that this renderer should start
  // below that codec next time. CPU pressure alone must not create that
  // preference, and for High only a share that started on it does
  // (screenSoftwareMark).
  const mark = softwareEncoder ? screenSoftwareMark(from, { firstOfShare }) : null
  if (mark) {
    sessionVerdict(mark === 'H264High' ? SCREEN_H264_HIGH_SOFTWARE_KEY : SCREEN_H264_KEY).set('1')
  }
  console.log(
    `[Soup] Screen codec downgraded to ${videoCodecOf(next)} (${reason}) [id:${candidate.producer.id}]`
  )
  return true
}

async function maybeDowngradeScreenCodec(ctx, stats) {
  // A paused share encodes a disabled track, so its stats say nothing about
  // the encoder.
  if (
    !isActiveShare(ctx) ||
    !ctx.producer ||
    ctx.paused ||
    ctx.screenTransition ||
    screenFallbackIsCoolingDown(ctx)
  )
    return

  if (screenShareCodecName(ctx) === 'H264') return // already on the lightest codec

  const softwareEncoder = stats.hardware === false
  if (softwareEncoder) {
    // A measured software encoder may be caused by the SVC rung itself. Lower
    // that rung before abandoning AV1/VP9 for H.264.
    ctx.cpuStrikes = CPU_STRIKES_TO_DOWNGRADE
  } else {
    // Hardware (or not-yet-known) encoder: only step down under sustained cpu
    // limitation. Decay rather than reset so cpu/bandwidth oscillation cannot
    // avoid a needed fallback forever.
    ctx.cpuStrikes =
      stats.qualityLimitationReason === 'cpu' ? ctx.cpuStrikes + 1 : Math.max(0, ctx.cpuStrikes - 1)
  }
  if (ctx.cpuStrikes < CPU_STRIKES_TO_DOWNGRADE) return

  // A preferred codec steps down as any other: only its place in the order
  // differs (screenCodecCandidates).
  const nextRung = nextScreenSvcRung(ctx)
  if (!nextRung) {
    const next = nextScreenCodec(ctx)
    if (!next || isScreenRungRejected(ctx, next, 'plain')) {
      armScreenFallbackCooldown(ctx)
      return
    }
  }
  const reason = softwareEncoder ? 'software encoder' : 'cpu limited'
  const transition = (async () => {
    if (softwareEncoder && nextRung && (await stepDownScreenSvcRung(ctx, reason))) return
    const downgraded = await downgradeScreenCodec(ctx, { softwareEncoder, reason })
    if (!downgraded) armScreenFallbackCooldown(ctx)
  })()
  ctx.screenTransition = transition

  try {
    await transition
  } catch (error) {
    if (isShareSupersededError(error)) return
    // Keep the current producer if every candidate failed; a later stats sample
    // should wait for the backoff before considering another transition.
    console.warn('[Soup] Screen fallback transition failed; keeping current producer:', error)
    armScreenFallbackCooldown(ctx)
    if (!softwareEncoder) ctx.cpuStrikes = 0
  } finally {
    if (ctx.screenTransition === transition) ctx.screenTransition = null
  }
}

function confirmScreenRung(rtpParameters, sender, encoding) {
  const expected = encoding.scalabilityMode
  if (!expected) return

  const negotiated = rtpParameters?.encodings?.[0]?.scalabilityMode
  let senderMode
  try {
    senderMode = sender?.getParameters?.().encodings?.[0]?.scalabilityMode
  } catch {
    // The negotiated RTP parameters below are still useful if sender readback
    // is unavailable in this browser.
  }
  const actual = senderMode ?? negotiated
  if (actual !== expected) {
    const error = new Error(`Screen sender selected ${actual ?? 'plain'} instead of ${expected}`)
    error.code = 'SCREEN_SCALABILITY_MODE_MISMATCH'
    throw error
  }
}

// Bias how the encoder sheds quality under CPU/bandwidth pressure, via the RTP
// sender's top-level degradationPreference. Mirrors the audio setParameters path
// (getParameters → mutate → setParameters). Strict mode is used while probing a
// screen rung: a rejected parameter update must reject that rung, not be cached.
async function setSenderDegradationPreference(sender, preference, { strict = false } = {}) {
  if (!sender) {
    const error = new Error('Screen producer has no RTP sender')
    if (strict) throw error
    console.warn('[Soup] Failed to set degradationPreference:', error)
    return false
  }
  try {
    const params = sender.getParameters()
    params.degradationPreference = preference
    await sender.setParameters(params)
    return true
  } catch (error) {
    if (strict) throw error
    console.warn('[Soup] Failed to set degradationPreference:', error)
    return false
  }
}

async function setDegradationPreference(producer, preference, options) {
  return setSenderDegradationPreference(producer.rtpSender, preference, options)
}

// ─── Screen capture track recovery ───────────────────────────────
// On Windows, the shared window can get rebuilt (this happens around
// fullscreen transitions) which ends the capture even though the window is
// still there. Rather than treating that as the user stopping the share, this
// section re-acquires the capture and swaps the new track into the existing
// producer with replaceTrack(), so the share keeps running. The retry policy
// lives in screenShareRecovery.js so it can be tested on its own.

function wait(ms) {
  return new Promise((resolve) => setTimeout(resolve, ms))
}

function unrecoverableSourceError() {
  const error = new Error('The shared source could not be re-resolved')
  error.code = 'SCREEN_SOURCE_UNRECOVERABLE'
  return error
}

function recoveryState(ctx) {
  return {
    active: isActiveShare(ctx),
    type: ctx.type,
    sourceId: ctx.sourceId,
    recovering: ctx.recovering,
    attempts: ctx.recoveryAttempts ?? 0
  }
}

function clearScreenRecoveryTimers(ctx) {
  if (ctx.muteTimer) clearTimeout(ctx.muteTimer)
  if (ctx.stabilityTimer) clearTimeout(ctx.stabilityTimer)
  ctx.muteTimer = null
  ctx.stabilityTimer = null
}

function detachScreenTrackWatch(ctx) {
  const watch = ctx.trackWatch
  ctx.trackWatch = null
  if (!watch) return
  for (const [event, handler] of Object.entries(watch.handlers)) {
    watch.track.removeEventListener(event, handler)
  }
}

// Installs the capture watchdogs on a track, at the start of a share and
// again after each recovery.
function watchScreenTrack(ctx, track) {
  detachScreenTrackWatch(ctx)

  const handlers = {
    // The capture itself ended, for example the window closed or permission
    // was revoked. Try to recover it.
    ended: () => {
      if (ctx.track !== track) return
      void recoverScreenShare(ctx, 'track-ended')
    },
    // Frames stopped arriving even though the track is still alive, which is
    // one symptom of the Windows fullscreen bug. A generous timeout avoids
    // false positives on genuinely static content.
    mute: () => {
      if (ctx.track !== track) return
      if (ctx.muteTimer) clearTimeout(ctx.muteTimer)
      ctx.muteTimer = setTimeout(() => {
        ctx.muteTimer = null
        if (ctx.track !== track) return
        if (!shouldRecoverOnMuteStall({ muted: track.muted, ...recoveryState(ctx) })) return
        console.warn(`[Soup] Screen capture delivered no frames for ${SCREEN_MUTE_STALL_MS}ms`)
        void recoverScreenShare(ctx, 'frames-stalled')
      }, SCREEN_MUTE_STALL_MS)
    },
    unmute: () => {
      if (ctx.muteTimer) clearTimeout(ctx.muteTimer)
      ctx.muteTimer = null
    }
  }

  for (const [event, handler] of Object.entries(handlers)) {
    track.addEventListener(event, handler)
  }
  ctx.trackWatch = { track, handlers }
}

// ─── Window following ────────────────────────────────────────────
// The main process watches the shared window and moves the share onto the
// window that replaces it - a game opening out of its client, and that client
// coming back when the game exits (see main/windowFollow.js). Moving the
// share means re-acquiring the source and swapping the track in, which is
// exactly what recovery already does, so this just runs the same path.

function watchWindowFollow(ctx) {
  const ipc = window.electron?.ipcRenderer
  if (!ipc) return
  ctx.followWatch = ipc.on('screen-follow', (_, { name } = {}) => {
    if (!isActiveShare(ctx)) return
    console.log(`[Soup] Shared window moved to "${name}"`)
    void recoverScreenShare(ctx, 'window-follow')
  })
}

function detachWindowFollow(ctx) {
  ctx.followWatch?.()
  ctx.followWatch = null
  // Main polls for as long as a share is running, and only the renderer knows
  // that this one has ended.
  if (ctx.type === 'screen') window.electron?.ipcRenderer?.send('end-screen-share')
}

// Resets the recovery attempt count once a share has run stably for a while,
// so repeated fullscreen toggles over a long stream don't exhaust it.
function scheduleRecoveryStabilityReset(ctx) {
  if (ctx.stabilityTimer) clearTimeout(ctx.stabilityTimer)
  ctx.stabilityTimer = setTimeout(() => {
    ctx.stabilityTimer = null
    if (!isActiveShare(ctx)) return
    ctx.recoveryAttempts = 0
  }, SCREEN_RECOVERY_STABILITY_MS)
}

// Tears the share down as if the user stopped it, and tells the caller why so
// it can clear the self tile and show a message.
async function finalStopShare(ctx, reason) {
  const notify = isActiveShare(ctx)
  await stopShareContext(ctx)
  if (notify) ctx.onShareEnded?.(reason)
}

// A single re-acquire attempt. Returns true when the recovery loop should
// stop, either because the track was swapped in or because this share is no
// longer active. Throws when the attempt failed but can be retried.
async function attemptScreenRecovery(ctx, reason) {
  const resolved = await window.electron?.ipcRenderer?.invoke('resolve-screen-source', {
    previousSourceId: ctx.sourceId
  })
  if (!isActiveShare(ctx)) return true
  // No match was found, or this platform can't retry without popping a
  // picker dialog. Either way, let the caller stop the share.
  if (!resolved?.recoverable) throw unrecoverableSourceError()

  // Only video is requested here. The audio producer keeps running
  // separately, so asking for loopback again would create a duplicate.
  const stream = await navigator.mediaDevices.getDisplayMedia({
    video: displayVideoConstraints(ctx.requestedVideo),
    audio: false
  })
  const track = stream.getVideoTracks()[0]
  // The share may have been stopped or replaced while we were waiting on
  // the picker. Just release the tracks this attempt created.
  if (!isActiveShare(ctx) || !ctx.producer) {
    stopStreamTracks(stream)
    return true
  }
  if (!track) {
    stopStreamTracks(stream)
    throw new Error('The re-resolved source did not provide a video track')
  }

  track.contentHint = ctx.optimizeFor === 'motion' ? 'motion' : 'detail'
  // replaceTrack only re-points the sender, so the producer and its stats
  // keep running. The encoder sends a fresh keyframe on its own, so viewers
  // just see the picture resume.
  await ctx.producer.replaceTrack({ track })
  if (!isActiveShare(ctx)) {
    track.stop()
    return true
  }

  const previousTrack = ctx.track
  // Detach the watchdogs first, or the old track's 'ended' event would
  // trigger recovery for a track we're intentionally discarding.
  detachScreenTrackWatch(ctx)
  ctx.track = track
  ctx.sourceId = resolved.sourceId ?? ctx.sourceId
  // Swap the track inside the existing streams, so nothing downstream (the
  // video element, React state) needs to change.
  if (previousTrack) {
    ctx.stream?.removeTrack(previousTrack)
    ctx.previewStream?.removeTrack(previousTrack)
  }
  ctx.stream?.addTrack(track)
  ctx.previewStream?.addTrack(track)
  previousTrack?.stop()

  watchScreenTrack(ctx, track)
  scheduleRecoveryStabilityReset(ctx)
  console.log(`[Soup] Screen capture recovered after ${reason}`)
  return true
}

async function recoverScreenShare(ctx, reason) {
  const decision = screenRecoveryDecision(recoveryState(ctx))
  if (decision === 'ignore') return
  if (decision === 'final-stop') return finalStopShare(ctx, reason)

  ctx.recovering = true
  clearScreenRecoveryTimers(ctx)
  console.warn(`[Soup] Screen capture ${reason}; re-acquiring the shared source`)

  let recovered = false
  try {
    for (
      let delayMs = nextRecoveryDelay(ctx.recoveryAttempts);
      delayMs != null;
      delayMs = nextRecoveryDelay(ctx.recoveryAttempts)
    ) {
      ctx.recoveryAttempts += 1
      if (delayMs > 0) await wait(delayMs)
      if (!isActiveShare(ctx)) return

      try {
        if (await attemptScreenRecovery(ctx, reason)) {
          recovered = true
          return
        }
      } catch (error) {
        if (!isActiveShare(ctx)) return
        if (error?.code === 'SCREEN_SOURCE_UNRECOVERABLE') {
          console.warn('[Soup] Shared source is gone; ending the share:', error)
          break
        }
        console.warn('[Soup] Screen capture recovery attempt failed:', error)
      }
    }
  } finally {
    ctx.recovering = false
    // A successful recovery already returned above, so reaching here means
    // every attempt failed.
    if (!recovered && isActiveShare(ctx)) void finalStopShare(ctx, reason)
  }
}

// Screenshare audio: native capture for per-app/system modes, or the legacy
// loopback track riding getDisplayMedia. Audio failure keeps video live.
// `stream` is the getDisplayMedia stream, read only for system-legacy. Throws
// only when the share was superseded or stopped meanwhile.
async function startShareAudio(ctx, { audioMode, audioTargets, stream }) {
  let audioTrack = null
  let nativeAudio = null
  if (audioMode === 'system-legacy') {
    audioTrack = stream.getAudioTracks()[0] ?? null
    if (!audioTrack) {
      const message = 'The selected capture source did not provide a system-audio track'
      console.error(`[Soup] ${message}; sharing video-only`)
      getCallbacks().onScreenAudioError?.(message)
    }
  } else if (audioMode !== 'none') {
    try {
      nativeAudio = await startScreenAudio({
        mode: audioMode,
        targets: audioTargets ?? undefined
      })
      if (!isActiveShare(ctx)) {
        await nativeAudio.stop().catch(() => {})
        throw shareSupersededError()
      }
      ctx.nativeAudio = nativeAudio
      audioTrack = nativeAudio.track
      console.log(`[Soup] Native screen audio capture started [backend:${nativeAudio.backend}]`)
    } catch (err) {
      if (isShareSupersededError(err) || !isActiveShare(ctx)) throw shareSupersededError()
      console.error('[Soup] Native screen audio failed, sharing video-only:', err)
      getCallbacks().onScreenAudioError?.(err.message)
    }
  }

  if (audioTrack) {
    ctx.audioTrack = audioTrack
    try {
      audioTrack.contentHint = 'music'
      const audioProducer = await produceForShare(ctx, {
        track: audioTrack,
        // Stereo + a real bitrate: captured app/system audio is music/media,
        // not speech, and the old mono default audibly degraded it. Shares the
        // hi-fi mic profile's ceiling (micAudioProfile.js) because it is the
        // same content class — the two must not drift apart.
        codecOptions: {
          opusStereo: true,
          opusDtx: false,
          opusFec: true,
          opusMaxAverageBitrate: MUSIC_AUDIO_BITRATE,
          opusPtime: 20
        },
        encodings: [{ maxBitrate: MUSIC_AUDIO_BITRATE }],
        appData: { produced: 'ScreenShareAudio', streamKey: ctx.streamKey }
      })

      if (audioTrack.readyState === 'ended') {
        const failureAlreadyReported = ctx.audioTrack !== audioTrack
        audioProducer.close()
        await closeServerProducer(audioProducer.id)
        if (ctx.audioTrack === audioTrack) ctx.audioTrack = null
        if (ctx.nativeAudio === nativeAudio) ctx.nativeAudio = null
        audioTrack.stop()
        await nativeAudio?.stop().catch(() => {})
        if (!isActiveShare(ctx)) throw shareSupersededError()
        const message = 'Screen audio capture ended while starting'
        console.error(`[Soup] ${message}; sharing video-only`)
        if (!failureAlreadyReported) getCallbacks().onScreenAudioError?.(message)
      } else {
        // A stop that came as the source was made found no sound to close.
        if (!isActiveShare(ctx)) {
          await discardUnadoptedShareProducer(audioProducer)
          throw shareSupersededError()
        }
        ctx.audioProducer = audioProducer
        localProducerIds.add(audioProducer.id)
        // The node starts a new source unpaused, and a pause while it was being made found no
        // sound to pause: a paused share's sound starts paused. A resume finds it here.
        if (ctx.paused === true) {
          audioProducer.pause()
          void setSourcePaused(audioProducer.id, true)
        }
        audioTrack.addEventListener(
          'ended',
          () => {
            if (!isActiveShare(ctx) || ctx.audioTrack !== audioTrack) return
            ctx.audioTrack = null
            if (ctx.nativeAudio === nativeAudio) ctx.nativeAudio = null
            if (ctx.audioProducer === audioProducer) ctx.audioProducer = null
            audioProducer.close()
            localProducerIds.delete(audioProducer.id)
            void closeServerProducer(audioProducer.id)
            void nativeAudio?.stop().catch(() => {})
            if (isActiveShare(ctx) && ctx.producer) {
              getCallbacks().onScreenAudioError?.('Screen audio capture ended')
            }
          },
          { once: true }
        )
        console.log(`[Soup] Screen audio sharing [id:${audioProducer.id}]`)
      }
    } catch (err) {
      if (isShareSupersededError(err) || !isActiveShare(ctx)) throw shareSupersededError()
      const failureAlreadyReported = ctx.audioTrack !== audioTrack
      if (ctx.audioTrack === audioTrack) ctx.audioTrack = null
      if (ctx.nativeAudio === nativeAudio) ctx.nativeAudio = null
      audioTrack.stop()
      await nativeAudio
        ?.stop()
        .catch((stopErr) =>
          console.warn('[Soup] Failed to stop owned screen audio after produce failure:', stopErr)
        )
      if (!isActiveShare(ctx)) throw shareSupersededError()
      console.error('[Soup] Screen audio produce failed, sharing video-only:', err)
      if (!failureAlreadyReported) getCallbacks().onScreenAudioError?.(err.message)
    }
  }
}

// ─── Share screen ────────────────────────────────────────────────
// audioMode selects where screenshare audio comes from:
//   'app'                 native capture of the shared app only (audioTargets)
//   'system-exclude-self' native system capture minus our own audio
//   'system'              native whole-system capture
//   'system-legacy'       Chromium's loopback (rides the getDisplayMedia stream)
//   'none'                video only
// Native modes are produced from the audio-capture pipeline (screenAudio.js);
// only 'system-legacy' asks getDisplayMedia for audio.
export async function shareScreen({
  fps = 30,
  width = 1920,
  height = 1080,
  audioMode = 'none',
  audioTargets = null,
  // 'detail' (default) keeps text sharp, 'motion' favors smoothness — drives
  // the track contentHint and degradationPreference below.
  optimizeFor = 'detail',
  // Picker codec preference: 'auto' (AV1-first with adaptive fallback), 'h264'
  // or 'av1' to try that codec first for this share; it steps down from there as
  // 'auto' does (soup/nativeCodec.js).
  codecPref = 'auto',
  // Legacy boolean from the old picker API - maps to system-legacy loopback.
  audio = undefined,
  // Fires with { implementation, hardware } from encoder stats, ~3s after the
  // share starts, so the caller can show HW/SW on the self tile.
  onEncoderStats = undefined,
  // A fallback publishes a successor producer. The caller owns the self tile,
  // so it must replace its producer id for viewer bookkeeping to follow it.
  onProducerReplaced = undefined,
  // The source id this share was started with (null on Wayland, where the OS
  // picks it). Recovery uses it to re-resolve the same source later.
  sourceId = null,
  // Fires once with a reason when the share ends on its own, meaning the
  // capture failed and could not be recovered.
  onShareEnded = undefined
} = {}) {
  const transport = getProducerTransport()
  if (!transport) throw new Error('Not connected to voice')
  if (audio !== undefined && audioMode === 'none' && audio) audioMode = 'system-legacy'

  // Claim ownership before getDisplayMedia. A Stop/new share during the picker
  // invalidates this context; when the old prompt eventually resolves it can
  // release only its own returned tracks without touching the successor.
  const ctx = {
    type: 'screen',
    transport,
    stream: null,
    previewStream: null,
    track: null,
    audioTrack: null,
    nativeAudio: null,
    producer: null,
    audioProducer: null,
    statsStop: null,
    stopPromise: null,
    stopped: false,
    width,
    height,
    fps,
    // The original requested video settings, kept separate from width/height/fps
    // below (which get overwritten by the actual capture), so recovery asks
    // for the same constraints again rather than whatever one window gave.
    requestedVideo: { width, height, fps },
    sourceId,
    onShareEnded,
    // Recovery bookkeeping, see the recovery section above.
    recovering: false,
    recoveryAttempts: 0,
    trackWatch: null,
    muteTimer: null,
    stabilityTimer: null,
    // Unsubscribe for the 'screen-follow' listener, see window following above.
    followWatch: null,
    optimizeFor,
    codecPref,
    onEncoderStats,
    cpuStrikes: 0,
    screenCodec: null,
    screenSvcRung: 'plain',
    screenTransition: null,
    rejectedScreenRungs: new Set(),
    fallbackFailureCount: 0,
    fallbackCooldownUntil: 0,
    onProducerReplaced,
    // The backend's stream this share publishes into (createStream).
    streamKey: null,
    // The owner's pause (setSharePaused); null until it's first used.
    paused: null,
    // The picker's sound, which Chromium's capture takes over from a native share's sidecar.
    audioMode,
    audioTargets
  }
  await claimShareContext(ctx)

  try {
    // The native engine first, when it can. Anything short of a live native
    // share carries on below as if it had never been tried.
    const native = await startNativeScreenShare(ctx, audioMode, audioTargets)
    if (native) return native

    const stream = await navigator.mediaDevices.getDisplayMedia({
      video: displayVideoConstraints(ctx.requestedVideo),
      audio: audioMode === 'system-legacy'
    })

    if (!isActiveShare(ctx)) {
      stopStreamTracks(stream)
      throw shareSupersededError()
    }
    ctx.stream = stream

    const track = stream.getVideoTracks()[0]
    if (!track) throw new Error('The selected source did not provide a video track')
    ctx.track = track
    // Local preview is video-only, since playing back captured audio locally
    // would echo it. Stored on the context so recovery can swap the track in
    // place, leaving the caller's video element and React state untouched.
    ctx.previewStream = new MediaStream([track])
    // A capture that ends or stalls may be recoverable, so watch it instead
    // of tearing the share down directly. See the recovery section above.
    watchScreenTrack(ctx, track)
    watchWindowFollow(ctx)
    track.contentHint = optimizeFor === 'motion' ? 'motion' : 'detail'
    applyCaptureSettings(ctx, track)

    // The backend's go-ahead (op 8 → op 12). Asked for only once there is a
    // capture to publish: an OS picker can outlast the 30s the stream gives us
    // to create its first source.
    const streamKey = await createStream()
    setShareStreamKey(ctx, streamKey)
    // A stop while we waited ran without the key, so hand it back here.
    if (!isActiveShare(ctx)) {
      releaseShareStream(ctx, releaseStream)
      throw shareSupersededError()
    }

    const screenCodecs = screenCodecCandidates(ctx)
    const screenEncoding = screenEncodingFor({
      width: ctx.width,
      height: ctx.height,
      fps: ctx.fps,
      codec: screenCodecs[0],
      optimizeFor
    })
    console.log(
      `[Soup] Screen capture selected ${ctx.width}x${ctx.height}@${ctx.fps}fps, ` +
        `ceiling ${Math.round(screenEncoding.maxBitrate / 1000)}kbps`
    )

    const initialProducer = await produceInitialScreenWithFallback(ctx, screenCodecs)
    if (!isActiveShare(ctx) || track.readyState === 'ended') {
      await discardUnadoptedShareProducer(initialProducer.producer)
      throw shareSupersededError()
    }
    adoptScreenProducer(ctx, initialProducer)
    console.log(
      `[Soup] Screen sharing ${videoCodecOf(initialProducer.codec) ?? 'default'} ` +
        `${initialProducer.rung} [id:${initialProducer.producer.id}]`
    )
    // The channel's codecs may have changed while this was being produced.
    applyChannelCodecsTo(ctx)

    await startShareAudio(ctx, { audioMode, audioTargets, stream })

    if (!isActiveShare(ctx) || !ctx.producer) throw shareSupersededError()

    return {
      id: ctx.producer.id,
      stream: ctx.previewStream,
      codec: codecLabel(ctx.producer.rtpParameters),
      stop: () => stopShareContext(ctx)
    }
  } catch (err) {
    await stopShareContext(ctx)
    throw err
  }
}

// ─── Native screen share ─────────────────────────────────────────
// Whether the sharer's own screen tile is seen (Main.jsx works it out: selfScreenTileSeen in
// lib/selfPreviewPlayback.js). A native share asks its sidecar for preview pictures only while
// it is.
let selfScreenPreviewSeen = false

// `stopAsked`: the tile is not watched (the person chose Stop previewing), so a stream preview
// stops at once instead of after its hold.
export function setSelfScreenPreviewSeen(seen, { stopAsked = false } = {}) {
  selfScreenPreviewSeen = seen === true
  const producer = shares.screen?.producer
  if (producer?.native) {
    producer.setPreviewSeen?.(selfScreenPreviewSeen, { stopAsked: stopAsked === true })
  }
}

// With the "Native screen share" setting on (or PYLON_NATIVE_SHARE set), a screen share's
// video is sent by the native media engine on a send transport of its own
// (soup/nativeShare.js). Main says at each share whether, and from which source. Its
// producer-like object sits in ctx.producer, so stop, pause, the server ending
// the share and replacement work on it as on any producer. A failure before
// it is live leaves the share to Chromium without a word to the user.

// The codecs a native share may send, best first (soup/nativeCodec.js): H264 High, then
// Baseline, AV1 before them when preferred, each where the channel allows it and the sidecar
// has it. A preferred codec the sidecar has not got leaves the share native on the rest.
// Before any sidecar's hello (sidecarCodecs null) every one is kept: main checks at `open`.
// None left: the share goes to Chromium.
function nativeScreenCodecNames(ctx, sidecarCodecs) {
  return screenCodecOrder({
    path: 'native',
    codecPref: ctx.codecPref,
    envCodec: ENV_SCREEN_CODEC,
    allowed: videoCodecAllowed,
    canSend: (name) =>
      !Array.isArray(sidecarCodecs) || sidecarCodecs.includes(sidecarCodecName(name))
  })
}

// Resolves with shareScreen's result for a live native share, or null when
// the share should go through Chromium instead.
async function startNativeScreenShare(ctx, audioMode, audioTargets) {
  if (!auxTransport?.available()) return null
  const status = await nativeEngineStatus()
  const configured = nativeShareSource(status)
  if (!status.available || !configured) return null
  // The sidecar's codecs as far as known, which a codec change later is chosen from too.
  let sidecarCodecs = Array.isArray(status.codecs) ? status.codecs : null
  let codecs = nativeScreenCodecNames(ctx, sidecarCodecs)
  if (codecs.length === 0) return null
  if (!isActiveShare(ctx)) throw shareSupersededError()

  // The real screen is captured first: on Wayland in the portal's dialog, as long
  // as the person takes, and saying no there ends the share as a cancelled picker
  // does. On Windows the sidecar captures the source the picker chose.
  let capture = null
  if (configured.screen) {
    const pending = captureNativeScreen({ maxFps: ctx.requestedVideo.fps })
    ctx.cancelNativeCapture = pending.cancel
    try {
      capture = await pending.result
    } catch (error) {
      if (!isActiveShare(ctx)) throw shareSupersededError()
      console.warn('[Soup] Native screen capture failed; sharing through Chromium:', error)
      return null
    } finally {
      ctx.cancelNativeCapture = null
    }
    if (capture?.cancelled) {
      if (!isActiveShare(ctx)) throw shareSupersededError()
      throw new DOMException('Permission denied', 'NotAllowedError')
    }
    // The capture's sidecar said what it can send.
    sidecarCodecs = Array.isArray(capture?.codecs) ? capture.codecs : null
    codecs = nativeScreenCodecNames(ctx, sidecarCodecs)
    if (codecs.length === 0) {
      if (capture) closeNativeCapture(capture.pid)
      if (!isActiveShare(ctx)) throw shareSupersededError()
      console.warn(
        '[Soup] The native engine has no codec this channel allows; sharing through Chromium'
      )
      return null
    }
  }

  // Opened with the first. Without a hello the list goes to main, which opens with the first
  // the sidecar has. The capture belongs to its sidecar, which takes one `open` and ends with a
  // failed one, so a share that cannot open goes to Chromium; once open, an encoder that does not
  // open in the codec, and a codec the channel stops allowing, change the codec on the same
  // capture (changeNativeShareCodec). On Windows the encoder of the first codec opens inside
  // `open`, so one that will not open there fails the open: the share is opened again in the
  // next codec on a new sidecar, which captures the same source without a dialog.
  const unknown = sidecarCodecs == null
  let codec = sidecarCodecName(codecs[0])
  ctx.nativeCodecOrder = [...codecs]
  ctx.nativeSidecarCodecs = sidecarCodecs
  // The sound the sidecar is asked for; main leaves it out where the sidecar captures none.
  const audio = nativeShareAudioRequest({ audioMode, audioTargets, testAudio: status.testAudio })
  let native
  try {
    if (!isActiveShare(ctx)) throw shareSupersededError()
    const streamKey = await createStream()
    setShareStreamKey(ctx, streamKey)
    if (!isActiveShare(ctx)) throw shareSupersededError()
    for (;;) {
      try {
        native = await startNativeShare({
          streamKey,
          aux: auxTransport,
          isActive: () => isActiveShare(ctx),
          superseded: shareSupersededError,
          onFailed: (reason) => void fallBackFromNativeShare(ctx, reason),
          onEnded: (reason) => void finalStopShare(ctx, reason),
          onEncoderFailed: ({ codec: failed }) => void nativeEncoderFailed(ctx, failed),
          optimizeFor: ctx.optimizeFor,
          capture,
          video: ctx.requestedVideo,
          codec,
          ...(unknown ? { codecs: codecs.map(sidecarCodecName) } : {}),
          configured,
          previewSeen: () => selfScreenPreviewSeen,
          previewOverride: status.preview,
          maxBitrateMbps: status.maxBitrateMbps,
          audio,
          onAudioError: (message) => nativeShareAudioEnded(ctx, message)
        })
        break
      } catch (error) {
        if (isShareSupersededError(error) || !isActiveShare(ctx)) throw error
        // Without a hello main chose the codec, so which one failed is not known here.
        const next = unknown
          ? null
          : nativeOpenRetryCodec({
              platform: window.api?.platform,
              message: error?.message,
              order: ctx.nativeCodecOrder,
              failed: codec,
              allowed: videoCodecAllowed
            })
        if (!next) throw error
        console.warn(
          `[Soup] Native screen share: the ${codec} encoder did not open; opening the share ` +
            `again in ${sidecarCodecName(next)}:`,
          error
        )
        // The failed open ended that sidecar, and its capture with it.
        if (capture) {
          closeNativeCapture(capture.pid)
          capture = await captureNativeScreenAgain(ctx)
        }
        codec = sidecarCodecName(next)
      }
    }
  } catch (error) {
    // A capture startNativeShare did not take over is closed here.
    if (capture && !native) closeNativeCapture(capture.pid)
    // Chromium's path asks for a stream of its own. A stop meanwhile handed it back already,
    // then this is a no-op.
    releaseShareStream(ctx, releaseStream)
    ctx.streamKey = null
    if (isShareSupersededError(error) || !isActiveShare(ctx)) throw shareSupersededError()
    // The captured source went away: the share ends, Chromium would only ask again.
    if (error instanceof NativeCaptureEndedError) throw error
    console.warn('[Soup] Native screen share did not start; sharing through Chromium:', error)
    return null
  }

  // A stop that came as it went live found no producer to close.
  if (!isActiveShare(ctx)) {
    void closeServerProducer(native.id)
    if (native.audioProducer) void closeServerProducer(native.audioProducer.id)
    native.close()
    throw shareSupersededError()
  }
  ctx.producer = native
  localProducerIds.add(native.id)
  ctx.previewStream = native.preview
  // The sidecar's sound, a source of the share beside its picture.
  if (native.audioProducer) {
    ctx.audioProducer = native.audioProducer
    localProducerIds.add(native.audioProducer.id)
  }
  // The channel's codecs may have changed while it started.
  applyChannelCodecsTo(ctx)
  console.log(`[Soup] Screen sharing natively ${native.codec} [id:${native.id}]`)
  // The sound belongs to the share, not to who captures the picture: it is kept
  // when the share falls back to Chromium and goes with stopShareContext. Not
  // awaited, so a slow or failed start never holds up or fails the share.
  // Chromium's loopback rides its own capture, which a native share has not got.
  // A sidecar that took the sound sends it itself, or could not: then the share
  // is video-only, as when Chromium's capture of it fails.
  if (native.audioOnSidecar) {
    if (native.audioError != null) {
      console.error('[Soup] Native screen audio failed, sharing video-only:', native.audioError)
      getCallbacks().onScreenAudioError?.(native.audioError)
    } else if (native.audioProducer) {
      console.log(`[Soup] Screen audio sent natively [id:${native.audioProducer.id}]`)
    }
  } else if (audioMode === 'system-legacy') {
    console.log('[Soup] Stream audio is not sent beside a native screen share in this build')
  } else if (audioMode !== 'none') {
    void startShareAudio(ctx, { audioMode, audioTargets, stream: null }).catch(() => {})
  }
  return {
    id: native.id,
    stream: ctx.previewStream,
    codec: codecLabel(native.rtpParameters),
    stop: () => stopShareContext(ctx)
  }
}

// A new sidecar's capture of the share's source, for a native share opened again on Windows,
// where main hands the sidecar the source the picker chose and no dialog is shown. Rejects when
// that capture fails (the share then goes to Chromium) or the share stopped meanwhile.
async function captureNativeScreenAgain(ctx) {
  const pending = captureNativeScreen({ maxFps: ctx.requestedVideo.fps })
  ctx.cancelNativeCapture = pending.cancel
  let capture
  try {
    capture = await pending.result
  } catch (error) {
    if (!isActiveShare(ctx)) throw shareSupersededError()
    throw error
  } finally {
    ctx.cancelNativeCapture = null
  }
  if (!isActiveShare(ctx)) {
    if (!capture?.cancelled) closeNativeCapture(capture?.pid)
    throw shareSupersededError()
  }
  if (capture?.cancelled) throw new Error('The native screen capture was cancelled')
  return capture
}

// The native share sends `codec` (a VideoCodec name) from now on, on the same capture and
// transport (nativeShare.js changeCodec): its new source replaces the old one on the node, so
// viewers keep the tile and move to the new stream, and the caller hears of it as of a Chromium
// codec move (onProducerReplaced). One change at a time; a share that stopped or left the native
// path meanwhile is left alone. When the change is refused or fails, and only then, the share
// goes to Chromium with `reason`.
async function changeNativeShareCodec(ctx, codec, reason) {
  const native = ctx.producer
  if (!isActiveShare(ctx) || !native?.native || ctx.nativeFallback || ctx.nativeCodecChange) return
  const next = sidecarCodecName(codec)
  const change = (async () => {
    try {
      if (!next) throw new Error(`the native engine has no ${codec}`)
      console.log(`[Soup] Native screen share changes from ${native.codec} to ${next} (${reason})`)
      const changed = await native.changeCodec(next)
      if (!isActiveShare(ctx) || ctx.producer !== native) return
      localProducerIds.delete(changed.previousId)
      localProducerIds.add(changed.id)
      ctx.onProducerReplaced?.({
        previousProducerId: changed.previousId,
        producerId: changed.id,
        codec: codecLabel(native.rtpParameters)
      })
      // The node starts the new source with the old one's pause; one that raced the swap is
      // stated again, as for a Chromium successor.
      if (ctx.paused != null) void setSourcePaused(changed.id, ctx.paused)
    } catch (error) {
      if (!isActiveShare(ctx) || ctx.producer !== native) return
      console.warn(`[Soup] Native screen share could not change to ${next ?? codec}:`, error)
      void fallBackFromNativeShare(ctx, reason)
    }
  })()
  ctx.nativeCodecChange = change
  try {
    await change
  } finally {
    if (ctx.nativeCodecChange === change) ctx.nativeCodecChange = null
  }
  // The channel's codecs may have changed meanwhile.
  applyChannelCodecsTo(ctx)
}

// The sidecar's encoder did not open in `failed` (its name for the codec): the share changes to
// the next codec of the order it started with that the channel allows; with none, or when that
// change fails too, it goes to Chromium, as a native encoder that failed always did.
async function nativeEncoderFailed(ctx, failed) {
  // A change under way finishes first; the report may be of the codec it leaves.
  await ctx.nativeCodecChange
  const native = ctx.producer
  if (!isActiveShare(ctx) || !native?.native || ctx.nativeFallback || native.codec !== failed) {
    return
  }
  const next = nextNativeCodec(ctx.nativeCodecOrder, failed, videoCodecAllowed)
  if (!next) {
    void fallBackFromNativeShare(ctx, 'encoder-failed')
    return
  }
  await changeNativeShareCodec(ctx, next, 'encoder-failed')
}

// The native share's sound ended (its sidecar's audio_error), and nativeShare.js closed its
// source: the share goes on video-only, told as when Chromium's capture of the sound dies.
function nativeShareAudioEnded(ctx, message) {
  const audioProducer = ctx.audioProducer
  if (audioProducer?.native) {
    ctx.audioProducer = null
    closeLocalProducer(audioProducer)
  }
  console.error('[Soup] Native screen audio failed, sharing video-only:', message)
  if (isActiveShare(ctx) && ctx.producer) getCallbacks().onScreenAudioError?.(message)
}

/*
// Only used by the disabled mid-share Chromium fallback in fallBackFromNativeShare below.
// A native share's sound goes with its sidecar's transport. Its source leaves the node before
// that transport does, so the transport's close is not taken for the server ending the share.
function dropNativeShareAudio(ctx) {
  const audioProducer = ctx.audioProducer
  if (!audioProducer?.native) return
  ctx.audioProducer = null
  closeLocalProducer(audioProducer)
  void closeServerProducer(audioProducer.id)
}
*/

// The live native share failed: the share carries on through Chromium. A new
// capture, got the way recovery gets one, is produced with today's code, which
// replaces the native source (viewers get SourceReplaced, the caller
// onProducerReplaced). The preview stream keeps its identity and gets the
// capture's track. Without a capture the share ends as a lost capture does.
// Sound the sidecar had taken moves to Chromium's capture with the picture.
async function fallBackFromNativeShare(ctx, reason) {
  const native = ctx.producer
  if (!isActiveShare(ctx) || !native?.native || ctx.nativeFallback) return
  ctx.nativeFallback = true

  // Mid-share Chromium fallback is intentionally disabled: silently migrating a live native
  // share to Chromium leaves clients with a significantly degraded experience (e.g. libwebrtc
  // scaling resolution down as low as 320x180) for the remainder of the share. Ending the share
  // cleanly so the user can restart on the native encoder is preferred.
  console.warn(
    `[Soup] Native screen share failed (${reason}); ending share (mid-share Chromium fallback disabled)`
  )
  // The sidecar's own reasons are for the log; the caller only tells these two apart.
  await finalStopShare(ctx, reason === 'codec-not-allowed' ? reason : 'native-failed')

  /*
  console.warn(`[Soup] Native screen share failed (${reason}); carrying on through Chromium`)

  const transition = (async () => {
    let stream = null
    try {
      const resolved = await window.electron?.ipcRenderer?.invoke('resolve-screen-source', {
        previousSourceId: ctx.sourceId
      })
      if (!isActiveShare(ctx)) return
      if (!resolved?.recoverable) throw unrecoverableSourceError()
      stream = await navigator.mediaDevices.getDisplayMedia({
        video: displayVideoConstraints(ctx.requestedVideo),
        audio: false
      })
      if (!isActiveShare(ctx) || ctx.producer !== native) {
        stopStreamTracks(stream)
        return
      }
      const track = stream.getVideoTracks()[0]
      if (!track) throw new Error('The re-resolved source did not provide a video track')
      track.contentHint = ctx.optimizeFor === 'motion' ? 'motion' : 'detail'
      ctx.stream = stream
      ctx.track = track
      stream = null
      ctx.sourceId = resolved.sourceId ?? ctx.sourceId
      applyCaptureSettings(ctx, track)
      for (const placeholder of ctx.previewStream?.getVideoTracks() ?? []) {
        ctx.previewStream.removeTrack(placeholder)
      }
      ctx.previewStream?.addTrack(track)
      watchScreenTrack(ctx, track)
      watchWindowFollow(ctx)

      const candidate = await produceInitialScreenWithFallback(ctx)
      if (!isActiveShare(ctx)) {
        await discardUnadoptedShareProducer(candidate.producer)
        return
      }
      // Adopting the candidate closes the native share and its transport.
      dropNativeShareAudio(ctx)
      adoptScreenProducer(ctx, candidate)
      console.log(
        `[Soup] Screen share moved to Chromium ${videoCodecOf(candidate.codec) ?? 'default'} ` +
          `${candidate.rung} [id:${candidate.producer.id}]`
      )
      // The sidecar's sound ended with it: the picker's goes on through Chromium's capture
      // (not a test tone in its place, nor Chromium's loopback, which rides a capture of the
      // screen that asks for sound, unlike this one).
      const pickerSound = nativeShareAudioRequest({
        audioMode: ctx.audioMode,
        audioTargets: ctx.audioTargets
      })
      if (native.audioOnSidecar && pickerSound) {
        void startShareAudio(ctx, {
          audioMode: ctx.audioMode,
          audioTargets: ctx.audioTargets,
          stream: null
        }).catch(() => {})
      }
    } catch (error) {
      stopStreamTracks(stream)
      if (isShareSupersededError(error) || !isActiveShare(ctx)) return
      console.warn('[Soup] Native share could not move to Chromium; ending the share:', error)
      await finalStopShare(ctx, reason)
    }
  })()
  ctx.screenTransition = transition
  try {
    await transition
  } finally {
    if (ctx.screenTransition === transition) ctx.screenTransition = null
  }
  applyChannelCodecsTo(ctx)
  */
}

// ─── Camera codec probing and fallback ───────────────────────────
const CAMERA_FULL_MAX_BITRATE = 2_500_000
const CAMERA_THUMBNAIL_MAX_BITRATE = 300_000

function isH264Codec(codec) {
  return /video\/h264/i.test(codec?.mimeType ?? '')
}

function cameraEncodingsFor(codec, { simulcast = true } = {}) {
  if (isH264Codec(codec)) {
    return simulcast
      ? [
          { scaleResolutionDownBy: 4, maxBitrate: CAMERA_THUMBNAIL_MAX_BITRATE },
          { scaleResolutionDownBy: 1, maxBitrate: CAMERA_FULL_MAX_BITRATE }
        ]
      : [{ maxBitrate: CAMERA_FULL_MAX_BITRATE }]
  }

  // VP9 is the normal camera path. AV1 only reaches this helper when it is the
  // last codec advertised by an older/incomplete router, but it can use the same
  // spatial + temporal mode when available.
  return [{ maxBitrate: CAMERA_FULL_MAX_BITRATE, scalabilityMode: VIDEO_SCALABILITY_MODE }]
}

function cameraCodecCandidates(initialCodec) {
  const h264 = findVideoCodec('video/h264')
  const av1 = findVideoCodec('video/av1')
  const vp8 = findVideoCodec('video/vp8')
  return uniqueCodecs(
    hasCameraCodecPreference() && h264 ? [h264, av1, vp8] : [initialCodec, h264, av1, vp8]
  )
}

function cameraProducerOptions(ctx, codec, encodings) {
  return {
    track: ctx.track,
    codec,
    encodings,
    // Camera fallback may retry on the same capture track. mediasoup otherwise
    // stops the supplied track when produce() rejects, preventing the retry.
    stopTracks: false,
    codecOptions: { videoGoogleStartBitrate: 1500 },
    // A fallback's candidate takes over the current source on the server.
    appData: { produced: 'Camera', replaces: ctx.producer?.id ?? null }
  }
}

// H.264 first tries the two-layer simulcast shape. A browser/handler that
// rejects that shape gets one full-resolution encoding on the same track.
async function produceCameraWithFallback(ctx, codec) {
  const encodingAttempts = isH264Codec(codec)
    ? [cameraEncodingsFor(codec), cameraEncodingsFor(codec, { simulcast: false })]
    : [cameraEncodingsFor(codec)]
  let lastError = null

  for (const encodings of encodingAttempts) {
    let producer
    try {
      producer = await produceForShare(ctx, cameraProducerOptions(ctx, codec, encodings))
      if (!isActiveShare(ctx) || ctx.track?.readyState === 'ended') {
        await discardUnadoptedShareProducer(producer)
        throw shareSupersededError()
      }
      return { producer, codec, encodings }
    } catch (error) {
      if (isShareSupersededError(error)) throw error
      if (producer) await discardUnadoptedShareProducer(producer)
      lastError = error
      console.warn(
        `[Soup] Camera ${codec?.mimeType ?? 'default'} ` +
          `${encodings.length} encoding attempt failed; trying the next shape:`,
        error
      )
    }
  }

  throw lastError ?? new Error(`No viable camera encoding for ${codec?.mimeType ?? 'default'}`)
}

// Produce the camera on the best codec it can use and make that the share's
// producer, replacing the current one if there is one.
async function produceCamera(ctx) {
  const candidate = await produceWithCodecFallback(
    cameraCodecCandidates(pickCameraCodec()),
    (codec) => produceCameraWithFallback(ctx, codec),
    { label: 'Camera', noCodecMessage: 'No supported camera video codec is available' }
  )
  await setDegradationPreference(candidate.producer, 'maintain-framerate')
  if (!isActiveShare(ctx) || ctx.track?.readyState === 'ended') {
    await discardUnadoptedShareProducer(candidate.producer)
    throw shareSupersededError()
  }
  adoptCameraProducer(ctx, candidate)
  return candidate
}

function adoptCameraProducer(ctx, candidate) {
  adoptShareProducer(ctx, candidate, {
    applyState: (share, adopted) => {
      share.cameraCodec = adopted.codec
      share.cameraEncodings = adopted.encodings
    },
    scalabilityMode:
      candidate.encodings.length === 1 ? candidate.encodings[0].scalabilityMode : undefined,
    onStats: cameraStatsHandler
  })
}

async function downgradeCameraToH264(ctx) {
  if (!isActiveShare(ctx) || isH264Codec(ctx.cameraCodec)) return false
  const h264 = findVideoCodec('video/h264')
  if (!h264) return false

  const candidate = await produceCameraWithFallback(ctx, h264)
  if (!isActiveShare(ctx)) {
    await discardUnadoptedShareProducer(candidate.producer)
    throw shareSupersededError()
  }
  await setDegradationPreference(candidate.producer, 'maintain-framerate')
  // stopShareContext() can run while setParameters is pending. Do not adopt a
  // successor into an already-stopped context: it would no longer be owned by
  // the context and its server-side producer could outlive the share.
  if (!isActiveShare(ctx) || ctx.track?.readyState === 'ended') {
    await discardUnadoptedShareProducer(candidate.producer)
    throw shareSupersededError()
  }
  adoptCameraProducer(ctx, candidate)
  cacheCameraCodecPreference()
  console.log(`[Soup] Camera codec downgraded to H264 simulcast [id:${candidate.producer.id}]`)
  return true
}

function cameraStatsHandler(ctx, stats) {
  if (!isActiveShare(ctx)) return
  ctx.onEncoderStats?.(stats)
  if (
    ctx.cameraTransition ||
    ctx.cameraFallbackAttempted ||
    ctx.paused ||
    !ctx.producer ||
    !/^video\/vp9$/i.test(ctx.cameraCodec?.mimeType ?? '')
  )
    return

  // A measured libvpx/software VP9 result is the camera probe's negative
  // verdict. Unknown implementations are intentionally left alone, and the
  // verdict is only written after H.264 replacement succeeds.
  if (stats.hardware !== false) return
  ctx.cameraFallbackAttempted = true
  const transition = downgradeCameraToH264(ctx).catch((error) => {
    if (!isShareSupersededError(error)) {
      console.warn('[Soup] Camera H264 fallback failed; keeping VP9:', error)
    }
    return false
  })
  ctx.cameraTransition = transition
  void transition.finally(() => {
    if (ctx.cameraTransition === transition) ctx.cameraTransition = null
  })
}

// ─── Share webcam ────────────────────────────────────────────────
// Streams a camera device from its own slot, beside any screen share, through
// the same stop/preview/remote-render paths. Camera capture is capped
// at an HD/30fps ideal to avoid opening a 4K-native webcam that the sender would
// immediately crush into its 2.5 Mbps ceiling.
//
// A webcam is not a stream: it publishes without a stream key, and anyone in
// the channel may receive it without asking the backend first.
export async function shareCamera(
  deviceId,
  onEncoderStats,
  onProducerReplaced = undefined,
  // Fires once with a reason when the server ends the share (see
  // endShareFromServer).
  onShareEnded = undefined
) {
  const transport = getProducerTransport()
  if (!transport) throw new Error('Not connected to voice')
  const ctx = {
    type: 'camera',
    transport,
    stream: null,
    track: null,
    audioTrack: null,
    nativeAudio: null,
    producer: null,
    audioProducer: null,
    statsStop: null,
    stopPromise: null,
    stopped: false,
    onEncoderStats,
    onProducerReplaced,
    onShareEnded,
    streamKey: null,
    paused: null,
    cameraCodec: null,
    cameraEncodings: null,
    cameraTransition: null,
    cameraFallbackAttempted: false
  }
  await claimShareContext(ctx)

  try {
    const videoConstraints = {
      width: { ideal: 1280 },
      height: { ideal: 720 },
      frameRate: { ideal: 30 },
      ...(deviceId ? { deviceId: { exact: deviceId } } : {})
    }
    const stream = await navigator.mediaDevices.getUserMedia({
      video: videoConstraints,
      audio: false
    })
    if (!isActiveShare(ctx)) {
      stopStreamTracks(stream)
      throw shareSupersededError()
    }
    ctx.stream = stream

    const track = stream.getVideoTracks()[0]
    if (!track) throw new Error('The selected camera did not provide a video track')
    ctx.track = track
    track.onended = () => {
      void stopShareContext(ctx)
    }
    track.contentHint = 'motion'

    const initialCandidate = await produceCamera(ctx)
    if (isH264Codec(initialCandidate.codec) && initialCandidate.encodings.length > 1) {
      console.log('[Soup] Camera sharing with H264 simulcast (thumbnail + full layers)')
    }
    // The channel's codecs may have changed while this was being produced.
    applyChannelCodecsTo(ctx)

    const previewStream = new MediaStream([track])
    return {
      id: ctx.producer.id,
      stream: previewStream,
      codec: codecLabel(ctx.producer.rtpParameters),
      stop: () => stopShareContext(ctx)
    }
  } catch (err) {
    await stopShareContext(ctx)
    throw err
  }
}

// ─── Channel codec changes ───────────────────────────────────────
// The voice server only takes video in a codec every member of the channel can
// decode, and that set shrinks when someone joins who can't decode what we're
// sending. Move each live share onto a codec still allowed. Its producer
// replaces the old source, so viewers keep the tile and move to the new stream.
// Called on every Codecs event and Channel snapshot; a no-op while the codec is
// allowed.
export function applyChannelCodecs() {
  for (const ctx of Object.values(shares)) applyChannelCodecsTo(ctx)
}

function applyChannelCodecsTo(ctx) {
  if (!ctx?.producer || !isActiveShare(ctx) || shareCodecAllowed(ctx)) return
  // A native share stays native: it changes to the first codec a native share would start with
  // now (High to Baseline), on the same capture. With none, or when the change fails, it goes
  // to Chromium. A change under way looks again once it is done.
  if (ctx.producer.native) {
    if (ctx.nativeCodecChange || ctx.nativeFallback) return
    const [next] = nativeScreenCodecNames(ctx, ctx.nativeSidecarCodecs)
    if (!next) {
      void fallBackFromNativeShare(ctx, 'codec-not-allowed')
      return
    }
    void changeNativeShareCodec(ctx, next, 'codec-not-allowed')
    return
  }
  // The same slot the encoder fallbacks use, so the two never produce at once.
  const slot = ctx.type === 'camera' ? 'cameraTransition' : 'screenTransition'
  const previous = ctx[slot]
  const transition = (async () => {
    // A fallback already under way may land on an allowed codec by itself.
    await previous?.catch(() => {})
    if (!ctx.producer || !isActiveShare(ctx) || shareCodecAllowed(ctx)) return
    const sent =
      ctx.type === 'camera'
        ? negotiatedVideoMime(ctx.producer)
        : videoCodecOfRtpParameters(ctx.producer.rtpParameters)
    console.warn(
      `[Soup] ${sent} is no longer allowed in this channel; moving the ${ctx.type} share`
    )
    if (ctx.type === 'camera') {
      await produceCamera(ctx)
      return
    }
    // The share's candidates as a new share would have them, so High that left the list
    // moves to Baseline. Only here does a live share change codec for the channel: a list
    // that grows again moves nothing back up.
    const candidate = await produceInitialScreenWithFallback(ctx)
    if (!isActiveShare(ctx)) {
      await discardUnadoptedShareProducer(candidate.producer)
      throw shareSupersededError()
    }
    adoptScreenProducer(ctx, candidate)
  })().catch((error) => {
    if (isShareSupersededError(error)) return
    // The share keeps running; whoever can't decode it can't watch it.
    console.error(`[Soup] Could not move the ${ctx.type} share to an allowed codec:`, error)
  })
  ctx[slot] = transition
  void transition.finally(() => {
    if (ctx[slot] === transition) ctx[slot] = null
  })
}

// By the codec's name, which tells H264 High from Baseline: a High share must move
// when H264High leaves the list though H264 stays.
function shareCodecAllowed(ctx) {
  const codec = videoCodecOfRtpParameters(ctx.producer?.rtpParameters)
  return codec == null || videoCodecAllowed(codec)
}

// ─── Pause a share ───────────────────────────────────────────────
// The owner's pause: the share stays published, but its sources stop
// forwarding to every viewer, who sees a paused frame (SourceUpdated) rather
// than the last one. Local producers pause too, so nothing is encoded or sent.
// The capture keeps running and the self preview shares its track, so the
// preview goes dark with it. Resolves false when there's no share of that type
// ('screen' | 'camera') to pause.
export async function setSharePaused(type, paused) {
  const ctx = shares[type]
  if (!ctx || !isActiveShare(ctx) || !ctx.producer) return false
  ctx.paused = paused === true
  const shareProducers = [ctx.producer, ctx.audioProducer].filter(Boolean)
  for (const producer of shareProducers) {
    if (ctx.paused) producer.pause()
    else producer.resume()
  }
  await Promise.all(shareProducers.map((producer) => setSourcePaused(producer.id, ctx.paused)))
  console.log(
    `[Soup] ${ctx.type === 'camera' ? 'Camera' : 'Screen'} share ${ctx.paused ? 'paused' : 'resumed'}`
  )
  return true
}

// ─── Stop a share ────────────────────────────────────────────────
// Stops the share of that type ('screen' | 'camera'), or both without one.
export async function stopShare(type) {
  return enqueueShareClaim(async () => {
    for (const slot of type ? [type] : ['screen', 'camera']) {
      const ctx = shares[slot]
      if (!ctx) continue
      await stopShareContext(ctx)
      console.log(`[Soup] ${slot === 'camera' ? 'Camera' : 'Screen'} share stopped`)
    }
  })
}

// The live shares, screen and camera (zero to two).
export function getShareContexts() {
  return Object.values(shares).filter((ctx) => ctx && !ctx.stopped)
}

export function resetActiveScreenShare() {
  for (const ctx of Object.values(shares)) {
    if (ctx) void stopShareContext(ctx, { notifyServer: false })
  }
}

// The voice server closed one of a share's sources on its own: a channel
// switch, or the backend ending our stream. Stop that share and tell its owner.
// The share's other source is closed on the server too, unless the same Closed
// already took it (closeServerProducer then finds nothing to close).
export function endShareFromServer(producerId) {
  const ctx = Object.values(shares).find(
    (share) =>
      share && (share.producer?.id === producerId || share.audioProducer?.id === producerId)
  )
  if (!ctx) return
  const notify = isActiveShare(ctx)
  void stopShareContext(ctx)
  if (notify) ctx.onShareEnded?.('server-closed')
}

export function stopScreenEncoderStats() {
  for (const ctx of Object.values(shares)) {
    if (!ctx) continue
    ctx.statsStop?.()
    ctx.statsStop = null
  }
}
