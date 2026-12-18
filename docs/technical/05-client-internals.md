# 5. Client Internals

The application around the protocols and the media: how the Electron processes
divide the work, what crosses the IPC boundary, how the renderer is organised,
how state and settings are owned and persisted, and how the desktop integration
and the activities sandbox are built.

---

## 5.1 Electron main process

[`src/main/`](../../src/main/) — 20 modules plus their self-checks. `index.js` is the wiring; almost
everything with a decision in it is a separate, Electron-free module with a
self-check beside it.

| Module | Responsibility |
| ------ | -------------- |
| [`index.js`](../../src/main/index.js) | Window creation and lifecycle, the IPC surface, encrypted bookmark storage, app settings, screen-source enumeration, `getDisplayMedia` servicing, window vibrancy, the outgoing-header hook, the single-instance lock, deep links |
| [`session.js`](../../src/main/session.js) | The rotating access/refresh pair, proactive refresh, serialised rotation, `authorizationFor()` |
| [`mediaEngine.js`](../../src/main/mediaEngine.js) + [`mediaEngineHost.js`](../../src/main/mediaEngineHost.js) | Sidecar supervision: spawn, JSON-line protocol, event relay to the owning window, binary discovery in packaged builds |
| [`engineWaiters.js`](../../src/main/engineWaiters.js), [`openRequest.js`](../../src/main/openRequest.js), [`previewRequest.js`](../../src/main/previewRequest.js), [`nativeShareSource.js`](../../src/main/nativeShareSource.js) | Pure request/answer policy for the sidecar — each with a `.test.mjs` |
| [`audioCapture.js`](../../src/main/audioCapture.js) + [`audioCaptureHost.js`](../../src/main/audioCaptureHost.js) | Native screen-share audio: capability probe, app list, start/stop, PCM `MessagePort` plumbing, out-of-process host |
| [`captureTarget.js`](../../src/main/captureTarget.js), [`screenSourceMatch.js`](../../src/main/screenSourceMatch.js), [`windowFollow.js`](../../src/main/windowFollow.js) | Which window/screen a share is actually on, and when a share should follow a replaced window |
| [`keybinds.js`](../../src/main/keybinds.js) | The passive OS key hook (`uiohook-napi`) and the Wayland portal path |
| [`tray.js`](../../src/main/tray.js) | Windows tray icon with live mic state and a menu |
| [`attention.js`](../../src/main/attention.js) | Unread badge on the app icon, taskbar flash, and a record-instead-of-show mode for the test harness |
| [`osNotifications.js`](../../src/main/osNotifications.js) | Desktop notifications, click routing, and a record-instead-of-show mode for the test harness |
| [`updater.js`](../../src/main/updater.js) | `electron-updater`: check → download → install, with progress broadcast to all windows |
| [`diagnostics.js`](../../src/main/diagnostics.js) | A warning/error log ring on disk plus an export-to-file dialog |
| [`desktopSession.js`](../../src/main/desktopSession.js), [`platform.js`](../../src/main/platform.js) | Desktop-environment detection, which decides whether the custom title bar shows minimise/maximise; `isWayland`, which sends capture and global shortcuts through the portals |

### Window creation

The main window is frameless (`frame: false`) with `useContentSize: true`, so the
minimum width and height are *content-area* sizes derived from the sidebar
layout — the renderer's own controls therefore never clip, which they would if
the minimums included an OS title bar that does not exist.

Two settings are deliberate and easy to get wrong:

- `transparent` is decided **at creation** on Linux (a compositor cannot add
  transparency to a live window), while Windows applies its Acrylic material to a
  live window later. A transparent window also gets `backgroundColor:
  '#00000000'` — any solid colour would be what shows through the page's
  see-through surfaces instead of the desktop.
- `backgroundThrottling: false`, because a live call runs 25 Hz timer loops for
  the volume gate and speaking detection, and Chromium throttles hidden windows
  to roughly 1 Hz. Without this, minimising the window breaks voice-activity
  detection.

