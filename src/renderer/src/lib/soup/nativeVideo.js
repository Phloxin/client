// The native call's received pictures as the app shows every remote picture: one MediaStream per
// video sink, whose track is a MediaStreamTrackGenerator written with each of the sink's pictures
// as it comes from this window's frame channel (the preload's window.api.nativeVideo). The
// streams go where a Chromium consumer's go (onVideoStream), so the tiles, the pop-out, the
// minimap, theatre mode and fullscreen take them unchanged.
//
// A picture is written as it comes and shown at the next frame the compositor makes; the newest
// wins. Writing hands the VideoFrame to the generator, which closes it; a picture of a sink with
// no stream here is closed at once. Either way its surface goes back to the voice process when
// Electron says nothing uses it any more (the preload's release).
//
// The sinks belong to the voice process: when its channel ends (the process went, or the window
// closed the channel), every sink's track ends with it and the listeners hear why.
//
// A sink whose pictures cannot be shown has failed, and the sink-failure listeners hear it once:
// the preload could not import them, give them a frame or read them back for a second, they could
// not be written to its track for a second, or the sink was made when its channel had already
// ended. When the preload says that this window cannot show native pictures at all, the window
// keeps that word (notShown) for as long as it lives.

// Writes not yet taken by a generator, at most: a generator that takes none (its track ended
// under us) must not hold the voice process's surfaces. One more picture is closed unwritten.
export const MAX_PENDING_WRITES = 4

// A sink whose writes all fail for this long has failed; one failed write is no failure.
export const SINK_FAILURE_MS = 1000

