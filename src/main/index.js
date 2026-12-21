import {
  app,
  shell,
  BrowserWindow,
  ipcMain,
  session,
  desktopCapturer,
  safeStorage,
  dialog,
  screen,
  powerMonitor,
  powerSaveBlocker,
  Menu,
  Notification,
  nativeImage
} from 'electron'
import { basename, join } from 'path'
import { createRequire } from 'node:module'
import { readFileSync, writeFileSync } from 'fs'
import { electronApp, optimizer, is } from '@electron-toolkit/utils'
import iconPng from '../../resources/icon.png?asset'
import iconIco from '../../build/icon.ico?asset'
import { setupGlobalKeybinds, stopGlobalKeybinds } from './keybinds'
import { matchScreenSource } from './screenSourceMatch'
import { appRoot, pickFollowTarget } from './windowFollow'
import { setupAudioCapture, stopAudioCaptureHost } from './audioCapture'
import { setupMediaEngine, setupNativeVoice } from './mediaEngine'
import { captureTarget } from './captureTarget'
import { carryOverNativeMedia, nativeMediaOn } from './nativeMediaSetting'
import { setupUpdater } from './updater'
import { setupTray, setTrayUnread, setTrayVoiceState, destroyTray } from './tray'
import { createAttention } from './attention'
import { createOsNotifier } from './osNotifications'
import {
  authorizationFor,
  clearSession,
  getFreshToken,
  onExpired,
  onUpdateRequired,
  refresh,
  setSession
} from './session'
import {
  attachWindowDiagnostics,
  installProductionDiagnostics,
  registerDiagnosticsIpc
} from './diagnostics'
import { isWayland } from './platform'

// Windows taskbar/window uses the .ico; other platforms keep the png.
const icon = process.platform === 'win32' ? iconIco : iconPng

// `electron-vite dev` runs beside the installed app: its own userData keeps the
// settings, session, and single-instance lock apart. PYLON_PROFILE=<name> gives a
// further dev copy its own userData (`-dev-<name>`), so two dev clients run at once.
if (process.env['ELECTRON_RENDERER_URL']) {
  const profile = process.env.PYLON_PROFILE?.trim()
  if (profile && !/^[A-Za-z0-9_-]+$/.test(profile)) {
    throw new Error(`PYLON_PROFILE="${profile}" may only contain letters, digits, - and _`)
  }
  app.setPath('userData', `${app.getPath('userData')}-dev${profile ? `-${profile}` : ''}`)
}

// Install before startup settings are read so early persistence/configuration
// failures are retained in packaged builds.
installProductionDiagnostics()

const APP_ID = 'app.pylon.client'

// Main window reference, shared with the tray so it can reach the window.
let mainWindow = null

// pylon://join invite links. One app instance handles them: a second launch (the OS opening a
// link while Pylon runs) hands its argv to this one and quits. Each userData dir has its own lock,
// so the e2e harness's per-client config dirs still run side by side.
const singleInstance = app.requestSingleInstanceLock()
if (!singleInstance) app.quit()

// The latest link not yet taken by the renderer. Read on mount, so a cold-start link waits here.
let pendingDeepLink = null
const deepLinkIn = (argv) => argv.find((arg) => arg.startsWith('pylon://')) ?? null

function sendToMainWindow(channel, ...args) {
  if (mainWindow && !mainWindow.isDestroyed()) mainWindow.webContents.send(channel, ...args)
}

function sendToAllWindows(channel, ...args) {
  for (const win of BrowserWindow.getAllWindows()) win.webContents.send(channel, ...args)
}

function receiveDeepLink(url) {
  if (!url) return
  pendingDeepLink = url
  sendToMainWindow('deep-link:join')
}

function focusMainWindow() {
  if (!mainWindow || mainWindow.isDestroyed()) return
  if (mainWindow.isMinimized()) mainWindow.restore()
  mainWindow.show()
  mainWindow.focus()
}

app.on('second-instance', (_, argv) => {
  receiveDeepLink(deepLinkIn(argv))
  focusMainWindow()
})

// macOS delivers links as an event, also for the launch that a link started.
app.on('open-url', (event, url) => {
  event.preventDefault()
  receiveDeepLink(url)
  focusMainWindow()
})

receiveDeepLink(deepLinkIn(process.argv))

// Portals need a stable XDG application ID. In development there is no
// installed .desktop file for Electron to infer it from, so set the name before
// ready; packaged Linux builds use the matching desktopName metadata below.
if (process.platform === 'linux') {
  app.setDesktopName(APP_ID)
}

// On Linux, safeStorage requires a running secret service (GNOME Keyring / KWallet).
// If neither is available, isEncryptionAvailable() returns false and the server list
// silently doesn't persist. The 'basic' backend uses Chromium's built-in key store
// so encryption is always available as a fallback.
if (process.platform === 'linux') {
  app.commandLine.appendSwitch('password-store', 'basic')
}

// User-controllable app settings that the main process must apply at startup
// (before app 'ready'), so they can't live in renderer localStorage. Plain
// JSON, unencrypted — nothing sensitive here. Read synchronously at module load
// because disableHardwareAcceleration() and enable-features must be set pre-ready.
// getPath('userData') is available before ready. Written via the set-app-settings
// IPC below; changes take effect on the next launch.
function appSettingsFilePath() {
  return join(app.getPath('userData'), 'app-settings.json')
}

const DEFAULT_APP_SETTINGS = {
  hardwareAcceleration: true,
  // Windows only — see the window-bounds section below.
  retainWindowBounds: true,
  // Windows/Linux only — see the idle-inhibitor section below. Off by default:
  // holding the system awake is the user's call, not ours.
  preventSleep: false,
  // Silent update check on launch; the popup lets the user opt out ("don't show
  // me again"), which flips this off.
  checkUpdatesOnLaunch: true
  // nativeMedia (absent means off): the one switch for all native media: a call's voice and
  // the settings' microphone (main/voiceHost.js), received video, share sound, and screen
  // shares through the native media engine where it can run (main/mediaEngine.js). It only
  // says to try native: each part still checks the platform and what the sidecar says, and
  // PYLON_NATIVE_VOICE and PYLON_NATIVE_SHARE win over it for their own part
  // (main/nativeVoiceSetting.js, main/nativeShareSource.js). Read at each share and at each
  // start of a voice process, not only at startup.
  // nativeShareMaxBitrateMbps (absent means the default): the most a native share may send,
  // in Mbps, one of the slider's stops. Passed on as stored; the stops and the default live
  // in the renderer's lib/nativeShareBitrate.js. Read at each share.
  // transparentWindow (absent means off, Linux only): the renderer's Background
  // Transparency setting, kept here because the main window's surface can only be made
  // transparent when the window is created. See the window-transparency section below.
}

