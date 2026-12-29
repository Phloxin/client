// The voice processes of the native media engine: one pylon-media-host per window that carries
// the voice of a call, or the microphone alone for the settings (native/media-engine/PROTOCOL.md,
// "Voice"). Separate from the share's sidecars (mediaEngine.js), which it does not touch: a
// window may have one of each. Kept free of Electron so it can be tested under node against a
// fake sidecar; mediaEngine.js wires it to IPC and to the windows' lives.
//
// This side starts the process, says hello and checks that the sidecar carries voice, writes the
// renderer's requests in the order they come, relays every message to the window that owns the
// process, and closes it (close, then a kill after the protocol's 2 s). Waiting for answers and
// deciding what a failure means are the renderer's (lib/soup/nativeVoice.js).
//
// What is written to a voice process carries our sending key and the others' receive keys
// (open_voice, key, set_profile, recv_key), so nothing written is ever logged, and no error made
// here repeats a request.

export const VOICE_PROTOCOL = 1
// A process whose stdin was closed and that has not exited by then is killed (PROTOCOL.md: gone
// within 2 s of deciding to exit).
export const KILL_AFTER_MS = 2000
// How long the hello may take.
export const HELLO_TIMEOUT_MS = 10_000
// How long an exited process's stdout may take to give its last lines.
const STDOUT_DRAIN_MS = 250

// The requests the renderer may write. `hello` and `close` are this side's own.
export const VOICE_REQUESTS = new Set([
  'open_voice',
  'open_voice_preview',
  'start',
  'key',
  'set_muted',
  'set_mic',
  'set_profile',
  'devices',
  'set_devices',
  'add_sink',
  'add_video_sink',
  'remove_sink',
  'set_stream',
  'set_sink_audio',
  'set_stream_bus',
  'set_output',
  'recv_key',
  'recv_key_remove',
  'restart_ice',
  'set_monitor'
])

// The requests of the sidecar's test hooks the renderer may also write to a process started with
// them (`testHooks`): the synthetic picture source, and the forced failure of a video sink.
export const TEST_HOOK_REQUESTS = new Set([
  'test_video_source',
  'test_video_source_stop',
  'test_video_source_stats',
  'test_fail_video'
])

// The name of a window's frame channel, as its frame bridge makes them (native/frame-bridge): an
// abstract socket name the voice process connects to (PROTOCOL.md, "The frame channel").
export const FRAME_CHANNEL_NAME = /^pylon-frames-[0-9a-f]{32}$/

const isStringList = (value) =>
  Array.isArray(value) && value.every((entry) => typeof entry === 'string')

// hello.voice as the sidecar says it, or null when it carries no voice (absent, or not the
// three lists PROTOCOL.md names).
export function helloVoice(hello) {
  const voice = hello?.voice
  if (voice == null || typeof voice !== 'object') return null
  const { opus, noise_suppression: noiseSuppression, echo_reference: echoReference } = voice
  if (![opus, noiseSuppression, echoReference].every(isStringList)) return null
  return {
    opus: [...opus],
    noise_suppression: [...noiseSuppression],
    echo_reference: [...echoReference]
  }
}

// hello.video as the sidecar says it (PROTOCOL.md, "Finding video"), or null when it receives no
// pictures here (absent, or not the shape the protocol names): { decode: [{ codec, hardware,
// software }], surfaces }.
export function helloVideo(hello) {
  const video = hello?.video
  if (video == null || typeof video !== 'object' || typeof video.surfaces !== 'boolean') return null
  if (!Array.isArray(video.decode)) return null
  const decode = []
  for (const entry of video.decode) {
    const fits =
      entry != null &&
      typeof entry === 'object' &&
      typeof entry.codec === 'string' &&
      typeof entry.hardware === 'boolean' &&
      typeof entry.software === 'boolean'
    if (!fits) return null
    decode.push({ codec: entry.codec, hardware: entry.hardware, software: entry.software })
  }
  return { decode, surfaces: video.surfaces }
}