`setWindowOpenHandler` allows exactly one child window — `frameName:
'video-popout'` — as a real same-process child, because that is what lets the
pop-out read live `MediaStream` objects off `window.opener`. Everything else is
treated as an external link.

### Persistence

| File (in `userData`) | Contents | Protection |
| -------------------- | -------- | ---------- |
| `servers.json` | Saved servers: nickname, host, username, password | **Encrypted with `safeStorage`** (OS keychain). On Linux the `basic` password store is forced so encryption is always available; plaintext only where the OS offers no encryption at all. |
| `app-settings.json` | Prefs that cannot live in the renderer: hardware-acceleration flag, window bounds, native-share settings, on-launch update check | Plain JSON — no secrets |
| (nothing) | **Tokens** | Never written to disk. They live in main's memory for the life of the process. |

`electron-vite dev` uses a separate `userData` directory, and a named dev
profile gets its own (`-dev-<name>`), so a developer can run two clients side by
side against the same server. Each directory has its own single-instance lock.

### Settings that need a relaunch

Hardware acceleration is a Chromium startup flag applied before `app.isReady()`.
It therefore cannot be toggled live, which is why `app-settings.json` is read
synchronously before `ready` and why `relaunch-app` exists as its own IPC call.
Being explicit about this in the UI ("needs a relaunch") is cheaper than
pretending it applies immediately.

## 5.2 Preload bridge

[`src/preload/index.js`](../../src/preload/index.js) — `contextIsolation` is on,
so the renderer gets a curated surface and no Node.

```
window.electron.ipcRenderer          // from @electron-toolkit/preload
window.api = {
  platform, showMinMaxButtons, windowTransparent,
  preferScreenshareCodec,            // PREFER_SCREENSHARE_CODEC, normalised
  insecureConnections,               // dev only, compiled out of releases
  voiceEndpointOverride,             // dev only, compiled out of releases
  isTestHarness,                     // installs window.pylonTest
  notifications: { isSupported, show, close, onActivate },
  mediaEngine:   { available, capture, cancelCapture, open, setCodec, start,
                   setKey, preview, close, onEvent },
  screenAudio:   { getCapabilities, listApps, start, stop },
  session:       { set, clear, getToken, refresh, onExpired, onUpdateRequired },
  deepLink:      { take, onJoin },
  diagnostics:   { isAvailable, log, export }
}
```

Three details that explain the shape:

- **Some values are read synchronously at preload time** rather than fetched over
  IPC: `showMinMaxButtons` (so the title bar's first render already has the right
  buttons, with no flash of the wrong ones) and `windowTransparent` (so the
  pre-paint appearance initialisation in `main.jsx` already knows).
- **Dev-only switches are compile-time constants.** `insecureConnections` and
  `voiceEndpointOverride` are both guarded by `import.meta.env.DEV`, so the code
  paths are *stripped* from packaged builds — production cannot be coerced into
  an insecure connection by setting an environment variable.
- **`MessagePort`s cannot cross the bridge**, so the PCM port arrives on an IPC
  channel in the preload and is relayed into the page with
  `window.postMessage({ type: 'audiocapture:port' }, '*', [port])`.

## 5.3 The IPC surface

Grouped by purpose. Request/response channels use `invoke`; fire-and-forget use
`send`; main-to-renderer pushes are events.

