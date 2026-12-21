import { contextBridge, ipcRenderer, sharedTexture } from 'electron'
import { electronAPI } from '@electron-toolkit/preload'
import { createRequire } from 'node:module'
import { showMinMaxButtons } from '../main/desktopSession'
import { createNativeVideoBridge } from './nativeVideo'

// Subscribes `handler` to main's messages on `channel`; returns the unsubscribe.
function listen(channel, handler) {
  ipcRenderer.on(channel, handler)
  return () => ipcRenderer.removeListener(channel, handler)
}

// MessagePorts can't cross the contextBridge, so the PCM port from main is
// relayed into the page world via window.postMessage (the page listens for
// 'audiocapture:port' messages - see renderer/src/lib/screenAudio.js).
ipcRenderer.on('audiocapture:port', (e) => {
  window.postMessage({ type: 'audiocapture:port' }, '*', e.ports)
})

// Screen-share codec preference from the environment (PREFER_SCREENSHARE_CODEC=
// H264|AV1|VP9|VP8). Normalized here so the renderer reads a clean value or null;
// invalid values are ignored (main logs a warning to the terminal). The share
// tries this codec first and steps down from it as from any other; the picker's
// Preferred Codec wins over it — see renderer/src/lib/soup/nativeCodec.js.
function preferredScreenshareCodec() {
  const raw = process.env.PREFER_SCREENSHARE_CODEC?.trim().toUpperCase()
  return raw === 'H264' || raw === 'AV1' || raw === 'VP9' || raw === 'VP8' ? raw : null
}

// Dev-only escape hatch: launch with PYLON_INSECURE=1 to reach a server over
// plain http/ws instead of https/wss (a self-hosted test box without TLS). The
// import.meta.env.DEV guard is a compile-time constant, so this whole path is
// stripped from packaged builds — production can never be coerced into an
// insecure connection. Consumed by apiBase/wsBase in
// renderer/src/lib/serverConfig.js.
const insecureConnections = import.meta.env.DEV && process.env.PYLON_INSECURE === '1'

// Dev-only: launch with PYLON_VOICE_ENDPOINT=ws://host:port to dial that voice
// node instead of the voice_endpoint the server sends with each ticket (for a
// local pylon-voice the backend doesn't advertise). Stripped from packaged
// builds like PYLON_INSECURE. Consumed by voiceSocketUrl in serverConfig.js.
const voiceEndpointOverride = import.meta.env.DEV
  ? process.env.PYLON_VOICE_ENDPOINT?.trim() || null
  : null

const isTestHarness = process.env.PYLON_TEST === '1'

// Whether main created this window with a transparent surface. Only Linux decides
// that at window creation (Windows applies its Acrylic material to a live window),
// so only Linux asks. Synchronous so the pre-paint appearance init in the renderer's
// main.jsx already knows. Consumed by applyAppearanceSettings in lib/uiSettings.js.
const windowTransparent =
  process.platform === 'linux' && ipcRenderer.sendSync('window-is-transparent') === true

// Desktop notifications, shown by main (main/osNotifications.js); whether an event
// pops up is the renderer's call (renderer/src/lib/osNotifications.js).
const notifications = {
  isSupported: () => ipcRenderer.invoke('notifications:supported'),
  // { key, title, body?, target?, force? } -> 'shown' | 'focused' | 'unsupported' |
  // 'invalid' | 'recorded'.
  show: (payload) => ipcRenderer.invoke('notifications:show', payload),
  close: (key) => ipcRenderer.send('notifications:close', key),
  // cb(target) when a popup is clicked; target is null when it only brings Pylon
  // forward. Returns the unsubscribe.
  onActivate: (cb) => listen('notifications:activate', (_e, target) => cb(target))
}
// With PYLON_TEST=1 main records popups instead of showing them (window.pylonTest.osNotify).
if (isTestHarness) {
  notifications.testRecorded = () => ipcRenderer.invoke('notifications:test-recorded')
  notifications.testAssumeUnfocused = (value) =>
    ipcRenderer.invoke('notifications:test-assume-unfocused', value === true)
}

// The unread count on the taskbar or dock icon and the flashing taskbar button, both
// main's (main/attention.js).
const attention = {
  // `image`: the count as a PNG data URL, which Windows needs; null elsewhere.
  setBadge: (count, image) => ipcRenderer.send('attention:badge', count, image),
  // Flashes until a Pylon window gains the focus or notifications.close(key).
  flash: (key) => ipcRenderer.send('attention:flash', key)
}
if (isTestHarness) attention.testState = () => ipcRenderer.invoke('attention:test-state')