// What the app knows of the voice sidecar's pictures, for status (the settings and the Debug
// Information overlay) and for the renderer's choice of path:
//   said                   the last voice sidecar's hello had `video` (false before the first
//                          hello, and from a sidecar built without it or on a system where it
//                          hands no picture out)
//   decode, surfaces       that hello's (empty and false without it)
//   frameBridge            the frame bridge addon is there for the windows
//   hardwareAcceleration   the app's hardware acceleration is on (without it no window can
//                          import a picture: every picture stays with Chromium)
//   gpuCompositing         Chromium composites on the GPU (with software compositing a window
//                          imports a picture and cannot read or show it: the same)
//   notShown               why the app's windows cannot show native pictures, as a window found
//                          for this run of the app (its pictures imported, none could be read
//                          back), or null: the same
export function voiceVideoStatus({
  video,
  frameBridge,
  hardwareAcceleration,
  gpuCompositing,
  notShown = null
}) {
  return {
    said: video != null,
    decode: video ? video.decode.map((entry) => ({ ...entry })) : [],
    surfaces: video?.surfaces === true,
    frameBridge: frameBridge === true,
    hardwareAcceleration: hardwareAcceleration === true,
    gpuCompositing: gpuCompositing === true,
    notShown: typeof notShown === 'string' && notShown ? notShown : null
  }
}

const cloneVideo = (video) =>
  video ? { decode: video.decode.map((entry) => ({ ...entry })), surfaces: video.surfaces } : null

function lineReader(onEach) {
  let buffer = ''
  return (chunk) => {
    buffer += chunk
    let end
    while ((end = buffer.indexOf('\n')) !== -1) {
      const line = buffer.slice(0, end)
      buffer = buffer.slice(end + 1)
      onEach(line)
    }
  }
}

