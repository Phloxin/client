// The sound of a native screen share (soup/nativeShare.js) when its sidecar captures and sends it
// itself: what the share asks the sidecar for in `open`, and the StreamAudio source the sound goes
// out on, in the share's stream beside the video, on the same transport. The source's
// producer-like object sits in the share context's `audioProducer` (soup/screenShare.js), so
// stop, pause and the server ending the share treat it like a Chromium producer. The sound
// never takes the share down: when it cannot be had, or ends, the share goes on video-only.
// Kept apart from nativeShare.js so it can be tested:
//   node --test src/renderer/src/lib/soup/nativeShareAudio.test.mjs

// The picker's modes the sidecar captures itself. 'system-legacy' is Chromium's loopback, which
// rides Chromium's own capture of the screen; 'none' is no sound.
const CAPTURE_MODES = new Set(['app', 'system', 'system-exclude-self'])
// The sidecar's test sound (main's status.testAudio, under the e2e harness only).
const TONE = 'tone'

// open's `audio` for a native share, or null for none:
//   audioMode     the picker's: 'app', 'system', 'system-exclude-self', 'system-legacy' or 'none'
//   audioTargets  for 'app' the picker's targets: the shared window's source id on Windows, the
//                 playback apps' process ids on Linux. None: no request, the share's sound
//                 goes as it did before sidecars had any
//   testAudio     main's status.testAudio: 'tone' asks for the sidecar's test tone whatever
//                 the picker chose
export function nativeShareAudioRequest({ audioMode, audioTargets = null, testAudio = null } = {}) {
  if (testAudio === TONE) return { mode: TONE }
  if (!CAPTURE_MODES.has(audioMode)) return null
  if (audioMode !== 'app') return { mode: audioMode }
  const targets = Array.isArray(audioTargets) ? audioTargets.filter((t) => t != null) : []
  return targets.length > 0 ? { mode: 'app', targets: targets.map(String) } : null
}

// The StreamAudio source's producer-like object. Pausing sets a flag only: the node pauses the
// source (setSharePaused) and the engine keeps sending, as for the native video. Closing it here
// leaves the source on the node to its owner (stopShareContext, or the share's own end).
//   id             the source's id (a LocalId as a string, like a producer's)
//   rtpParameters  the sidecar's audio_rtp_parameters
//   streamKey      the stream it is in
//   stats()        the engine's latest statistics, whose `audio` part is the sound's
export function createNativeAudioProducer({ id, rtpParameters, streamKey, stats = () => null }) {
  let closed = false
  let paused = false
  return {
    native: true,
    id,
    kind: 'audio',
    rtpParameters,
    appData: { produced: 'ScreenShareAudio', streamKey },
    rtpSender: null,
    track: null,
    get closed() {
      return closed
    },
    get paused() {
      return paused
    },
    pause() {
      paused = true
    },
    resume() {
      paused = false
    },
    close() {
      closed = true
    },
    getStats: async () => new Map(),
    // The engine's latest once-a-second statistics of the sound, for the stream debug panel
    // (soup/streamDiagnostics.js). Null until the first, and once closed.
    get debugStats() {
      return closed ? null : (stats()?.audio ?? null)
    }
  }
}

// The sound's part of a native share's start and life, driven by nativeShare.js:
//   opened(answer)          the open's answer: audio_rtp_parameters (the sound will be sent) or
//                           audio_error (it cannot be had), or neither (this sidecar captures no
//                           sound, or none was asked for)
//   createSource(isActive)  before the engine's start: the StreamAudio source on the share's
//                           transport. Throws only when the share was stopped meanwhile
//   ended(message)          the sidecar's audio_error event: the sound stopped, the video goes on
//   goLive()                the share is live: an end from now on goes to onEnded
//   close({ ownSource })    the share is closing; `ownSource`: the source is still ours to close
//                           on the node (a start that failed)
// and tells: producer (the live source's object, or null), error (why there is no sound, to be
// told once the share is live; null when there is nothing to tell), onSidecar (the sidecar took
// the share's sound: a fallback to Chromium must start the sound there).
//   request    nativeShareAudioRequest's, or null
//   aux        the share's transport: createAudioSource(rtpParameters, streamKey), closeSource(id)
//   onEnded(message)  the sound ended while the share was live
//   log        console, or a stand-in
export function createNativeShareAudio({
  request = null,
  aux,
  streamKey,
  stats = () => null,
  onEnded = null,
  log = console
}) {
  let rtpParameters = null
  let producer = null
  let error = null
  let onSidecar = false
  let live = false
  let closed = false
  // Whether onEnded told of `error` already.
  let told = false

  // The source leaves the node before the share's transport does, so that transport's close is
  // not taken for the server ending the share.
  const dropSource = () => {
    if (!producer) return
    producer.close()
    aux?.closeSource(producer.id)
    producer = null
  }

  return {
    get producer() {
      return producer && !producer.closed ? producer : null
    },
    get error() {
      return told ? null : error
    },
    get onSidecar() {
      return onSidecar
    },
    opened(answer) {
      if (!request || closed) return
      if (answer?.audio_rtp_parameters) {
        rtpParameters = answer.audio_rtp_parameters
        onSidecar = true
      } else if (answer?.audio_error != null) {
        error = String(answer.audio_error)
        onSidecar = true
        log.warn(`[Soup] Native share: no sound from the engine, sharing video-only: ${error}`)
      }
    },
    async createSource(isActive) {
      if (closed || !rtpParameters || error != null) return null
      let id
      try {
        id = await aux.createAudioSource(rtpParameters, streamKey)
      } catch (err) {
        if (!isActive()) throw err
        // The node did not take the sound: the share goes on video-only. The engine keeps
        // sending its sound, which the node drops, as the protocol has no command to stop it.
        // Chromium's capture does not stand in: the sidecar took the share's sound (onSidecar).
        error = err?.message ?? String(err)
        log.warn(`[Soup] Native share: the node did not take the sound, sharing video-only:`, err)
        return null
      }
      // Ended or closed while the node made it.
      if (closed || error != null) {
        aux.closeSource(id)
        if (!isActive()) throw new Error('The native share ended while its sound was created')
        return null
      }
      producer = createNativeAudioProducer({ id, rtpParameters, streamKey, stats })
      return id
    },
    ended(message) {
      if (closed || !onSidecar || error != null) return
      error = String(message ?? 'the sound ended')
      log.warn(`[Soup] Native share: the sound ended, sharing video-only: ${error}`)
      const hadSource = producer != null
      dropSource()
      // Before the share is live its start tells of it (error).
      if (live && hadSource) {
        told = true
        onEnded?.(error)
      }
    },
    goLive() {
      live = true
    },
    close({ ownSource = false } = {}) {
      if (closed) return
      closed = true
      if (ownSource) dropSource()
      producer?.close()
      producer = null
    },
    // For the test hooks: no key material.
    testInfo() {
      return {
        asked: request ? request.mode : null,
        onSidecar,
        sourceId: producer?.id ?? null,
        paused: producer ? producer.paused : null,
        error,
        stats: producer ? producer.debugStats : null
      }
    }
  }
}