| Group | Channels |
| ----- | -------- |
| Window chrome | `window-minimize`, `window-maximize-toggle`, `window-close`, `window-is-transparent`, `set-window-vibrancy` |
| Session | `session:set`, `session:get-token`, `session:refresh`, `session:clear` (+ `onExpired` / `onUpdateRequired` pushes) |
| Bookmarks | `get-servers`, `store-servers` |
| App settings | `get-app-settings`, `set-app-settings`, `relaunch-app`, `get-launch-on-startup`, `set-launch-on-startup`, `set-idle-inhibitor`, `get-system-idle-time` |
| Screen capture | `get-screen-sources`, `prepare-screen-share`, `resolve-screen-source`, `end-screen-share` |
| Native media engine | `mediaengine:available`, `:capture`, `:cancel-capture`, `:open`, `:set-codec`, `:start`, `:set-key`, `:preview`, `:close` (+ `mediaengine:event`) |
| Screen-share audio | `audiocapture:get-capabilities`, `:list-apps`, `:start`, `:stop` (+ the PCM port) |
| Keybinds | `keybinds:set`, `keybinds:get-status` (+ `keybinds:trigger`) |
| Notifications | `notifications:supported`, `:show`, `:close` (+ `:activate`); `:test-recorded`, `:test-assume-unfocused` under `PYLON_TEST=1` |
| Tray | `tray:voice-state` |
| Unread badge and flash | `attention:badge`, `attention:flash`; `attention:test-state` under `PYLON_TEST=1` |
| Files | `download-file`, `save-png` |
| Updates | `updater:check`, `updater:check-on-launch`, `updater:download`, `updater:install`, `get-app-version` |
| Diagnostics | `diagnostics:is-available`, `diagnostics:log`, `diagnostics:export` |
| Deep links | `deep-link:take` (+ `deep-link:join`) |
| Theme | `theme-changed-ipc` (renderer → main → all windows) |

## 5.4 Sessions, bookmarks and credentials

```mermaid
sequenceDiagram
  participant U as User
  participant R as Renderer
  participant M as Main
  participant OS as OS keychain
  U->>R: add a server (nickname, host, username, password)
  R->>M: store-servers
  M->>OS: safeStorage.encryptString(list)
  M->>M: write servers.json (base64 ciphertext)
  Note over R,M: later launch
  R->>M: get-servers
  M->>OS: decryptString
  M-->>R: the list
  U->>R: connect
  R->>R: POST /auth/login with the stored credentials
  R->>M: session:set { apiOrigin, auth }
  Note over M: tokens stay here; the renderer<br/>holds only an opaque "connected" marker
```

A first connection to a server **auto-registers** if the account does not exist,
then logs in. `AuthContext`'s `token` is explicitly *not* a credential — it is an
opaque per-login marker that tells React "a session exists". The real pair lives
in main and rotates underneath, which is why REST callers go through `authFetch`
instead of reading context.

Rotation lives outside React on purpose: a token change must not re-render, and
above all must not re-run the effect that owns the event socket — whose
dependency list keys on the login, not on the token.

## 5.5 Renderer structure

```
src/renderer/src/
├── main.jsx            # applies theme + appearance prefs BEFORE first paint
├── App.jsx             # routes: / · /settings · /popout
├── context/
│   ├── AuthContext.jsx           # login marker + client identity
│   ├── SettingsContext.jsx       # mic / sound / appearance / animation / keybinds
│   ├── VoiceSessionContext.jsx   # the live voice session, provided once by Main
│   └── ClientActionsContext.jsx  # shared roster actions behind every client menu
├── pages/
│   ├── Main.jsx        # the orchestrator (~5.2k lines)
│   ├── Settings.jsx    # settings overlay
│   └── Popout.jsx      # detached video grid
├── components/         # 56 components + 37 stylesheets
├── lib/                # 108 modules (+ 85 self-checks): protocol, policy, maths, hooks
│   ├── soup/           # mediasoup driver + pure protocol
│   ├── e2ee/           # worker, WASM bindings, engine keys
│   ├── activities/     # rooms, framing, session store, bridge
│   └── composer/       # TipTap composer behaviour
├── activities/ui/      # ten activity bundles (plain HTML/CSS/JS, no build step)
├── worklets/           # AudioWorklet processors
└── styles/             # base · globals · themes · gradients · animations
```

### Pre-paint theming