// binary()      where the sidecar is (mediaEngineHost.js), or null
// exists(path)  whether a file is there
// enabled()     whether native media is on (the Native Media setting, nativeMediaSetting.js, and
//               the platform and PYLON_NATIVE_VOICE rules of nativeVoiceSetting.js): off, no process
//               is started
// spawn         child_process.spawn, or a stand-in with its signature
// log           { log, warn }
// testHooks()   whether a process is started with the sidecar's test hooks (the e2e harness
//               only), which lets the renderer write TEST_HOOK_REQUESTS to it
export function createVoiceHost({
  binary,
  exists,
  enabled,
  spawn,
  log = console,
  testHooks = () => false,
  killAfterMs = KILL_AFTER_MS,
  helloTimeoutMs = HELLO_TIMEOUT_MS
}) {
  // owner key (a window's webContents id) -> its voice process
  const processes = new Map()
  // hello.voice and hello.video of the last voice sidecar that said hello, or null before the
  // first (video also when that sidecar had none).
  let lastVoice = null
  let lastVideo = null

  function write(voice, message) {
    if (voice.gone || !voice.child.stdin?.writable) return false
    let line
    try {
      line = JSON.stringify(message) + '\n'
    } catch {
      // Says nothing of what it was asked to write.
      log.warn(`[nativeVoice ${voice.pid}] A request could not be written`)
      return false
    }
    voice.child.stdin.write(line)
    return true
  }

  function onLine(voice, line) {
    if (!line.trim()) return
    let message
    try {
      message = JSON.parse(line)
    } catch {
      log.warn(`[nativeVoice ${voice.pid}] Unreadable sidecar line`)
      return
    }
    const keys = message != null && typeof message === 'object' ? Object.keys(message) : []
    if (keys.length !== 1) {
      log.warn(`[nativeVoice ${voice.pid}] A sidecar line that is not one message`)
      return
    }
    const [name] = keys
    const body = message[name] ?? {}
    if (name === 'hello') {
      voice.hello?.resolve(body)
      voice.hello = null
      return
    }
    // The hello is not coming after these.
    if ((name === 'error' && body.fatal) || name === 'closed') {
      voice.hello?.reject(
        new Error(
          name === 'closed' ? `voice sidecar closed (${body.reason})` : String(body.message)
        )
      )
      voice.hello = null
    }
    voice.deliver({ pid: voice.pid, name, body })
  }

  // `unwatch`: undoes the owner's watch once the process is gone.
  function spawnVoice(key, path, deliver, unwatch) {
    const withTestHooks = testHooks() === true
    const child = spawn(path, withTestHooks ? ['--test-hooks'] : [], {
      stdio: ['pipe', 'pipe', 'pipe']
    })
    const voice = {
      key,
      child,
      pid: child.pid ?? null,
      testHooks: withTestHooks,
      deliver: (event) => {
        try {
          deliver(event)
        } catch (err) {
          log.warn(`[nativeVoice ${voice.pid}] Could not tell the window: ${err?.message ?? err}`)
        }
      },
      gone: false,
      closing: false,
      killTimer: null,
      exited: null,
      hello: null,
      unwatch
    }
    voice.exited = new Promise((resolve) => {
      const gone = (code, signal) => {
        if (voice.gone) return
        voice.gone = true
        clearTimeout(voice.killTimer)
        voice.hello?.reject(new Error(`voice sidecar exited (${signal ?? code})`))
        voice.hello = null
        if (processes.get(key) === voice) processes.delete(key)
        voice.unwatch?.()
        log.log(`[nativeVoice ${voice.pid}] Voice sidecar exited (${signal ?? `status ${code}`})`)
        voice.deliver({ pid: voice.pid, name: 'exit', body: { code, signal } })
        resolve()
      }
      // What the process wrote last (a fatal error, closed) is read before its exit is told:
      // `exit` can come before stdout is drained.
      child.on('exit', (code, signal) => {
        const stdout = child.stdout
        if (!stdout || stdout.destroyed || stdout.readableEnded) return gone(code, signal)
        const timer = setTimeout(() => gone(code, signal), STDOUT_DRAIN_MS)
        stdout.once('close', () => {
          clearTimeout(timer)
          gone(code, signal)
        })
      })
      child.on('error', (err) => {
        log.warn(`[nativeVoice ${voice.pid}] Voice sidecar failed: ${err.message}`)
        gone(null, null)
      })
    })
    child.stdout.setEncoding('utf8')
    child.stdout.on(
      'data',
      lineReader((line) => onLine(voice, line))
    )
    child.stderr.setEncoding('utf8')
    child.stderr.on(
      'data',
      lineReader((line) => {
        if (line.trim()) log.log(`[voice-host ${voice.pid}] ${line}`)
      })
    )
    // A write after the sidecar went away must not take the main process down.
    child.stdin.on('error', () => {})
    processes.set(key, voice)
    log.log(`[nativeVoice ${voice.pid}] Voice sidecar started for window ${key}`)
    return voice
  }

  // Asks the process to stop and closes its stdin; killed if it has not exited killAfterMs
  // later. Resolves once it is gone.
  function shutdown(voice) {
    voice.closing = true
    if (!voice.gone && voice.killTimer == null) {
      write(voice, { close: {} })
      voice.child.stdin.end()
      voice.killTimer = setTimeout(() => {
        if (voice.gone) return
        log.warn(`[nativeVoice ${voice.pid}] Voice sidecar did not exit, killing it`)
        voice.child.kill('SIGKILL')
      }, killAfterMs)
    }
    return voice.exited
  }

  async function greet(voice) {
    let timer = null
    const answer = new Promise((resolve, reject) => {
      voice.hello = { resolve, reject }
      timer = setTimeout(() => reject(new Error('voice sidecar hello timed out')), helloTimeoutMs)
    })
    try {
      if (!write(voice, { hello: { protocol: VOICE_PROTOCOL } })) {
        throw new Error('voice sidecar is gone')
      }
      const hello = await answer
      if (hello?.protocol !== VOICE_PROTOCOL) {
        throw new Error(`voice sidecar speaks protocol ${hello?.protocol}`)
      }
      const voiceLists = helloVoice(hello)
      if (!voiceLists) throw new Error('this sidecar has no voice')
      const video = helloVideo(hello)
      lastVoice = voiceLists
      lastVideo = video
      return {
        protocol: hello.protocol,
        engine: typeof hello.engine === 'string' ? hello.engine : null,
        voice: voiceLists,
        video
      }
    } finally {
      clearTimeout(timer)
      voice.hello = null
    }
  }

  // The window's voice process, once one that was already closing is gone.
  async function liveProcess(key) {
    let existing = processes.get(key)
    while (existing && !existing.gone && existing.closing) {
      await existing.exited
      existing = processes.get(key)
    }
    return existing && !existing.gone ? existing : null
  }

  // Starts the window's voice process and says hello. Resolves with { pid, hello: { protocol,
  // engine, voice, video } } (video: what the sidecar decodes, or null) once the sidecar said it carries voice; rejects otherwise (native voice
  // off, no binary, a process that would not start, a hello that is not protocol 1 or has no
  // voice, no hello in time, a voice process already open for the window), the process gone
  // before the rejection.
  //   key       the owner: the window's webContents id
  //   deliver   ({ pid, name, body }) => void: every message of the process, then its `exit`
  //             ({ code, signal })
  //   watch     (closeIt) => unwatch: calls closeIt when the window goes; unwatch once the
  //             process is gone
  async function start(key, { deliver, watch } = {}) {
    if (enabled() !== true) throw new Error('native voice is off')
    const path = binary()
    if (!path || !exists(path)) throw new Error(`no voice sidecar at ${path ?? '(none)'}`)
    // The owner is watched from here, the wait for a previous process included: a window that
    // goes, reloads or crashes meanwhile gets no process (a reloaded page would never learn its
    // pid).
    let ownerGone = false
    let voice = null
    const unwatch =
      watch?.(() => {
        ownerGone = true
        if (voice) void shutdown(voice)
      }) ?? null
    let open
    try {
      open = await liveProcess(key)
    } catch (err) {
      unwatch?.()
      throw err
    }
    if (ownerGone) {
      unwatch?.()
      throw new Error('the window went away')
    }
    // Looked at again with nothing awaited before the spawn, so two starts at once make one.
    const meanwhile = processes.get(key)
    if (open || (meanwhile && !meanwhile.gone)) {
      unwatch?.()
      throw new Error('a voice process is already open for this window')
    }
    voice = spawnVoice(key, path, deliver ?? (() => {}), unwatch)
    try {
      const hello = await greet(voice)
      return { pid: voice.pid, hello }
    } catch (err) {
      await shutdown(voice)
      throw new Error(err?.message ?? String(err))
    }
  }

  function processOf(key, pid) {
    const voice = processes.get(key)
    return voice && !voice.gone && !voice.closing && pid != null && voice.pid === pid ? voice : null
  }

  // Writes one request to the window's process `pid`. True once written; false for a process
  // that is not that window's, or gone or closing, a name that is not a voice request (nor a
  // test hook's, to a process started with them), or a body that is not an object.
  function request(key, pid, name, body) {
    const voice = processOf(key, pid)
    if (!voice) return false
    if (!VOICE_REQUESTS.has(name) && !(voice.testHooks && TEST_HOOK_REQUESTS.has(name))) {
      log.warn(`[nativeVoice ${voice.pid}] Refused a request the voice protocol does not have`)
      return false
    }
    if (body == null || typeof body !== 'object' || Array.isArray(body)) return false
    return write(voice, { [name]: body })
  }

  // Tells the window's process `pid` to connect to the window's frame channel `name` (this side's
  // own request: the renderer names the socket, it does not write the request). True once
  // written; false for a process that is not that window's, or gone or closing, or a name that
  // is not a frame channel's.
  function connectFrames(key, pid, name) {
    const voice = processOf(key, pid)
    if (!voice || typeof name !== 'string' || !FRAME_CHANNEL_NAME.test(name)) return false
    return write(voice, { frame_channel: { name } })
  }

  // Closes the window's process `pid`. Resolves once it is gone (at once for any other).
  function close(key, pid) {
    const voice = processes.get(key)
    if (!voice || voice.gone || voice.pid !== pid) return Promise.resolve()
    return shutdown(voice)
  }

  // Closes the window's process, whatever it is. Resolves once it is gone.
  function closeOwner(key) {
    const voice = processes.get(key)
    return voice && !voice.gone ? shutdown(voice) : Promise.resolve()
  }

  // Every process that has not exited.
  function live() {
    return [...processes.values()].filter((voice) => !voice.gone)
  }

  // Closes every process. Resolves once all are gone.
  function closeAll() {
    return Promise.all(live().map(shutdown)).then(() => {})
  }

  return {
    start,
    request,
    connectFrames,
    close,
    closeOwner,
    closeAll,
    live,
    lastVideo: () => cloneVideo(lastVideo),
    lastVoice: () =>
      lastVoice
        ? {
            opus: [...lastVoice.opus],
            noise_suppression: [...lastVoice.noise_suppression],
            echo_reference: [...lastVoice.echo_reference]
          }
        : null
  }
}
