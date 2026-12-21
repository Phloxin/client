// The window's end of the media engine's frame channel (native/media-engine/PROTOCOL.md, "The
// frame channel"): the pictures of this window's voice process arrive here, in the window's
// renderer process, through the frame bridge (native/frame-bridge), are imported as GPU textures
// with Electron's sharedTexture and handed to the page as VideoFrames. Nothing is copied: the
// page's VideoFrame is the imported texture, and crossing the context bridge hands over the same
// frame. The main process only says where the bridge is and tells the voice process the name this
// window listens on; it never sees a picture.
//
// A picture is released back to the voice process once Electron says nothing uses its texture any
// more: the page closed its VideoFrame (or a MediaStreamTrackGenerator did, having written it) and
// the GPU is done with it. Until then the voice process does not write into that surface.
//
// When this window's context goes (a reload, the window closing), the channel is closed while the
// bridge can still be called, and nothing calls the bridge after: Electron still runs the release
// callbacks of the textures the page held, after Node and the bridge's native side are torn down,
// and a call into the bridge then takes the renderer process down. The voice process takes back
// every picture of a channel when its end closes, so those releases are not needed.
//
// A picture imported without complaint is not yet known to be shown: a window whose GPU cannot use
// the voice process's surfaces (as under an X server without a GPU) takes every picture and shows
// nothing. So the first picture of each sink is read back from a copy of it, one read at a time: a
// read that fails is a picture that could not be shown, one that comes back makes the sink known to
// show and it is not read again. The pictures between reads count neither way. A sink whose reads
// fail for SINK_FAILURE_MS has failed, and with it the window: main hears that once.
//
// Linux only: elsewhere `open` rejects and the window has no frame channel.

// How long the voice process may take to connect once told the name.
export const CONNECT_TIMEOUT_MS = 2000

// A sink whose pictures keep coming and none of them can be shown for this long has failed; one
// picture that cannot be is no failure.
export const SINK_FAILURE_MS = 1000

// Why a sink failed whose pictures were imported but could not be read back: a window whose GPU
// cannot use the voice process's surfaces imports them without complaint and shows nothing, and
// a read of such a picture fails at once. And what that says of the whole window.
export const PICTURES_NOT_SHOWN = 'its pictures cannot be shown in this window'
export const WINDOW_CANNOT_SHOW = 'this window cannot show native pictures'

// How long a read of a picture may stay out; past it the read is given up and counts neither way.
export const READ_DEADLINE_MS = 2000

// ITU-T H.273 code points to the names Electron's colour space takes; what the table does not
// know is BT.709 (the code point 2, unspecified, included).
const PRIMARIES = { 1: 'bt709', 5: 'bt470bg', 6: 'smpte170m', 9: 'bt2020' }
const TRANSFER = { 1: 'bt709', 6: 'smpte170m', 13: 'srgb', 16: 'pq', 18: 'hlg' }
const MATRIX = { 0: 'rgb', 1: 'bt709', 5: 'bt470bg', 6: 'smpte170m', 9: 'bt2020-ncl' }

// A picture message as sharedTexture.importSharedTexture takes it. The coded size given is the
// visible rectangle's extent: Electron makes a VideoFrame's natural size its coded size, so a
// 1080-line picture coded 1088 lines high would otherwise show 1088 lines, stretched. The planes'
// offsets and pitches still describe the real buffer.
export function textureInfo(picture, fds) {
  const visible = picture.visible
  const cs = picture.color_space ?? {}
  return {
    pixelFormat: picture.format,
    codedSize: { width: visible.x + visible.width, height: visible.y + visible.height },
    visibleRect: visible,
    colorSpace: {
      primaries: PRIMARIES[cs.primaries] ?? 'bt709',
      transfer: TRANSFER[cs.transfer] ?? 'bt709',
      matrix: MATRIX[cs.matrix] ?? 'bt709',
      range: cs.full_range ? 'full' : 'limited'
    },
    timestamp: picture.timestamp_us,
    handle: {
      nativePixmap: {
        // Electron reads the modifier as a decimal string.
        modifier: BigInt(picture.handle.modifier).toString(),
        planes: picture.handle.planes.map((plane, i) => ({
          stride: plane.stride,
          offset: plane.offset,
          size: plane.size,
          fd: fds[i]
        }))
      }
    }
  }
}

// What a picture is described to the page as: its sink and id, its shown size, its time, and a
// test source's own fields.
function infoOf(picture) {
  return {
    sink: picture.sink,
    frame: picture.frame,
    width: picture.visible.width,
    height: picture.visible.height,
    timestamp_us: picture.timestamp_us,
    ...(picture.test ? { test: picture.test } : {})
  }
}