function readAppSettings() {
  try {
    return {
      ...DEFAULT_APP_SETTINGS,
      ...JSON.parse(readFileSync(appSettingsFilePath(), 'utf-8'))
    }
  } catch (err) {
    if (err?.code !== 'ENOENT') {
      console.warn('[settings] Failed to read app settings; using defaults:', err)
    }
    return { ...DEFAULT_APP_SETTINGS }
  }
}

function writeAppSettings(changes) {
  try {
    writeFileSync(appSettingsFilePath(), JSON.stringify({ ...readAppSettings(), ...changes }))
  } catch (err) {
    console.error('Failed to persist app settings:', err)
  }
}

// The two older native switches (nativeVoice, nativeScreenShare) become nativeMedia once,
// before anything reads the settings.
function carryOverNativeSettings() {
  try {
    const carried = carryOverNativeMedia(JSON.parse(readFileSync(appSettingsFilePath(), 'utf-8')))
    if (carried) writeFileSync(appSettingsFilePath(), JSON.stringify(carried))
  } catch (err) {
    if (err?.code !== 'ENOENT') {
      console.warn('[settings] Failed to carry the native media setting over:', err)
    }
  }
}
carryOverNativeSettings()

const appSettings = readAppSettings()

// ─── Idle inhibitor (Windows/Linux) ──────────────────────────────────
// Optional "keep the system awake" switch. Chromium's power-save blocker maps
// to SetThreadExecutionState on Windows and the freedesktop inhibit portal on
// Linux, so one call covers both; macOS is excluded because the UI doesn't
// offer the toggle there. 'prevent-app-suspension' stops the machine from
// suspending while still letting the display blank on its own schedule.
// Applied immediately on toggle and re-applied at startup — no relaunch.
const IDLE_INHIBITOR_SUPPORTED = process.platform === 'win32' || process.platform === 'linux'
let idleInhibitorId = null

function applyIdleInhibitor(enabled) {
  if (!IDLE_INHIBITOR_SUPPORTED) return
  try {
    if (enabled) {
      if (idleInhibitorId != null && powerSaveBlocker.isStarted(idleInhibitorId)) return
      idleInhibitorId = powerSaveBlocker.start('prevent-app-suspension')
    } else if (idleInhibitorId != null) {
      if (powerSaveBlocker.isStarted(idleInhibitorId)) powerSaveBlocker.stop(idleInhibitorId)
      idleInhibitorId = null
    }
  } catch (err) {
    console.error('Failed to apply idle inhibitor:', err)
  }
}

// Master hardware-acceleration switch (Advanced settings). Off disables all
// Chromium GPU acceleration — the standard escape hatch for broken driver stacks
// (black frames, GPU-process crashes). Must be called before app 'ready'.
if (appSettings.hardwareAcceleration === false) {
  app.disableHardwareAcceleration()
}

// Chromium feature flags are accumulated here because appendSwitch OVERWRITES
// a previously-set 'enable-features' value - every feature must go through a
// single comma-joined switch.
const enableFeatures = []

// On Wayland, window/screen enumeration and capture must go through
// xdg-desktop-portal + PipeWire; without this flag getDisplayMedia can only
// see X11/XWayland surfaces. The portal presents its own picker dialog when
// capture starts (see the display-media handler below).
if (isWayland) {
  enableFeatures.push('WebRTCPipeWireCapturer', 'GlobalShortcutsPortal')
}

if (
  process.platform === 'linux' &&
  !process.env.VOIP_NO_HW_ENCODE &&
  appSettings.hardwareAcceleration !== false
) {
  enableFeatures.push(
    'VaapiVideoDecoder',
    'AcceleratedVideoDecodeLinuxGL',
    'AcceleratedVideoEncoder'
  )
  app.commandLine.appendSwitch('ignore-gpu-blocklist')
}

// Windows hardware video ENCODE — on by default. All three feature names
// verified against this electron.exe:
//   - WebRtcAV1HWEncode: the WebRTC-layer gate. Without it the peer
//     connection's encoder factory never offers hardware AV1, no matter what
//     the GPU supports — Chrome flips it via Finch field trials, which
//     Electron never receives, so its compiled-off default applies. This (not
//     missing GPU support) was why AV1 encoded as libaom on an RTX 40-series.
//   - D3D12VideoEncodeAccelerator + D3D12VideoEncodeAcceleratorL1T3: the D3D12
//     encode path the AV1 delegate lives on, and its temporal-layer support.
// Verified end-to-end on an RTX 4070 SUPER: AV1 at 1080p via
// D3D12VideoEncodeAccelerator at ~8ms/frame. GPUs without AV1 encode still
// come up libaom and are caught by the runtime probe in soup/screenShare.js
// (startEncoderStatsLog → maybeDowngradeScreenCodec), which switches the share
// to H.264 — hardware via MediaFoundation, which needs no flags at all — and
// persists that choice. Kill switches for bad driver stacks: VOIP_NO_HW_ENCODE=1
// or the Advanced settings hardware-acceleration toggle.
if (
  process.platform === 'win32' &&
  !process.env.VOIP_NO_HW_ENCODE &&
  appSettings.hardwareAcceleration !== false
) {
  enableFeatures.push(
    'D3D12VideoEncodeAccelerator',
    'D3D12VideoEncodeAcceleratorL1T3',
    'WebRtcAV1HWEncode'
  )
}

// Windows capture note: modern Chromium may already default to Windows
// Graphics Capture (WGC) for window shares. Before adding any WGC feature
// flags here, verify the exact feature names against a Windows Electron
// binary (`strings electron.exe | findstr /i wgc`) and test occluded-window
// capture - names cannot be verified from a Linux checkout and must not be
// guessed.

if (enableFeatures.length > 0) {
  app.commandLine.appendSwitch('enable-features', enableFeatures.join(','))
}