`main.jsx` applies the saved theme and appearance/animation preferences *before*
mounting React. A theme applied in an effect produces a visible flash of the
default theme on every launch; doing it first costs one synchronous
`localStorage` read.

```
<ErrorBoundary>
  <HashRouter>              ← files load from disk; no server to resolve paths
    <AuthProvider>          ← login marker + identity
      <SettingsProvider>    ← mic / sound / appearance / animation / keybinds
        <App />
```

### `Main.jsx`: the orchestrator

At ~5,200 lines it is by far the largest file in the project, and that is a
deliberate trade rather than an accident. It owns:

- the event socket (connect, identify, heartbeat, resume, dispatch),
- the authoritative state the socket delivers (roster, channels, presences,
  messages, read states, rooms, streams),
- the voice session owner hook and its callbacks,
- the tab/pane reducer and everything the shell renders,
- the connect/disconnect/host-switch lifecycle.

The reason it is one file is that nearly every line is *wiring* between things
that must stay consistent with each other, and the alternative — splitting the
socket from the state it feeds — had already produced the class of bug this
design avoids (two owners for one fact). What *has* been extracted is everything
with a decision in it: `tabs.js`, `rooms.js`, `voiceRecoveryState.js`,
`watchIntent.js`, `streamView.js`, `dm.js`, `callMessages.js`, `autoIdle.js`,
`notificationText.js` — each pure, each independently checked. `Main.jsx` is the
assembly, not the logic.

### The tab and pane shell

[`lib/tabs.js`](../../src/renderer/src/lib/tabs.js) is a pure reducer for a
browser-style shell: one or two panes, each with tabs, each with a VS Code-style
*preview* slot.

| Tab kind | Shows |
| -------- | ----- |
| `chat` · `streams` | The joined channel's chat and video grid (the "connected group") |
| `client` | A user profile |
| `channel-details` · `files` | Channel settings/overwrites, channel file browser |
| `server-summary` · `server-traffic` · `server-admin` · `bans` | Server views |
| `connection-info` | Live connection and voice-server diagnostics |
| `activity` | A live activity room |

Invariants the reducer enforces (and its 1,047-line self-check verifies):

- A tab is unpinned **exactly when** it is its pane's preview — single-click
  opens a preview that the next single-click replaces; double-click or an edit
  pins it.
- A pane always has tabs and an active one; an empty pane falls back to the home
  tab (the server activity view).
- No pane is empty while two remain; the split ratio is clamped to 0.25–0.75 and
  a pane is never squeezed below a minimum width.
- An `activity` tab is a live room session, so it is **never saved, restored or
  reopened** — closing it leaves the room, and resurrecting it on launch would
  silently rejoin.

### Multi-window

| Window | Mechanism |
| ------ | --------- |
| Main | Owns the voice session, the event socket, and all state |
| Video pop-out (`/popout`) | Same-process child; reads live `MediaStream`s off `window.opener`. The main window falls back to chat while popped out |
| Self-preview | Watches its own focus/visibility and pauses the preview when hidden ([`selfPreviewPlayback.js`](../../src/renderer/src/lib/selfPreviewPlayback.js)) — a preview nobody is looking at should not cost a decode |
| Theme changes | Broadcast renderer → main → all windows, so a pop-out restyles with its parent |

`0.1.6` fixed a class of bug specific to this: a second window showing the wrong
*self* voice state. The fix is the ownership rule — one window owns the session,
others display what it reports.

## 5.6 Settings and theming

Settings live in `localStorage` under separate keys per concern (`micSettings`,
`appearanceSettings`, `animationSettings`, `keybindSettings`,
`appShortcutSettings`, `autoIdleSettings`, `soundState`, …) with a version field
where the shape has changed (`MIC_SETTINGS_VERSION`), so an old stored object is
migrated rather than trusted.

