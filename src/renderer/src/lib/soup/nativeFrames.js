// The window's frame channel as the native call's receive path asks for it: opened once per call
// (nativeVideo.js), its answer kept for that call, and what its failures become. soup/index.js
// holds one; no browser API here, so node:test drives it.
//   node --test src/renderer/src/lib/soup/nativeFrames.test.mjs
//
// A channel that did not open stays failed for the rest of its call: the call's later pictures
// do not wait on it again, and each goes through the one failure controller (nativeStreams.js).
// A new call tries afresh. A channel that ended by itself after it opened fails every picture it
// carried, and the next picture asks for a new one. A window that cannot show native pictures
// (nativeVideo.js's notShown) asks for no channel again: each later picture fails at once through
// the controller, in this call and the next.

// What a picture whose call's frame channel did not open failed of.
export const FRAME_CHANNEL_DID_NOT_OPEN = 'the frame channel did not open'

//   video            nativeVideo.js's { open, close, onClosed }
//   currentCall()    the native call now, or null
//   failures         the failure controller (createNativeStreamFailures)
//   nativePictures() the source ids of the pictures held on the native path now
//   log              { warn }
export function createNativeFrames({
  video,
  currentCall,
  failures,
  nativePictures,
  log = console
}) {
  // { call, promise (resolves whether it connected) }, or null before it is asked for or once it
  // ended after opening.
  let frames = null

  // Whether `call`'s frame channel is up: opened at the first ask of the call, the same answer
  // after, a failed open included.
  function framesFor(call) {
    if (video.notShown?.()) return Promise.resolve(false)
    if (frames?.call === call) return frames.promise
    const pid = call?.session?.pid
    if (pid == null) return Promise.resolve(false)
    const opened = { call, promise: null }
    frames = opened
    opened.promise = video.open(pid).then(
      () => true,
      (err) => {
        log.warn(
          "[Soup] The native call's frame channel did not open; this call's pictures fail natively:",
          err?.message ?? err
        )
        return false
      }
    )
    return opened.promise
  }

  // The call's channel is closed here (the call is left).
  function close() {
    if (!frames) return
    frames = null
    video.close()
  }

  // A picture or a stream's sound that would go native but its call's frame channel did not open,
  // or this window cannot show native pictures: the one failure path. Returns whether it is now
  // received by Chromium (the fallback is on).
  function failStream(sourceId) {
    failures.failed(sourceId, video.notShown?.() ?? FRAME_CHANNEL_DID_NOT_OPEN)
    return failures.fallback
  }

  // The channel ended by itself (the window's end failed, or the process went): every picture it
  // carried failed. A later picture asks for a new channel.
  video.onClosed((reason) => {
    const opened = frames
    if (!opened || opened.call !== currentCall()) return
    frames = null
    for (const id of nativePictures()) {
      if (nativePictures().includes(id)) failures.failed(id, `the frame channel ${reason}`)
    }
  })

  return { framesFor, close, failStream }
}