// PREFER_SCREENSHARE_CODEC=H264|AV1|VP9|VP8 is the codec screen shares try first
// (consumed in the renderer via preload's preferScreenshareCodec — see
// renderer/src/lib/soup/nativeCodec.js). Only warn here; the value is
// normalized and applied in the renderer.
{
  const preferCodec = process.env.PREFER_SCREENSHARE_CODEC?.trim().toUpperCase()
  if (preferCodec && !['H264', 'AV1', 'VP9', 'VP8'].includes(preferCodec)) {
    console.warn(
      `[main] Ignoring invalid PREFER_SCREENSHARE_CODEC="${process.env.PREFER_SCREENSHARE_CODEC}" ` +
        '(expected H264, AV1, VP9, or VP8)'
    )
  }
}

// ─── Saved servers persistence ────────────────────────────────────
// The user's saved server list (nickname / host / username / password) lives in
// memory and is persisted to disk encrypted via the OS keychain, since it holds
// credentials. Falls back to in-memory-only when encryption isn't available.
let servers = []

function serversFilePath() {
  return join(app.getPath('userData'), 'servers.json')
}

function readServersFile() {
  try {
    const raw = readFileSync(serversFilePath(), 'utf-8')
    const { data, plain } = JSON.parse(raw)
    if (data && safeStorage.isEncryptionAvailable()) {
      return JSON.parse(safeStorage.decryptString(Buffer.from(data, 'base64')))
    }
    if (plain) return JSON.parse(plain)
  } catch (err) {
    if (err?.code !== 'ENOENT') {
      console.warn('[servers] Failed to restore saved server list:', err)
    }
  }
  return []
}

function persistServers() {
  try {
    if (safeStorage.isEncryptionAvailable()) {
      const data = safeStorage.encryptString(JSON.stringify(servers)).toString('base64')
      writeFileSync(serversFilePath(), JSON.stringify({ data }))
    } else {
      writeFileSync(serversFilePath(), JSON.stringify({ plain: JSON.stringify(servers) }))
    }
  } catch (err) {
    console.error('Failed to persist servers:', err)
  }
}

// Smallest the window may get, as content-area sizes (see `useContentSize`
// below). This is a usability floor, not a clipping one: nothing actually breaks
// until roughly 385x232 (the sidebar's 180px minimum plus the layout padding and
// its fixed-height chrome), but the chat area and video grid are unusable long
// before that, so the window stops well above it.
const MIN_CONTENT_WIDTH = 800
const MIN_CONTENT_HEIGHT = 500

// ─── Window size/position persistence (Windows only) ──────────────
// "Retain window size and position" replays the main window's last geometry on
// the next launch. Bounds are written to app-settings.json as the user moves and
// resizes (debounced) and flushed on close. Windows-only because that's where
// the setting is offered; Linux window managers and macOS already restore
// geometry themselves, and on Wayland a client can't position its own window.
const RETAIN_BOUNDS_SUPPORTED = process.platform === 'win32'

function retainBoundsEnabled() {
  return RETAIN_BOUNDS_SUPPORTED && readAppSettings().retainWindowBounds !== false
}

// A window restored onto a monitor that has since been unplugged (or one whose
// resolution shrank) would open off-screen with no way to drag it back. Only
// reuse saved bounds when a grabbable chunk of the window still lands inside
// some display's work area.
function boundsAreOnScreen(bounds) {
  return screen.getAllDisplays().some(({ workArea }) => {
    const overlapX =
      Math.min(bounds.x + bounds.width, workArea.x + workArea.width) -
      Math.max(bounds.x, workArea.x)
    const overlapY =
      Math.min(bounds.y + bounds.height, workArea.y + workArea.height) -
      Math.max(bounds.y, workArea.y)
    return overlapX >= 200 && overlapY >= 80
  })
}

function restorableWindowBounds() {
  if (!retainBoundsEnabled()) return null
  const saved = readAppSettings().windowBounds
  if (!saved) return null
  const { x, y, width, height } = saved
  if (![x, y, width, height].every((n) => Number.isFinite(n))) return null

  const bounds = {
    x: Math.round(x),
    y: Math.round(y),
    width: Math.max(MIN_CONTENT_WIDTH, Math.round(width)),
    height: Math.max(MIN_CONTENT_HEIGHT, Math.round(height))
  }
  if (!boundsAreOnScreen(bounds)) return null
  return { ...bounds, maximized: saved.maximized === true }
}

// Persist geometry for `win`. Uses getNormalBounds() so a window closed while
// maximized still records the size it would restore to, with the maximized
// state carried separately. The window is frameless, so its window bounds and
// content bounds coincide and feed straight back into the useContentSize
// constructor options.
function trackWindowBounds(win) {
  if (!RETAIN_BOUNDS_SUPPORTED) return

  let saveTimer = null
  const persist = () => {
    saveTimer = null
    // Minimized windows report placeholder geometry on Windows; keep the last
    // good values instead.
    if (win.isDestroyed() || win.isMinimized()) return
    if (!retainBoundsEnabled()) return
    const { x, y, width, height } = win.getNormalBounds()
    writeAppSettings({ windowBounds: { x, y, width, height, maximized: win.isMaximized() } })
  }
  const queuePersist = () => {
    if (saveTimer) clearTimeout(saveTimer)
    saveTimer = setTimeout(persist, 400)
  }

  win.on('resize', queuePersist)
  win.on('move', queuePersist)
  win.on('maximize', queuePersist)
  win.on('unmaximize', queuePersist)
  // 'close' still has a live window, so flush synchronously — otherwise the
  // final drag or resize dies with the pending debounce.
  win.on('close', () => {
    if (saveTimer) clearTimeout(saveTimer)
    persist()
  })
}

// Shared wiring for every frameless window that renders the custom title bar
// (main window + the video popout).
function wireFramelessChrome(win) {
  // Let the title bar swap its maximize/restore icon when the window's
  // maximized state changes by any means (button, double-click, OS snap).
  const sendMaxState = () => win.webContents.send('window-maximized-change', win.isMaximized())
  win.on('maximize', sendMaxState)
  win.on('unmaximize', sendMaxState)

  // On a frameless window Windows raises its native system menu when the drag
  // region is right-clicked, but it renders detached/unresponsive ("frozen").
  // We already expose min/max/close in the title bar, so just suppress it. The
  // event fires on the BrowserWindow (per Electron's docs); bind webContents too
  // to cover both dispatch paths.
  const suppressSystemMenu = (e) => e.preventDefault()
  win.on('system-context-menu', suppressSystemMenu)
  win.webContents.on('system-context-menu', suppressSystemMenu)
}