Composer drafts sit beside them under `chatDrafts` (`lib/drafts.js`): per server
and account (`JSON.stringify([host, clientId])`, the auto idle scope), per
channel `{ text, replyToId, ts }`, plain text only, never attachments. Bounded to
20 000 characters a draft, 50 drafts and 200 000 characters an account, 30 days
and 8 accounts; anything unreadable loads as empty. Writes follow typing by
500 ms, go out at once on send, and are flushed when the window hides or closes.
They stay on disk after logout.

`SettingsContext` is also the place where a setting is *applied*, not just
stored: changing the output device calls into the playback graph, changing the
soundpack calls into `sounds.js`, changing appearance calls
`applyAppearanceSettings`. One change, one write, one application.

| Category | What it covers |
| -------- | -------------- |
| Audio | Device, sample rate, RNNoise vs browser suppression (mutually exclusive), AEC/AGC, volume gate + threshold, Hi-Fi Voice, output device, master volume, stream attenuation |
| Appearance | Theme (10), background transparency (Acrylic on Windows 11 / compositor blur on Linux), surface gradients, shadows, interface font, cozy/compact messages |
| Animation | Per-category toggles, respecting OS reduced-motion |
| Sounds | Per-event UI sounds, soundpack, volume, output device |
| Keybinds | Global mute/deafen binds plus in-app shortcuts |
| Presence | Auto-idle thresholds and behaviour |
| General / Advanced | Version and updates, launch on startup, window-bounds retention, hardware acceleration, keep-system-awake, native screen share, native-share bitrate limit |

Theming is CSS custom properties: [`styles/themes.css`](../../src/renderer/src/styles/themes.css)
defines a variable set per theme and [`lib/themeUtils.js`](../../src/renderer/src/lib/themeUtils.js)
is the catalogue plus apply/persist (including migration of legacy theme ids).
Ten themes ship: Studio (default), Daylight, Midnight, Aurora, Terra, Rosé Pine,
Catppuccin Frappé, Catppuccin Mocha, Dracula, Gruvbox. Conventions are in
[`CSS-ARCHITECTURE.md`](../../CSS-ARCHITECTURE.md); where that document and
`themeUtils.js` disagree on the theme list, the code is authoritative.

Because the activity bundles run in an isolated frame, a curated subset of these
variables is **sent into the frame** as a `theme` message
([`bridge.js`](../../src/renderer/src/lib/activities/bridge.js) `THEME_VARS`), so
a game follows the app's theme without being able to read the page.

## 5.7 OS integration

| Feature | Implementation | Platform notes |
| ------- | -------------- | -------------- |
| Frameless chrome | `TitleBar.jsx` + `window-*` IPC, resolved from the *calling* window so any frameless window works | Minimise/maximise are hidden on bare window managers — tiling WMs (sway, Hyprland, niri, i3, dwm) have no use for them. An allowlist of known desktop environments decides, because the list of window managers is open-ended; `PYLON_WINDOW_BUTTONS=show\|hide` overrides |
| Global hotkeys | `uiohook-napi`, **passive** (observes without consuming) | X11, Windows, macOS. Wayland forbids passive observation, so Electron registers each action through the XDG Global Shortcuts portal. Capturing a binding always uses focused renderer key events |
| Unread badge and flash | `attention.js`; the renderer counts conversations (unread DMs and mentions) from its read cursors and decides what is worth a flash, main puts both on the desktop | Windows takes a picture drawn by the renderer, plus a dot on the tray icon; Linux shows the count only on docks with the LauncherEntry API |
| Tray | `tray.js` with four generated icons, each also with an unread dot: idle / talking / muted / deafened, plus an Open/Mute/Deafen/Quit menu | Windows; no-op elsewhere |
| OS notifications | `osNotifications.js`; the renderer decides *whether* an event deserves a popup, main decides *how* to show it, and clicks route back to the right view | Returns `shown` / `focused` / `unsupported` / `invalid` / `recorded` so the caller knows what happened |
| Keep awake | `powerSaveBlocker` via `set-idle-inhibitor` | Windows, Linux |
| Launch on startup | Electron login-item settings, **read back from the OS registry** rather than from app settings | So the UI cannot disagree with reality |
| Window bounds | Tracked as the user moves/resizes, restored on launch | Windows |
| Deep links | `pylon://join?code=…` + single-instance lock; a second launch hands its `argv` over and quits | Packaged builds (`setAsDefaultProtocolClient`) |
| Attachment downloads | `download-file`: native save dialog, fetch, write | All |
| Diagnostics export | A warning/error ring on disk plus an export dialog — deliberately **not** the whole `console.log` stream | All |
| Window follow | A share moves to a replacing window **only once the captured window stops being capturable** (a game that opens its own window and hides the client, and the client returning when the game exits) | All; policy is Electron-free and unit-tested |