//   bridge()     the preload's window.api.nativeVideo, or null
//   Generator    MediaStreamTrackGenerator
//   Stream       MediaStream
//   log          { log, warn }
//   now()        milliseconds, for how long a sink's writes have failed
export function createNativeVideo({
  bridge = () => globalThis.window?.api?.nativeVideo ?? null,
  Generator = globalThis.MediaStreamTrackGenerator,
  Stream = globalThis.MediaStream,
  log = console,
  now = () => performance.now()
} = {}) {
  // sink -> { generator, writer, stream, pictures, written, writeErrors, dropped, pending, last,
  // failingSince (the first failed write of the run now, or null), failed (told) }
  const sinks = new Map()
  // The channel: { pid, opening (its open's promise), open }, or null.
  let channel = null
  const closedListeners = new Set()
  const sinkFailedListeners = new Set()
  const counts = { pictures: 0, noSink: 0 }
  // Why this window cannot show native pictures (the preload's word), or null.
  let notShownReason = null

  function tellSinkFailed(sink, reason, windowReason = null) {
    log.warn(`[nativeVideo] Sink ${sink} failed: ${reason}`)
    for (const listener of [...sinkFailedListeners]) {
      try {
        listener(sink, reason, windowReason)
      } catch (err) {
        log.warn('[nativeVideo] A listener failed:', err?.message ?? err)
      }
    }
  }

  // The sink's failure, once, while it is still this sink.
  function sinkFailed(sink, entry, reason, windowReason = null) {
    if (entry.failed || sinks.get(sink) !== entry) return
    entry.failed = true
    tellSinkFailed(sink, reason, windowReason)
  }

  function closeFrame(frame) {
    try {
      frame.close()
    } catch {
      // Closed already.
    }
  }

  function picture(frame, info) {
    counts.pictures++
    const sink = sinks.get(info?.sink)
    if (!sink) {
      counts.noSink++
      closeFrame(frame)
      return
    }
    sink.pictures++
    sink.last = info
    if (sink.pending >= MAX_PENDING_WRITES) {
      sink.dropped++
      closeFrame(frame)
      return
    }
    sink.pending++
    const id = info.sink
    sink.writer.write(frame).then(
      () => {
        sink.pending--
        sink.written++
        sink.failingSince = null
      },
      () => {
        sink.pending--
        sink.writeErrors++
        closeFrame(frame)
        sink.failingSince ??= now()
        if (now() - sink.failingSince >= SINK_FAILURE_MS) {
          sinkFailed(id, sink, 'its pictures could not be shown')
        }
      }
    )
  }

  function endSink(sink) {
    sink.writer.close().catch(() => {})
    try {
      sink.generator.stop()
    } catch {
      // Ended already.
    }
  }

  // The channel ended by itself. One that never connected is not told to the closed listeners: its
  // open rejects, and that is the opener's answer for it.
  function ended(opened, reason) {
    if (channel !== opened) return
    channel = null
    for (const sink of sinks.values()) endSink(sink)
    sinks.clear()
    if (!opened.open) return
    log.warn(`[nativeVideo] The frame channel of voice process ${opened.pid} ended (${reason})`)
    for (const listener of [...closedListeners]) {
      try {
        listener(reason)
      } catch (err) {
        log.warn('[nativeVideo] A listener failed:', err?.message ?? err)
      }
    }
  }

  // Opens the window's frame channel to the voice process `pid` (resolves once it connected);
  // the same promise while that one is open or opening. A channel to another process is closed
  // first, its sinks with it.
  function open(pid) {
    if (channel?.pid === pid) return channel.opening
    close()
    const api = bridge()
    if (!api) return Promise.reject(new Error('no frame channel in this window'))
    const opened = { pid, opening: null, open: false }
    channel = opened
    opened.opening = api
      .open(
        pid,
        (frame, info) => picture(frame, info),
        (reason) => ended(opened, reason),
        (sink, reason, windowReason) => {
          if (typeof windowReason === 'string' && windowReason) notShownReason ??= windowReason
          if (channel !== opened) return
          const entry = sinks.get(sink)
          const word = notShownReason && windowReason ? notShownReason : null
          if (entry) sinkFailed(sink, entry, reason, word)
          else tellSinkFailed(sink, reason, word)
        }
      )
      .then(
        () => {
          opened.open = true
        },
        (err) => {
          if (channel === opened) channel = null
          throw err
        }
      )
    return opened.opening
  }

  // The MediaStream of `sink`'s pictures, made at the first ask; the same stream after. A sink
  // made with no channel (it ended while the sink was being made) gets no pictures: it is told
  // failed once the caller had its turn to keep the stream.
  function stream(sink) {
    let entry = sinks.get(sink)
    if (!entry) {
      const generator = new Generator({ kind: 'video' })
      entry = {
        generator,
        writer: generator.writable.getWriter(),
        stream: new Stream([generator]),
        pictures: 0,
        written: 0,
        writeErrors: 0,
        dropped: 0,
        pending: 0,
        last: null,
        failingSince: null,
        failed: false
      }
      sinks.set(sink, entry)
      if (channel == null) {
        // Told even if a reopen cleared it meanwhile: that ended its track.
        const made = entry
        queueMicrotask(() => {
          if (made.failed) return
          made.failed = true
          tellSinkFailed(sink, 'the frame channel had ended')
        })
      }
    }
    return entry.stream
  }

  // The sink is gone: its track ends, and its pictures still coming are closed unwritten.
  function removeSink(sink) {
    const entry = sinks.get(sink)
    if (!entry) return
    sinks.delete(sink)
    endSink(entry)
  }

  // Closes the channel and ends every sink; no listener hears it (the caller chose it).
  function close() {
    const was = channel
    channel = null
    for (const sink of sinks.values()) endSink(sink)
    sinks.clear()
    if (was) bridge()?.close()
  }

  // listener(reason) when the channel ends by itself. Returns the unsubscribe.
  function onClosed(listener) {
    closedListeners.add(listener)
    return () => closedListeners.delete(listener)
  }

  // listener(sink, reason, windowReason) once per sink whose pictures cannot be shown;
  // windowReason (else null) when that says this window cannot show native pictures. Returns the
  // unsubscribe.
  function onSinkFailed(listener) {
    sinkFailedListeners.add(listener)
    return () => sinkFailedListeners.delete(listener)
  }

  function stats() {
    return {
      pid: channel?.pid ?? null,
      open: channel?.open === true,
      ...counts,
      sinks: [...sinks].map(([sink, entry]) => ({
        sink,
        pictures: entry.pictures,
        written: entry.written,
        writeErrors: entry.writeErrors,
        dropped: entry.dropped,
        pending: entry.pending,
        // The newest picture's description as it came.
        last: entry.last
      })),
      bridge: bridge()?.stats() ?? null
    }
  }

  // Why this window cannot show native pictures, or null while nothing says so.
  function notShown() {
    return notShownReason
  }

  return { open, stream, removeSink, close, onClosed, onSinkFailed, notShown, stats }
}

// This window's: one frame channel per window.
export const nativeVideo = createNativeVideo()