const api = {
  platform: process.platform,
  // Read here rather than over IPC so the title bar knows on its first render
  // whether to show minimize + maximize, without a flash of the wrong buttons.
  showMinMaxButtons: showMinMaxButtons(process.env, process.platform),
  preferScreenshareCodec: preferredScreenshareCodec(),
  windowTransparent,
  insecureConnections,
  voiceEndpointOverride,
  // Installs window.pylonTest (renderer lib/testHooks.js) for the e2e harness.
  isTestHarness,
  notifications,
  attention,
  // The native media engine's sidecar (main/mediaEngine.js). Whether a screen share goes
  // through it (PYLON_NATIVE_SHARE, else the "Native screen share" setting) is main's call,
  // told in available()'s reply. onEvent hears
  // ice_state, connected, stats, error, capture_changed, preview, preview_frame,
  // encoder_failed, audio_error (the share's sound ended, its video goes on), closed and exit,
  // as { type, ...fields }.
  mediaEngine: {
    // { available, codecs, audioBackends, testAudio, source, pattern, settingShown, preview,
    // maxBitrateMbps }: codecs and audioBackends from the last sidecar's hello, null before the
    // first (audioBackends empty for a sidecar that captures no sound); testAudio 'tone' when
    // native shares send the sidecar's test tone instead of the picker's sound (the e2e
    // harness's PYLON_NATIVE_SHARE_AUDIO), else null; source the configured kind
    // ('screen', 'file', 'pattern' or null), pattern its { width, height, fps } for
    // 'pattern'; settingShown whether the setting's row belongs in Advanced settings; preview,
    // in development, PYLON_NATIVE_PREVIEW's { fps, max_width, max_height } or null;
    // maxBitrateMbps the "Native share bitrate limit" setting as stored, or null.
    available: () => ipcRenderer.invoke('mediaengine:available'),
    // Starts a sidecar and asks it for the screen (on Wayland the portal, on
    // Windows the source main holds for this share), at most options.maxFps
    // frames a second. Resolves with capture_ready's fields and codecs, or
    // { cancelled: true } when the person said no in the portal.
    // cancelCapture(options.id) closes it while it is still pending.
    capture: (options) => ipcRenderer.invoke('mediaengine:capture', options),
    cancelCapture: (id) => ipcRenderer.invoke('mediaengine:cancel-capture', id),
    // Resolves with `opened`'s fields, its pid and the codec it opened with. With params.audio,
    // `opened` has audio_rtp_parameters or audio_error, or neither when that sidecar captures
    // no sound.
    open: (params) => ipcRenderer.invoke('mediaengine:open', params),
    // These name the sidecar (open's or capture's pid). Main ignores them for any other.
    // setCodec resolves with codec_set's { codec, rtp_parameters }, rejects when refused.
    setCodec: (pid, codec) => ipcRenderer.invoke('mediaengine:set-codec', pid, codec),
    start: (pid) => ipcRenderer.invoke('mediaengine:start', pid),
    setKey: (pid, key) => ipcRenderer.invoke('mediaengine:set-key', pid, key),
    close: (pid) => ipcRenderer.invoke('mediaengine:close', pid),
    // Asks that sidecar for the sharer's preview: { fps, max_width, max_height, mode } as in
    // its protocol (fps 0 stops). Resolves false when refused. The pictures come as `preview`
    // events: { width, height, jpeg (base64) }; with mode 'stream' the encoded share comes as
    // `preview_frame` events: { codec, key, t_ms, data (base64) }.
    preview: (pid, request) => ipcRenderer.invoke('mediaengine:preview', pid, request),
    onEvent: (cb) => listen('mediaengine:event', (_e, event) => cb(event))
  },
  // The native media engine's voice process, one per window (main/voiceHost.js), driven by
  // renderer/src/lib/soup/nativeVoice.js, which documents its use. Whether native voice is on
  // (PYLON_NATIVE_VOICE, else the "Native voice" setting) is main's call. Requests carry keys
  // and are never logged.
  nativeVoice: {
    // { enabled, available, settingShown, setting, override, voice, video }: whether native
    // voice is on, and a sidecar is there to try; whether the setting's row belongs in the
    // settings; the setting as stored (true only when on); PYLON_NATIVE_VOICE as given ('on',
    // 'off', 'invalid' or null); hello.voice of the last voice sidecar ({ opus,
    // noise_suppression, echo_reference }) or null before the first; what is known of its
    // pictures ({ said, decode, surfaces, frameBridge, hardwareAcceleration }: whether its hello
    // had video, the decoders and surfaces it named, whether the frame bridge is there, whether
    // the app's hardware acceleration is on).
    status: () => ipcRenderer.invoke('nativevoice:status'),
    // Starts this window's voice process and says hello: resolves with { pid, hello: {
    // protocol, engine, voice } }, rejects (the process gone) when native voice is off, there
    // is no sidecar, or it does not carry voice.
    start: () => ipcRenderer.invoke('nativevoice:start'),
    // Writes { [name]: body } to the process `pid`, in the order of the calls. Resolves true
    // once written, false when not (another or a gone process, a name the protocol lacks).
    request: (pid, name, body) => ipcRenderer.invoke('nativevoice:request', pid, name, body),
    // close, then a kill after 2 s; resolves once the process is gone.
    close: (pid) => ipcRenderer.invoke('nativevoice:close', pid),
    // cb({ pid, name, body }) for every message of this window's voice processes, and
    // { pid, name: 'exit', body: { code, signal } } once one is gone. Returns the unsubscribe.
    onEvent: (cb) => listen('nativevoice:event', (_e, event) => cb(event))
  },
  // The frame channel of this window's voice process (nativeVideo.js here): its pictures,
  // imported in this renderer process, as VideoFrames. open(pid, onPicture, onClosed,
  // onSinkFailed) resolves once the process connected; onPicture(frame, { sink, frame, width,
  // height, timestamp_us, test? }) for each picture, a VideoFrame the page must close (writing it to a
  // MediaStreamTrackGenerator does); onClosed(reason) once the channel ends; onSinkFailed(sink,
  // reason, windowReason) once per sink whose pictures cannot be shown, windowReason when that
  // says the window cannot show native pictures at all. close() ends it; stats() counts what
  // came and what the window still holds.
  nativeVideo: (() => {
    const bridge = createNativeVideoBridge({
      invoke: (channel, ...args) => ipcRenderer.invoke(channel, ...args),
      sharedTexture,
      load: (path) => createRequire(import.meta.url)(path)
    })
    // A preload's Node hears 'exit' as the window's context is released (a reload, the window
    // closing), before Node and the frame bridge's native side are torn down.
    process.once('exit', () => bridge.contextGone())
    return {
      open: (pid, onPicture, onClosed, onSinkFailed) =>
        bridge.open(pid, onPicture, onClosed, onSinkFailed),
      close: () => bridge.close(),
      stats: () => bridge.stats()
    }
  })(),
  screenAudio: {
    getCapabilities: () => ipcRenderer.invoke('audiocapture:get-capabilities'),
    listApps: () => ipcRenderer.invoke('audiocapture:list-apps'),
    start: (options) => ipcRenderer.invoke('audiocapture:start', options),
    stop: () => ipcRenderer.invoke('audiocapture:stop'),
    onError: (cb) => listen('audiocapture:error', (_e, payload) => cb(payload))
  },
  // The session lives in main (src/main/session.js); see renderer/src/lib/auth.js.
  session: {
    set: (payload) => ipcRenderer.invoke('session:set', payload),
    clear: () => ipcRenderer.invoke('session:clear'),
    getToken: (opts) => ipcRenderer.invoke('session:get-token', opts),
    refresh: () => ipcRenderer.invoke('session:refresh'),
    onExpired: (cb) => listen('session:expired', () => cb()),
    onUpdateRequired: (cb) => listen('session:update-required', () => cb())
  },
  // pylon://join links the OS opened Pylon with. Both take the one pending link, so a link is
  // handled once: getPending() on mount, onJoin(cb) for links that arrive later.
  deepLink: {
    getPending: () => ipcRenderer.invoke('deep-link:take'),
    onJoin: (cb) =>
      listen('deep-link:join', () =>
        ipcRenderer.invoke('deep-link:take').then((url) => {
          if (url) cb(url)
        })
      )
  },
  diagnostics: {
    isAvailable: () => ipcRenderer.invoke('diagnostics:is-available'),
    exportLogs: () => ipcRenderer.invoke('diagnostics:export'),
    log: (level, message) => ipcRenderer.send('diagnostics:log', level, message)
  }
}

if (process.contextIsolated) {
  try {
    contextBridge.exposeInMainWorld('electron', electronAPI)
    contextBridge.exposeInMainWorld('api', api)
  } catch (error) {
    console.error(error)
    ipcRenderer.send('diagnostics:log', 'error', `[preload] Context bridge setup failed: ${error}`)
  }
} else {
  window.electron = electronAPI
  window.api = api
}