//   invoke(channel, ...args)  ipcRenderer.invoke
//   sharedTexture             Electron's sharedTexture (its `subtle.importSharedTexture`)
//   load(path)                loads the frame bridge addon
//   log                       { log, warn }
//   now()                     milliseconds, for how long a sink's pictures have failed
//   readDeadlineMs            how long a read of a picture may stay out
export function createNativeVideoBridge({
  invoke,
  sharedTexture,
  load,
  log = console,
  connectTimeoutMs = CONNECT_TIMEOUT_MS,
  now = () => performance.now(),
  readDeadlineMs = READ_DEADLINE_MS
}) {
  // undefined until looked for, then the addon or null.
  let addon
  // The channel now: { pid, channel, onPicture, onClosed, onSinkFailed, settle, timer, ended,
  // failing }.
  let current = null
  // The window's context is going: the bridge is not called again.
  let gone = false
  const counts = {
    pictures: 0,
    imported: 0,
    importErrors: 0,
    released: 0,
    refusedPeers: 0,
    unreadable: 0,
    reads: 0,
    readErrors: 0
  }
  // Main was told that this window cannot show native pictures.
  let toldMain = false

  async function bridge() {
    if (addon !== undefined) return addon
    const path = await invoke('nativevideo:bridge')
    try {
      addon = path ? load(path) : null
    } catch (err) {
      log.warn('[nativeVideo] The frame bridge could not be loaded:', err?.message ?? err)
      addon = null
    }
    return addon
  }

  // A picture the page will not get: its descriptors closed, and released at once.
  function refuse(entry, fds, frame) {
    entry.channel.closeFds(fds)
    if (Number.isSafeInteger(frame)) entry.channel.release([frame])
  }

  // What is known of `sink`'s pictures on this channel.
  function runOf(entry, sink) {
    let run = entry.failing.get(sink)
    if (!run)
      entry.failing.set(sink, (run = { since: null, told: false, shows: false, reading: false }))
    return run
  }

  // A picture of `sink` that could not be shown. An unbroken run of them lasting SINK_FAILURE_MS
  // is that sink's failure, told to the page once; a picture that could not be read back says the
  // same of the whole window, and main hears that once.
  function pictureFailed(entry, sink, reason) {
    const run = runOf(entry, sink)
    run.since ??= now()
    if (run.told || now() - run.since < SINK_FAILURE_MS) return
    run.told = true
    const windowReason = reason === PICTURES_NOT_SHOWN ? WINDOW_CANNOT_SHOW : null
    log.warn(`[nativeVideo] Sink ${sink} failed: ${reason}`)
    if (windowReason) tellMain(windowReason)
    try {
      entry.onSinkFailed?.(sink, reason, windowReason)
    } catch (err) {
      log.warn('[nativeVideo] The page failed on a sink failure:', err?.message ?? err)
    }
  }

  // A picture of `sink` was shown: a run of failed ones ends.
  function pictureShown(entry, sink) {
    runOf(entry, sink).since = null
  }

  function tellMain(reason) {
    if (toldMain) return
    toldMain = true
    log.warn(`[nativeVideo] ${reason}: main is told`)
    Promise.resolve()
      .then(() => invoke('nativevideo:not-shown', reason))
      .catch((err) => log.warn('[nativeVideo] main could not be told:', err?.message ?? err))
  }

  // An imported picture of a sink not yet known to show: read back from a copy of it, if no read
  // of that sink is out. The copy is closed whatever the read does; a read given up at its
  // deadline, or one that ends after the channel did, counts neither way.
  function readBack(entry, sink, frame) {
    const run = runOf(entry, sink)
    if (run.shows || run.reading || run.told) return
    let copy
    try {
      copy = frame.clone()
    } catch {
      return
    }
    run.reading = true
    counts.reads++
    let reading
    try {
      reading = Promise.resolve(copy.copyTo(new Uint8Array(copy.allocationSize())))
    } catch (err) {
      reading = Promise.reject(err)
    }
    let timer = null
    const deadline = new Promise((resolve) => {
      timer = setTimeout(() => resolve(null), readDeadlineMs)
    })
    Promise.race([
      reading.then(
        () => true,
        () => false
      ),
      deadline
    ]).then((shown) => {
      clearTimeout(timer)
      try {
        copy.close()
      } catch {
        // Closed already.
      }
      run.reading = false
      if (shown == null || entry !== current || entry.ended || gone) return
      if (shown) {
        run.shows = true
        pictureShown(entry, sink)
        return
      }
      counts.readErrors++
      pictureFailed(entry, sink, PICTURES_NOT_SHOWN)
    })
  }

  function picture(entry, message) {
    // Null: a message the bridge dropped when the channel ended, before it got here.
    if (!message || gone) return
    const { fds } = message
    let p
    try {
      p = JSON.parse(message.message).picture
    } catch {
      p = null
    }
    if (!p || !Number.isSafeInteger(p.frame)) {
      counts.unreadable++
      entry.channel.closeFds(fds)
      return
    }
    if (entry !== current || entry.ended) return refuse(entry, fds, p.frame)
    counts.pictures++
    let imported
    try {
      imported = sharedTexture.subtle.importSharedTexture(textureInfo(p, fds))
    } catch (err) {
      counts.importErrors++
      if (counts.importErrors <= 3) log.warn('[nativeVideo] A picture could not be imported:', err?.message ?? err)
      refuse(entry, fds, p.frame)
      pictureFailed(entry, p.sink, 'its pictures could not be imported')
      return
    }
    // The import holds duplicates of its own.
    entry.channel.closeFds(fds)
    let frame
    try {
      frame = imported.getVideoFrame()
    } catch (err) {
      counts.importErrors++
      imported.release()
      entry.channel.release([p.frame])
      if (counts.importErrors <= 3) log.warn('[nativeVideo] A picture has no frame:', err?.message ?? err)
      pictureFailed(entry, p.sink, 'its pictures had no frame')
      return
    }
    counts.imported++
    if (runOf(entry, p.sink).shows) pictureShown(entry, p.sink)
    else readBack(entry, p.sink, frame)
    // Called once every VideoFrame made from it is gone and the GPU is done with the texture;
    // possibly after the context went.
    imported.release(() => {
      counts.released++
      if (!gone) entry.channel.release([p.frame])
    })
    try {
      entry.onPicture(frame, infoOf(p))
    } catch (err) {
      frame.close()
      log.warn('[nativeVideo] The page did not take a picture:', err?.message ?? err)
    }
  }

  function state(entry, value) {
    if (value === 'connected') {
      clearTimeout(entry.timer)
      entry.settle?.(null)
      return
    }
    if (typeof value === 'string' && value.startsWith('refused')) {
      counts.refusedPeers++
      log.warn(`[nativeVideo] A process that is not the voice process ${entry.pid} was refused`)
      return
    }
    if (value === 'closed') end(entry, 'closed')
  }

  // The channel is over: the page is told once, an open still waiting fails.
  function end(entry, reason) {
    if (entry.ended) return
    entry.ended = true
    clearTimeout(entry.timer)
    if (current === entry) current = null
    entry.channel.close()
    entry.settle?.(new Error(`the frame channel ${reason} before the voice process connected`))
    entry.settle = null
    try {
      entry.onClosed?.(reason)
    } catch (err) {
      log.warn('[nativeVideo] The page failed on the end of the channel:', err?.message ?? err)
    }
  }

  // Opens the window's frame channel to its voice process `pid`, in place of any open one.
  // Resolves once that process connected; rejects (nothing left open) when there is no bridge
  // here, main did not tell the process (not this window's, or gone), or it did not connect in
  // time. onPicture(frame, info) for every picture: a VideoFrame the page owns and must close (a
  // MediaStreamTrackGenerator closes what it is written), info { sink, frame, width, height,
  // timestamp_us, test? }. onClosed(reason) once, when the channel ends after it was opened.
  // onSinkFailed(sink, reason, windowReason) once per sink whose pictures, still coming, could not
  // be imported, given a frame or read back for SINK_FAILURE_MS; `windowReason` (else null) when
  // that says this window cannot show native pictures at all.
  async function open(pid, onPicture, onClosed, onSinkFailed) {
    if (!Number.isSafeInteger(pid) || typeof onPicture !== 'function') {
      throw new Error('nativeVideo.open takes the voice process pid and a picture callback')
    }
    close()
    if (gone) throw new Error('the window is going')
    if (typeof sharedTexture?.subtle?.importSharedTexture !== 'function') {
      throw new Error("this Electron cannot import a picture's texture")
    }
    const found = await bridge()
    if (!found) throw new Error('no frame bridge in this window')
    const entry = {
      pid,
      channel: null,
      onPicture,
      onClosed,
      onSinkFailed: typeof onSinkFailed === 'function' ? onSinkFailed : null,
      ended: false,
      settle: null,
      timer: null,
      // sink -> { since (the first failed picture of the run now, or null), told, shows (a read
      // came back), reading (a read is out) }
      failing: new Map()
    }
    const connected = new Promise((resolve, reject) => {
      entry.settle = (err) => {
        entry.settle = null
        if (err) reject(err)
        else resolve()
      }
    })
    entry.channel = found.openChannel(
      pid,
      (message) => picture(entry, message),
      (value) => state(entry, value)
    )
    current = entry
    let told = false
    try {
      told = await invoke('nativevideo:connect', pid, entry.channel.name)
    } catch (err) {
      log.warn('[nativeVideo] main could not tell the voice process:', err?.message ?? err)
    }
    if (!told) {
      end(entry, 'refused by main')
      await connected.catch(() => {})
      throw new Error('the voice process was not told where to connect')
    }
    if (entry.settle) {
      entry.timer = setTimeout(() => end(entry, 'timed out'), connectTimeoutMs)
    }
    return connected
  }

  // Closes the channel now; the page hears no onClosed for a channel it closed itself.
  function close() {
    const entry = current
    if (!entry) return
    entry.onClosed = null
    end(entry, 'closed here')
  }

  // The window's context is going and the bridge can still be called (the preload hears it before
  // Node is torn down): the channel is closed now, without telling the page, and nothing calls the
  // bridge after.
  function contextGone() {
    if (gone) return
    if (current) log.log('[nativeVideo] The window is going: its frame channel is closed')
    close()
    gone = true
  }

  function stats() {
    return {
      open: current != null && !current.settle,
      pid: current?.pid ?? null,
      ...counts,
      // Imported and not yet given back: what the window holds of the voice process's surfaces.
      held: counts.imported - counts.released
    }
  }

  return { open, close, stats, contextGone }
}