const YOUTUBE_HOSTS = new Set(['www.youtube.com', 'www.youtube-nocookie.com'])

function isYouTubeRequest(url) {
  try {
    const target = new URL(url)
    return target.protocol === 'https:' && YOUTUBE_HOSTS.has(target.host)
  } catch {
    return false
  }
}

// ─── Window transparency (Linux) ────────────────────────────────────
// Background Transparency fades the page's surfaces toward transparent. On Linux
// the desktop shows through them only if the window's own surface is transparent,
// and Electron can set that only when the window is created. So main keeps a copy
// of the renderer's setting (written from set-window-vibrancy below) and reads it
// here, and a change applies on the next launch. While the setting is off the
// window stays opaque, which lets the compositor skip drawing whatever is behind
// it. Windows needs none of this: its Acrylic material goes on a live window.
let transparentWindowSetting =
  process.platform === 'linux' && appSettings.transparentWindow === true
// Windows created with a transparent surface. The renderer asks (window-is-transparent)
// and fades its surfaces only when the desktop can actually show through.
const transparentWindows = new WeakSet()

// For the main window and the video popout alike.
function appWebPreferences() {
  return {
    preload: join(__dirname, '../preload/index.js'),
    sandbox: false,
    // Live calls run 25Hz timer loops (volume gate, speaking detection) that
    // Chromium would throttle to ~1Hz while a window is hidden or minimized.
    backgroundThrottling: false
  }
}

function createWindow() {
  // A hidden BrowserWindow normally gets revealed after Chromium's first paint.
  // With GPU acceleration disabled on Linux (notably native Wayland), that first
  // hidden paint may never arrive, so `ready-to-show` never fires and the app
  // keeps running without mapping a window. Show this specific software-rendered
  // case immediately; backgroundColor prevents a white flash while React loads.
  const showImmediately = process.platform === 'linux' && appSettings.hardwareAcceleration === false

  // Last session's geometry, or null when the setting is off, nothing was saved,
  // or the saved position no longer lands on a connected display.
  const restored = restorableWindowBounds()

  const transparent = transparentWindowSetting

  mainWindow = new BrowserWindow({
    width: restored?.width ?? 1000,
    height: restored?.height ?? 700,
    ...(restored ? { x: restored.x, y: restored.y } : {}),
    // Treat width/height/min* as the web content area (excludes the OS title
    // bar) so the minimums map directly onto the renderer layout below.
    useContentSize: true,
    minWidth: MIN_CONTENT_WIDTH,
    minHeight: MIN_CONTENT_HEIGHT,
    show: showImmediately,
    // A transparent window starts fully clear; any solid color here would be what
    // shows through the page's see-through surfaces instead of the desktop.
    transparent,
    backgroundColor: transparent ? '#00000000' : '#1e1e1e',
    // Frameless: the renderer draws its own Discord-style title bar (see
    // TitleBar.jsx). Window controls are driven via the window-* IPC below.
    frame: false,
    // Windows + Linux read the taskbar/window icon from here in dev; macOS uses the dock.
    ...(process.platform !== 'darwin' ? { icon } : {}),
    webPreferences: appWebPreferences()
  })
  if (transparent) transparentWindows.add(mainWindow)

  attachWindowDiagnostics(mainWindow)
  mainWindow.webContents.on('did-create-window', (childWindow) => {
    attachWindowDiagnostics(childWindow)
    // Child windows are frameless too and render the same custom title bar.
    wireFramelessChrome(childWindow)
  })

  // Maximize before the window is shown so it doesn't visibly snap open.
  if (restored?.maximized) mainWindow.maximize()

  trackWindowBounds(mainWindow)

  if (!showImmediately) {
    mainWindow.once('ready-to-show', () => {
      mainWindow.show()
    })
  }

  wireFramelessChrome(mainWindow)

  mainWindow.webContents.setWindowOpenHandler((details) => {
    // The video-grid popout is opened with window.open(url, 'video-popout', ...)
    // so it stays same-origin/same-process as its opener and can read the live
    // MediaStream objects off window.opener. Allow it as a real child window;
    // everything else is treated as an external link.
    if (details.frameName === 'video-popout') {
      return {
        action: 'allow',
        overrideBrowserWindowOptions: {
          width: 960,
          height: 600,
          minWidth: 360,
          minHeight: 240,
          title: 'Video Streams',
          autoHideMenuBar: true,
          // Frameless like the main window: Popout.jsx draws a controls-only
          // custom title bar (see TitleBar's controlsOnly prop).
          frame: false,
          backgroundColor: '#1e1e1e',
          webPreferences: appWebPreferences()
        }
      }
    }
    shell
      .openExternal(details.url)
      .catch((err) => console.error('[Main] Failed to open external URL:', err))
    return { action: 'deny' }
  })

  if (is.dev && process.env['ELECTRON_RENDERER_URL']) {
    mainWindow.loadURL(process.env['ELECTRON_RENDERER_URL'])
  } else {
    mainWindow.loadFile(join(__dirname, '../renderer/index.html'))
  }
}

// Electron's default application menu owns Ctrl+W (close window), which the
// renderer uses to close a tab. Rebuild the menu without the close role. The
// windows are frameless so the bar never shows; the Edit roles keep the
// clipboard shortcuts on macOS, and reload / DevTools in development come from
// optimizer.watchWindowShortcuts.
function setupAppMenu() {
  Menu.setApplicationMenu(
    Menu.buildFromTemplate([
      process.platform === 'darwin'
        ? { role: 'appMenu' }
        : { label: 'File', submenu: [{ role: 'quit' }] },
      { role: 'editMenu' },
      {
        label: 'View',
        submenu: [
          { role: 'resetZoom' },
          { role: 'zoomIn' },
          { role: 'zoomOut' },
          { type: 'separator' },
          { role: 'togglefullscreen' }
        ]
      },
      { label: 'Window', submenu: [{ role: 'minimize' }, { role: 'zoom' }] }
    ])
  )
}