That last row is a good example of the codebase's style: the rule is
intentionally narrow, the reason is written down ("chasing a new window while the
shared one is still on screen would let a share wander off into a window the user
never picked"), and the policy is a pure function with a test.

## 5.8 The activities sandbox

Activities are shared surfaces — games, a whiteboard, watch-together — whose
**authority is the server** and whose **UI is untrusted by construction**.

```mermaid
flowchart LR
  subgraph Shell["Client shell"]
    AV["ActivityView.jsx"]
    SS["sessionStore.js<br/>controller per room"]
    BR["bridge.js<br/>srcdoc builder + checks"]
  end
  subgraph Frame["iframe sandbox='allow-scripts'"]
    B["bundle: index.html + css + js<br/>inlined into srcdoc<br/>CSP: default-src 'none'"]
  end
  RS["Room server"]
  AV -->|"postMessage: theme, state,<br/>clients, replies"| B
  B -->|"postMessage: actions"| AV
  AV --> SS
  SS <-->|"WebTransport"| RS
```

Properties of the sandbox:

- The frame is `sandbox="allow-scripts"` with a `srcdoc` document, and the
  document's **own CSP is `default-src 'none'; script-src 'unsafe-inline';
  style-src 'unsafe-inline'; img-src http: https: data:`** — so a bundle has
  **no network access of its own**. Everything it learns arrives by
  `postMessage`; everything it does leaves as an action the shell validates.
- Bundles are plain HTML/CSS/JS with **no build step**, imported as text
  (`?raw`) and inlined into the `srcdoc` by `buildSrcdoc`, which throws on a
  referenced file the bundle does not ship and on a file that would close its own
  tag.
- Actions are size-checked (4096-byte control body) and JSON-round-tripped before
  sending: a payload with a nested `undefined` or a function is rejected rather
  than silently truncated by `JSON.stringify`.
- Capabilities are explicit per bundle: `player` (drive the video surface the
  shell hosts under the frame), `export` (save a PNG or share it to the channel),
  `sound` (play the client's card sounds). A bundle without a capability cannot
  reach the feature at all.
- The roster a bundle sees is `[{ id, name, avatar }]` built from the real
  roster — names come from the server, never from the bundle.

**State model.** The room server holds authority. Clients send `action` frames
and receive `snapshot` / `delta` frames with a monotonic generation, plus
datagrams for volatile state. The shell keeps the last snapshot and every delta
after it, so a view that mounts late (a tab reopened, a pane moved) catches up
without asking the server to resend. Game rules are server-side: a client cannot
deal itself a better hand by editing a bundle it is already free to edit.

Shipped surfaces: whiteboard, watch-together, chess, UNO, poker, blackjack,
codewords, Lucky Seven, Connect 4, tic-tac-toe. Each is `~400–2,500` lines of
plain JS in [`activities/ui/`](../../src/renderer/src/activities/ui/), with the
shared helpers (`cards.js`, `seats.js`, `room.js`, `player.js`, `base.css`,
`casino.css`) inlined alongside.

## 5.9 Chat rendering and the composer

| Concern | Implementation |
| ------- | -------------- |
| Composer | **TipTap 3** (ProseMirror) with mention suggestions, markdown-on-type styling, attachment management, and long pastes converted into a text file instead of a wall of text |
| Rendering | `simple-markdown` with a custom renderer, `highlight.js` for code, `unicode-emoji-json` for emoji, mermaid for diagrams |
| Mermaid | Rendered inline; a diagram above a size threshold becomes a preview card that expands into its own window ([`mermaidSize.js`](../../src/renderer/src/lib/mermaidSize.js)) |
| Attachments | Multipart upload with the message, an in-app image/video viewer, rename and delete, native save-to-disk, and a per-channel file browser with search and type filters |
| Reactions | Live counts; hovering a chip names everyone who reacted, with anyone who has since left folded into "+N others" |
| Replies | A quoted line that jumps to the original, reading "Original message was deleted" once the target is gone |
| Unread state | A sidebar dot derived from each channel's `last_message_id` against an acknowledged read cursor, synced across devices via `ReadStateUpdated`. A chat acknowledges its newest message only once caught up: on screen while the window has focus, its list at the bottom of the present (a list too short to scroll counts), and its "New" divider seen; "Mark as read" on the bar acknowledges at once, wherever the list is scrolled. At the bottom with the divider not yet seen the acknowledgement waits, and is sent when you leave the chat from there; left from higher up or far back in its history, the chat stays unread and the divider stays at the old cursor. The cursor a chat had when you started reading it ([`unreadMarker.js`](../../src/renderer/src/lib/unreadMarker.js)) puts that divider above the first unread message from someone else, who always shows their name there, and a bar at the top of the list jumps up to it while it is above the view and not yet seen (also in a panel opened later), first loading the messages around it when they are not held (the chat then stops short of the present until you scroll down to it or press "Jump to latest"). A message that comes in while the window is in the background puts the divider in at once, drawn in with a short animation as any divider arriving in a chat already shown is. Coming back to the window keeps the divider unless the chat was caught up when the window lost focus, which moves it to the cursor when something new came in and removes it otherwise |

## 5.10 Permissions in the client

[`lib/permissions.js`](../../src/renderer/src/lib/permissions.js) mirrors the
server's `u64` permission bitflags. They are **BigInt**, because
`ADMINISTRATOR` is `1 << 62` — well past `Number.MAX_SAFE_INTEGER` — and
allow/deny bitfields cross the wire as decimal strings.

| Bit | Flag | Bit | Flag |
| --- | ---- | --- | ---- |
| 0 | `VIEW_CHANNEL` | 11 | `BAN_MEMBERS` |
| 1 | `SEND_MESSAGES` | 12 | `MANAGE_ROLES` |
| 2 | `EMBED_LINKS` | 13 | `SPEAK` |
| 3 | `MANAGE_MESSAGES` | 14 | `STREAM` |
| 4 | `CREATE_CHANNELS` | 15 | `DEAFEN_MEMBERS` |
| 5 | `MANAGE_CHANNELS` | 19 | `CREATE_INVITES` |
| 6 | `DELETE_CHANNELS` | 20 | `CREATE_ACTIVITY` |
| 7 | `CONNECT` | 62 | `ADMINISTRATOR` |
| 8 | `MOVE_MEMBERS` | | |
| 9 | `MUTE_MEMBERS` | | |
| 10 | `KICK_MEMBERS` | | |

Effective permissions are an OR across held roles, then per-channel overwrites
(allow/deny per role or user) applied on top. Role id `1` is the server's
built-in `@everyone`: every client holds it implicitly, so it never appears in a
client's `role_ids` — but it is a real overwrite target, and the one to deny to
make a channel role-gated.

**The client's computed permissions gate the UI only.** Menu items grey out, the
ban list is only fetched when the client holds `BAN_MEMBERS` — and the server
re-checks everything regardless. A client that lies to itself about its
permissions gets a `403`, not an escalation.

---

Next: [Build, Test & Release](06-build-test-release.md).