app.whenReady().then(() => {
  // The second instance is already quitting. Make sure it never opens a window.
  if (!singleInstance) return
  electronApp.setAppUserModelId(APP_ID)
  setupAppMenu()
  // Development runs have no installed handler to register.
  if (app.isPackaged) app.setAsDefaultProtocolClient('pylon')

  // Renderer error forwarding + native diagnostics export dialog.
  registerDiagnosticsIpc()

  // Auto-update wiring (GitHub Releases). IPC + events for the General tab.
  setupUpdater()

  // F12 toggles DevTools in development; CommandOrControl+R is ignored in production.
  app.on('browser-window-created', (_, window) => {
    optimizer.watchWindowShortcuts(window)
  })

  // The source the renderer's picker selected for the next screen-share
  // request. Read by the display-media handler below when getDisplayMedia runs.
  let selectedScreenSourceId = null
  // Where the next share's audio comes from. Only 'system-legacy' uses
  // Chromium's whole-system loopback; every other mode gets audio from the
  // native audio-capture pipeline (or none), so the display stream is video-only.
  let selectedAudioMode = 'none'
  // Sources from the picker's last enumeration, so the display-media handler
  // doesn't have to re-enumerate every window just to find the chosen one.
  let cachedScreenSources = []

  // Return the list of capturable screens/windows (with thumbnails) so the
  // renderer can show its own source picker.
  ipcMain.handle('get-screen-sources', async () => {
    try {
      const sources = await desktopCapturer.getSources({
        types: ['screen', 'window'],
        thumbnailSize: { width: 320, height: 180 },
        fetchWindowIcons: true
      })
      cachedScreenSources = sources
      if (sources.length === 0) {
        console.warn('[Main] Screen-source enumeration returned no capturable sources')
      }
      return sources.map((source) => ({
        id: source.id,
        name: source.name,
        isScreen: source.id.startsWith('screen:'),
        thumbnail: source.thumbnail.toDataURL(),
        appIcon: source.appIcon && !source.appIcon.isEmpty() ? source.appIcon.toDataURL() : null
      }))
    } catch (err) {
      console.error('[Main] Failed to enumerate screen-share sources:', err)
      throw err
    }
  })

  // Atomically prepare the source + audio mode and acknowledge it before the
  // renderer calls getDisplayMedia. Two fire-and-forget IPC messages could race
  // the display-media request and reuse a previous share's source/audio mode.
  ipcMain.handle('prepare-screen-share', (_, options = {}) => {
    selectedScreenSourceId = typeof options.sourceId === 'string' ? options.sourceId : null
    selectedAudioMode = typeof options.audioMode === 'string' ? options.audioMode : 'none'
    startWindowFollow(selectedScreenSourceId)
    return true
  })

  // The renderer stops shares on its own, so it has to say so - otherwise the
  // follow poll below would keep enumerating windows for a share that ended.
  ipcMain.on('end-screen-share', () => stopWindowFollow())

  // ─── Window following ──────────────────────────────────────────
  // A game launched from its client draws into a brand new window and hides
  // the one being shared, so a share pinned to a single window handle just
  // freezes on the hidden client. Watch the capturable windows while a window
  // share runs and move the share onto the window that replaced it, then back
  // again when that window closes. The decision itself is in windowFollow.js.

  // How often the capturable windows are re-enumerated while a window share is
  // running. Only matters for the case where the shared window is hidden
  // rather than closed, since a closed window ends the track and asks us
  // directly through 'resolve-screen-source'.
  const WINDOW_FOLLOW_POLL_MS = 2000

  // { sourceId, root, knownIds, previous, timer } while a window share runs.
  let follow = null

  // The addon is built locally, so a checkout with no Rust toolchain has no
  // .node binary. Load it lazily and just leave following switched off, the
  // same way the audio host degrades.
  let followNative
  function loadFollowNative() {
    if (followNative !== undefined) return followNative
    try {
      followNative = createRequire(import.meta.url)('audio-capture')
    } catch (err) {
      console.warn(
        '[Main] Window following unavailable (audio-capture addon not built):',
        err?.message ?? err
      )
      followNative = null
    }
    return followNative
  }

  function stopWindowFollow() {
    if (follow?.timer) clearInterval(follow.timer)
    follow = null
  }

  function startWindowFollow(sourceId) {
    stopWindowFollow()
    // Screens don't get replaced by other screens, and Wayland shares have no
    // stable id to follow in the first place.
    if (!sourceId?.startsWith('window:') || isWayland) return
    const native = loadFollowNative()
    if (!native) return

    let root = null
    try {
      // Recorded now, while the launcher is still alive: some clients exit as
      // soon as their game starts, and the process tree goes with them.
      root = appRoot(native.windowPids([sourceId])[0], native.listProcesses())
    } catch (err) {
      console.warn('[Main] Could not resolve the shared window process:', err?.message ?? err)
      return
    }
    if (root == null) return

    follow = {
      sourceId,
      name: cachedScreenSources.find((source) => source.id === sourceId)?.name ?? null,
      root,
      knownIds: cachedScreenSources.map((source) => source.id),
      previous: [],
      timer: setInterval(() => {
        void runWindowFollow()
      }, WINDOW_FOLLOW_POLL_MS)
    }
  }

  // Runs the follow decision against a fresh enumeration and commits the move.
  // Returns the source the share should switch to, or null to stay put.
  async function resolveFollowTarget() {
    if (!follow) return null
    const native = loadFollowNative()
    if (!native) return null

    // No thumbnails: this runs on a timer and only the ids and names matter.
    const sources = await desktopCapturer.getSources({
      types: ['window'],
      thumbnailSize: { width: 0, height: 0 }
    })
    // The share may have ended while the enumeration was in flight.
    if (!follow) return null

    const ids = sources.map((source) => source.id)
    const pids = native.windowPids(ids)
    const target = pickFollowTarget({
      shared: { id: follow.sourceId, root: follow.root },
      candidates: sources.map((source, index) => ({
        id: source.id,
        name: source.name,
        pid: pids[index] ?? 0
      })),
      processes: native.listProcesses(),
      knownIds: follow.knownIds,
      previous: follow.previous
    })
    if (!target) return null

    // Going back drops the trail down to the window we returned to; going
    // forward remembers the window we left, so it can be returned to later.
    follow.previous =
      target.via === 'previous'
        ? follow.previous.slice(0, follow.previous.indexOf(target.id))
        : [...follow.previous, follow.sourceId]
    follow.sourceId = target.id
    follow.name = target.name
    follow.knownIds = ids
    cachedScreenSources = sources
    selectedScreenSourceId = target.id
    console.log(`[Main] Screen share following window "${target.name}" (${target.via})`)
    return target
  }

  async function runWindowFollow() {
    try {
      const target = await resolveFollowTarget()
      // The renderer re-acquires through the same path it uses when a capture
      // dies, which swaps the new track into the running producer.
      if (target) sendToMainWindow('screen-follow', { sourceId: target.id, name: target.name })
    } catch (err) {
      console.warn('[Main] Window follow poll failed:', err?.message ?? err)
    }
  }

  // Finds the source a dying screen share was using so the renderer can
  // re-request it and swap the fresh track into the existing producer.
  ipcMain.handle('resolve-screen-source', async (_, options = {}) => {
    const previousSourceId =
      typeof options.previousSourceId === 'string' ? options.previousSourceId : null
    // Wayland has no id based selection, so retrying would pop a picker
    // dialog with no user action behind it. Skip recovery there.
    if (!previousSourceId || isWayland) return { recoverable: false }

    try {
      // A poll may already have moved this share, in which case the renderer is
      // asking about the window it was on before that landed. Hand back where
      // the share actually is now rather than re-resolving a window we left on
      // purpose - name matching would find nothing and end the share.
      if (follow && follow.sourceId !== previousSourceId) {
        selectedAudioMode = 'none'
        return { recoverable: true, sourceId: follow.sourceId, name: follow.name }
      }

      // The shared window may have been replaced by another window of the same
      // application rather than simply lost - a game opening out of its client,
      // or that client coming back when the game exits. Asked here as well as
      // on the poll, so a window that closes outright is handled immediately
      // instead of waiting for the next tick.
      const followed = await resolveFollowTarget()
      if (followed) {
        // Only video is re-acquired, as below: the audio producer keeps running.
        selectedAudioMode = 'none'
        return { recoverable: true, sourceId: followed.id, name: followed.name }
      }

      const previousName =
        cachedScreenSources.find((source) => source.id === previousSourceId)?.name ??
        (typeof options.previousSourceName === 'string' ? options.previousSourceName : null)
      const sources = await desktopCapturer.getSources({
        types: [previousSourceId.startsWith('screen:') ? 'screen' : 'window']
      })
      const match = matchScreenSource(sources, { id: previousSourceId, name: previousName })
      if (!match) {
        console.warn('[Main] Could not re-resolve the shared source; ending the share', {
          previousSourceId,
          named: previousName != null
        })
        return { recoverable: false }
      }

      cachedScreenSources = sources
      selectedScreenSourceId = match.id
      // Keep following the window under its new id, or the next follow check
      // would compare against an id that no longer exists.
      if (follow) follow.sourceId = match.id
      // Only video is re-acquired here. The audio producer is left alone so
      // it doesn't get duplicated.
      selectedAudioMode = 'none'
      return { recoverable: true, sourceId: match.id, name: match.name }
    } catch (err) {
      console.error('[Main] Failed to re-resolve the shared screen source:', err)
      return { recoverable: false }
    }
  })

  // ─── Outgoing request headers ──────────────────────────────────────
  // A session allows one onBeforeSendHeaders listener (registering another
  // replaces it), so every header rewrite lives in this one.
  session.defaultSession.webRequest.onBeforeSendHeaders(
    { urls: ['http://*/*', 'https://*/*'] },
    (details, callback) => {
      const headers = details.requestHeaders
      // Packaged builds load the renderer from file://, which has a null origin,
      // so framed YouTube requests carry no Referer and the player refuses to
      // start ("error 153"). Dev serves the renderer over the vite dev server,
      // which is why it only breaks in releases — so send what dev sends when
      // the page can't supply a referrer of its own. YouTube rejects its own
      // domain here (error 152), it has to look like an ordinary embedding site.
      // ponytail: forged header; the real fix is serving the packaged renderer
      // over http://127.0.0.1 so prod has a genuine origin, do that if this
      // stops working.
      if (isYouTubeRequest(details.url) && !headers.Referer) {
        headers.Referer = 'http://localhost:5173/'
      }
      // The session credential, attached here rather than by callers so plain
      // <img>/<video> loads of private /files URLs authenticate too. Never waits
      // on a refresh: the proactive timer keeps the token fresh, and authFetch's
      // token_expired retry covers a request that races a rotation.
      const authorization = authorizationFor(details.url, headers)
      if (authorization) headers.Authorization = authorization
      callback({ requestHeaders: headers })
    }
  )

  // Enable screen capture via getDisplayMedia in renderer. Honors the source
  // chosen via the picker; on Wayland the enumeration below opens the OS
  // portal dialog, which does the picking itself.
  session.defaultSession.setDisplayMediaRequestHandler((request, callback) => {
    const audio = selectedAudioMode === 'system-legacy' ? 'loopback' : false

    const cached = cachedScreenSources.find((s) => s.id === selectedScreenSourceId)
    if (cached && !isWayland) {
      callback({ video: cached, audio })
      return
    }
    desktopCapturer
      .getSources({ types: ['screen', 'window'] })
      .then((sources) => {
        const chosen = sources.find((s) => s.id === selectedScreenSourceId) || sources[0]
        if (!chosen) {
          console.warn('[Main] Display-media request had no available source', {
            selectedSourcePresent: selectedScreenSourceId != null,
            wayland: isWayland
          })
          callback({})
          return
        }
        if (selectedScreenSourceId && chosen.id !== selectedScreenSourceId) {
          console.warn('[Main] Selected screen-share source disappeared; using first available')
        }
        callback({ video: chosen, audio })
      })
      .catch((err) => {
        console.error('[Main] display-media source enumeration failed:', err)
        callback({})
      })
  })

  // ─── Window transparency / vibrancy ───────────────────────────────
  // Sent by the renderer at startup and on every appearance change.
  // Windows 11+: the native Acrylic material, applied to the live window, draws
  // the blurred desktop behind the page. Linux has no equivalent: CSS
  // backdrop-filter blurs only the page's own pixels, never the desktop, and the
  // window surface can be made transparent only at creation. So on Linux the
  // setting is stored for the next launch (see transparentWindowSetting), and
  // any blur behind the window is the compositor's own.
  ipcMain.on('set-window-vibrancy', (e, enabled) => {
    const win = BrowserWindow.fromWebContents(e.sender)
    if (!win) return
    if (process.platform === 'win32') {
      try {
        win.setBackgroundMaterial(enabled ? 'acrylic' : 'none')
      } catch {
        // setBackgroundMaterial not available on older Windows builds
      }
    } else if (process.platform === 'linux' && (enabled === true) !== transparentWindowSetting) {
      transparentWindowSetting = enabled === true
      writeAppSettings({ transparentWindow: transparentWindowSetting })
    }
  })
  // Asked synchronously by the preload, so the first paint already knows whether
  // this window can show the desktop through its surfaces.
  ipcMain.on('window-is-transparent', (e) => {
    e.returnValue = transparentWindows.has(BrowserWindow.fromWebContents(e.sender))
  })

  // ─── Custom title bar window controls ─────────────────────────────
  // Resolved from the calling window's sender, so the same handlers work for
  // any frameless window that renders the custom title bar.
  ipcMain.on('window-minimize', (e) => BrowserWindow.fromWebContents(e.sender)?.minimize())
  ipcMain.on('window-maximize-toggle', (e) => {
    const win = BrowserWindow.fromWebContents(e.sender)
    if (!win) return
    if (win.isMaximized()) win.unmaximize()
    else win.maximize()
  })
  ipcMain.on('window-close', (e) => BrowserWindow.fromWebContents(e.sender)?.close())
  ipcMain.handle(
    'window-is-maximized',
    (e) => BrowserWindow.fromWebContents(e.sender)?.isMaximized() ?? false
  )

  // Live mic indicator for the system tray: renderer pushes 'idle' | 'talking' |
  // 'muted' | 'deafened' whenever it changes (see SideBar).
  ipcMain.on('tray:voice-state', (_, state) => setTrayVoiceState(state))

  servers = readServersFile()

  // ─── Advanced app settings (startup-applied, so main-process owned) ──
  // Read the current values (e.g. hardware-acceleration toggle) for the
  // Advanced settings UI, and persist changes. Changes apply on next launch.
  ipcMain.handle('get-app-settings', () => readAppSettings())
  ipcMain.on('set-app-settings', (_, changes) => writeAppSettings(changes))

  // OS-wide input inactivity (seconds), including activity outside Pylon.
  // Electron provides the native implementation on Windows, Linux and macOS.
  ipcMain.handle('get-system-idle-time', () => powerMonitor.getSystemIdleTime())

  // ─── Launch on startup (Windows only) ───────────────────────────────
  // Read back from the OS login-item registry rather than app-settings.json, so
  // the toggle still tells the truth after the user disables Pylon from
  // Windows' own Startup apps list. Unlike the settings above this applies
  // immediately — no relaunch needed.
  ipcMain.handle('get-launch-on-startup', () => {
    if (process.platform !== 'win32') return false
    try {
      return app.getLoginItemSettings().openAtLogin === true
    } catch (err) {
      console.error('Failed to read launch-on-startup setting:', err)
      return false
    }
  })
  ipcMain.on('set-launch-on-startup', (_, enabled) => {
    if (process.platform !== 'win32') return
    try {
      app.setLoginItemSettings({ openAtLogin: enabled === true })
    } catch (err) {
      console.error('Failed to persist launch-on-startup setting:', err)
    }
  })
  // ─── Idle inhibitor toggle ──────────────────────────────────────────
  // Persisted alongside the other app settings (read back through
  // get-app-settings), but applied to the running process right away.
  ipcMain.on('set-idle-inhibitor', (_, enabled) => {
    writeAppSettings({ preventSleep: enabled === true })
    applyIdleInhibitor(enabled === true)
  })

  // Restart the app so a startup-only setting (hardware acceleration) takes hold.
  ipcMain.on('relaunch-app', () => {
    app.relaunch()
    app.exit(0)
  })

  ipcMain.handle('get-servers', () => servers)

  // The renderer adds and removes servers and sends back the whole list.
  ipcMain.on('store-servers', (_, list) => {
    servers = Array.isArray(list) ? list : []
    persistServers()
  })

  // Download a remote file (e.g. a chat image attachment) to a user-chosen
  // location. Shows a native save dialog, then fetches the URL and writes it.
  ipcMain.handle('download-file', async (event, { url, filename }) => {
    const win = BrowserWindow.fromWebContents(event.sender)
    let target
    try {
      target = new URL(url)
    } catch (err) {
      console.warn('[download] Rejected invalid download URL:', err)
      return { ok: false, error: 'Invalid download URL' }
    }
    const defaultName = filename || basename(target.pathname) || 'download'
    try {
      const { canceled, filePath } = await dialog.showSaveDialog(win, { defaultPath: defaultName })
      if (canceled || !filePath) return { ok: false, canceled: true }
      // Node's fetch bypasses the webRequest hook, so attach the session here.
      const authorization = authorizationFor(url)
      const res = await fetch(
        url,
        authorization ? { headers: { Authorization: authorization } } : {}
      )
      if (!res.ok) throw new Error(`Server responded ${res.status}`)
      const buffer = Buffer.from(await res.arrayBuffer())
      writeFileSync(filePath, buffer)
      return { ok: true, filePath }
    } catch (err) {
      console.error('[download] File download failed:', {
        host: target.host,
        filename: defaultName,
        error: err
      })
      return { ok: false, error: err.message }
    }
  })

  // Save a PNG an activity made (the whiteboard's picture) to a user-chosen location. The bytes
  // and name are checked again here, since this writes to disk.
  const PNG_SIGNATURE = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]
  ipcMain.handle('save-png', async (event, { name, data } = {}) => {
    const isPng =
      data instanceof Uint8Array &&
      data.length <= 8 * 1024 * 1024 &&
      PNG_SIGNATURE.every((byte, i) => data[i] === byte)
    const plainName =
      typeof name === 'string' && /^[A-Za-z0-9][A-Za-z0-9 ._-]{0,95}\.png$/.test(name)
    if (!isPng || !plainName) return { ok: false, error: 'Not a PNG to save' }
    try {
      const { canceled, filePath } = await dialog.showSaveDialog(
        BrowserWindow.fromWebContents(event.sender),
        { defaultPath: name, filters: [{ name: 'PNG image', extensions: ['png'] }] }
      )
      if (canceled || !filePath) return { ok: false, canceled: true }
      writeFileSync(filePath, data)
      return { ok: true, filePath }
    } catch (err) {
      console.error('[save-png] Saving failed:', err)
      return { ok: false, error: err.message }
    }
  })

  // ─── Session (see session.js) ─────────────────────────────────────
  // The renderer hands over the login/register response and asks for refreshes;
  // only the events-WS identify ever gets a token back.
  //
  // A credential never outlives the UI that knows about it: the session is
  // cleared when the renderer that set it goes away — a main-frame navigation
  // to a new document (reload or navigating away; in-page and HMR updates don't
  // count), its render process dying, or its window closing. The renderer always
  // boots disconnected, so this is the same as it forgetting the pair. The
  // server-side session is left alone (no logout).
  let sessionOwner = null
  const watchedSessionOwners = new WeakSet()
  const clearSessionOwnedBy = (contents) => {
    if (sessionOwner !== contents) return
    sessionOwner = null
    clearSession()
  }
  const watchSessionOwner = (contents) => {
    if (watchedSessionOwners.has(contents)) return
    watchedSessionOwners.add(contents)
    contents.on('did-start-navigation', (details) => {
      if (details.isMainFrame && !details.isSameDocument) clearSessionOwnedBy(contents)
    })
    contents.on('render-process-gone', () => clearSessionOwnedBy(contents))
    BrowserWindow.fromWebContents(contents)?.once('closed', () => clearSessionOwnedBy(contents))
  }
  ipcMain.handle('deep-link:take', () => {
    const url = pendingDeepLink
    pendingDeepLink = null
    return url
  })

  ipcMain.handle('session:set', (event, payload) => {
    setSession(payload)
    sessionOwner = event.sender
    watchSessionOwner(event.sender)
  })
  ipcMain.handle('session:clear', () => {
    clearSession()
  })
  ipcMain.handle('session:get-token', (_, opts) => getFreshToken(opts ?? {}))
  ipcMain.handle('session:refresh', async () => {
    await refresh()
  })
  onExpired(() => sendToAllWindows('session:expired'))
  onUpdateRequired(() => sendToAllWindows('session:update-required'))

  ipcMain.on('theme-changed-ipc', (_, themeId) => sendToAllWindows('theme-changed-ipc', themeId))

  // ─── Desktop notifications (see osNotifications.js) ──────────────────
  // The renderer decides whether an event pops up; main holds it back while any
  // Pylon window has focus, and a click brings the main window forward and tells
  // its renderer what to open. With PYLON_TEST=1 popups are recorded, not shown,
  // so e2e clients never pop up on the real desktop.
  const notificationsTestMode = process.env.PYLON_TEST === '1'
  const anyWindowFocused = () =>
    BrowserWindow.getAllWindows().some((win) => !win.isDestroyed() && win.isFocused())
  const notifier = createOsNotifier({
    Notification,
    anyWindowFocused,
    onActivate: (target) => {
      focusMainWindow()
      sendToMainWindow('notifications:activate', target)
    },
    platform: process.platform,
    icon: iconPng,
    testMode: notificationsTestMode
  })
  ipcMain.handle('notifications:supported', () => notifier.supported())
  ipcMain.handle('notifications:show', (_, payload) => notifier.show(payload))

  // ─── Unread badge and taskbar flash (see attention.js) ───────────────
  const attention = createAttention({
    platform: process.platform,
    getWindow: () => mainWindow,
    anyWindowFocused,
    setBadgeCount: (count) => app.setBadgeCount(count),
    imageFrom: (dataUrl) => nativeImage.createFromDataURL(dataUrl),
    setTrayUnread,
    testMode: notificationsTestMode
  })
  ipcMain.on('attention:badge', (_, count, image) => attention.setBadge(count, image))
  ipcMain.on('attention:flash', (_, key) => attention.flash(key))
  app.on('browser-window-focus', () => attention.settleAll())

  // A popup and a flash raised for the same thing share its key and end together.
  ipcMain.on('notifications:close', (_, key) => {
    notifier.close(key)
    attention.settle(key)
  })
  if (notificationsTestMode) {
    ipcMain.handle('notifications:test-recorded', () => notifier.recorded())
    ipcMain.handle('attention:test-state', () => attention.testState())
    ipcMain.handle('notifications:test-assume-unfocused', (_, value) => {
      notifier.setAssumeUnfocused(value === true)
      attention.setAssumeUnfocused(value === true)
    })
  }

  createWindow()

  // Windows system-tray icon with the live mic indicator + Open/Mute/Deafen/Quit
  // menu. No-op on other platforms (see tray.js).
  setupTray({
    getWindow: () => mainWindow,
    quit: () => app.quit()
  })

  // Re-arm the keep-awake blocker if the user left it on last session.
  applyIdleInhibitor(readAppSettings().preventSleep === true)

  // OS-wide mute/deafen keybinds: passive hook on X11/Windows/macOS and the
  // compositor-managed GlobalShortcuts portal on Wayland (see keybinds.js).
  setupGlobalKeybinds()

  // Native per-app screenshare audio capture (audiocapture:* IPC).
  setupAudioCapture()

  // The native media engine's sidecar (mediaengine:* IPC), with PYLON_NATIVE_SHARE as the
  // override of the native media switch (nativeShareSource.js). The switch and the bitrate
  // limit are read at each share, so a change needs no relaunch. On Windows it captures the
  // source the picker chose, as this process holds it.
  setupMediaEngine({
    nativeShareEnabled: () => nativeMediaOn(readAppSettings()),
    nativeShareMaxBitrate: () => readAppSettings().nativeShareMaxBitrateMbps,
    captureTarget: () =>
      captureTarget({
        sourceId: selectedScreenSourceId,
        sources: cachedScreenSources,
        displays: screen.getAllDisplays().map((display) => ({
          id: display.id,
          bounds: screen.dipToScreenRect(null, display.bounds)
        }))
      })
  })

  // The native media engine's voice processes (nativevoice:* IPC), with PYLON_NATIVE_VOICE as
  // the override of the setting (nativeVoiceSetting.js), read at each start.
  setupNativeVoice({
    nativeVoiceEnabled: () => nativeMediaOn(readAppSettings())
  })

  app.on('activate', function () {
    // On macOS it's common to re-create a window in the app when the
    // dock icon is clicked and there are no other windows open.
    if (BrowserWindow.getAllWindows().length === 0) createWindow()
  })
})

// Quit when all windows are closed, except on macOS. There, it's common
// for applications and their menu bar to stay active until the user quits
// explicitly with Cmd + Q.
app.on('window-all-closed', () => {
  if (process.platform !== 'darwin') {
    app.quit()
  }
})

// Remove the tray icon on quit so it doesn't linger as a ghost until hovered.
app.on('will-quit', destroyTray)

// Tear down the global keyboard hook so the native listener thread doesn't
// linger past quit.
app.on('will-quit', stopGlobalKeybinds)

// Stop native capture threads and their utility process with the app.
app.on('will-quit', stopAudioCaptureHost)
