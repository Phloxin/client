# 2. System Architecture

This document is the map. It covers the deployment topology, the four
communication planes between client and server, the process model inside the
client, the trust boundaries, and three end-to-end walkthroughs that trace a
chat message, a frame of voice, and a screen share from one machine to another.

---

## 2.1 Deployment topology

A Pylon deployment is one **server** (which a user adds to the client as a
bookmarked host, `ip:port`) plus any number of **clients**. There is no central
service of any kind.

```mermaid
flowchart TB
  subgraph Machines["User machines"]
    C1["Pylon client A<br/>(Electron desktop app)"]
    C2["Pylon client B"]
    C3["Pylon client C"]
  end

  subgraph Server["One self-hosted Pylon server"]
    direction TB
    API["<b>Backend</b><br/>REST API + event socket<br/>auth, roster, channels,<br/>messages, roles, bans,<br/>invites, read state"]
    FILES["<b>File store</b><br/>/files/&lt;key&gt;, /shared/&lt;token&gt;<br/>attachments, avatars, icons"]
    NODE["<b>Voice node</b> (SFU)<br/>mediasoup-compatible router<br/>+ MLS delivery service<br/>+ external sender"]
    ROOMS["<b>Activity room server</b><br/>WebTransport sessions,<br/>authoritative game/room state"]
    DB[("Database")]
  end

  GH["GitHub Releases<br/>(update feed)"]

  C1 <-->|"HTTPS: REST"| API
  C1 <-->|"WSS: /ws event socket"| API
  C1 <-->|"WSS: /voice signalling"| NODE
  C1 <-->|"DTLS/SRTP: encrypted media"| NODE
  C1 <-->|"HTTP/3 WebTransport"| ROOMS
  C1 -->|"HTTPS: attachments"| FILES

  C2 <--> API
  C2 <--> NODE
  C3 <--> API
  C3 <--> NODE

  API --- DB
  API -.->|"mints voice tickets,<br/>authorises streams"| NODE
  API -.->|"mints room tickets"| ROOMS
  C1 -.->|"update check only"| GH
```

### Components

| Component | Responsibility | Where it lives |
| --------- | -------------- | -------------- |
| **Client** | Everything in this repository: UI, capture, encode (via sidecar), playback, encryption, protocol clients. | The user's desktop. |
| **Backend** | The authority. Accounts and device sessions, the client roster, channels and permissions, messages and reactions, read state, presence, invites and bans, voice-ticket minting, stream authorisation, activity-room creation. Serves REST and the event socket. | The server. *(Rust)* |
| **File store** | Attachments, avatars and icons as root-relative paths (`/files/<key>`, `/shared/<token>`) that the client resolves against the active host. Access is authorised with the same session credential as the API. | The server, reachable on the API origin. |
| **Voice node** | One SFU process. Routes RTP between clients, owns the transports/sources/sinks of each voice session, enforces stream leases, and runs the **MLS delivery service** for the channel's encryption group. Announced separately from the API host, because it need not be the same machine. | The server (or another host entirely). |
| **Activity room server** | Holds authoritative state for an activity room, accepts client actions over a WebTransport control stream, and pushes snapshot/delta state back. | The server. |
| **Update feed** | GitHub Releases, read by `electron-updater`, on an explicit or opt-in check. | github.com |
| *(embeds)* | Not a Pylon component, but worth naming: displaying a chat embed loads its media from wherever it points, and a YouTube embed renders in a frame from `youtube-nocookie.com`. The CSP permits `img-src`/`media-src` over http/https and `frame-src` only for YouTube. | third-party hosts |

### Addressing: nothing is hardcoded

The client stores a **list of servers**, each `{ nickname, host, username, password }`.
The active host is a module-level value in
[`serverConfig.js`](../../src/renderer/src/lib/serverConfig.js), and every
endpoint is derived from it *at call time*:

| Derived | From | Note |
| ------- | ---- | ---- |
| `apiBase()` → `https://<host>` | active host | `http://` only in a dev build launched with `PYLON_INSECURE=1`; the flag is compiled out of packaged builds. |
| `eventSocketUrl()` → `wss://<host>/ws?v=1` | active host | |
| `voiceSocketUrl(endpoint)` → `wss://<voice-host>/voice?v=1` | **the ticket**, not the host | Each voice ticket carries the origin it is valid for (`voice_endpoint`). A server with no public voice endpoint has no reachable voice plane, and the client says so rather than dialling blindly. |
| `assetUrl('/files/…')` | active host | Root-relative paths from the server, anchored at use time. |
| Room session URL | **the room ticket** (`url` + `cert_hashes`) | WebTransport with explicit certificate hashes, so a self-signed node certificate works without a CA. |

ICE is not configured client-side at all: candidates arrive from the node inside
the `Transport` answer (`ice_parameters`, `ice_candidates`, `dtls_parameters`),
so relay policy is the operator's decision, not a client constant.

## 2.2 The four communication planes

The client talks to the server over four channels with deliberately different
lifetimes and failure semantics. "Separate planes by lifetime, not by feature" is
principle 3 from [§1.4](01-project-overview.md#14-design-principles); this is
what it buys.

```mermaid
flowchart LR
  subgraph Client
    R["Renderer"]
  end
  subgraph Planes
    P1["<b>1. REST</b> — HTTPS<br/>request/response<br/><i>lifetime: one call</i>"]
    P2["<b>2. Event socket</b> — /ws<br/>account-wide state<br/><i>lifetime: the login</i>"]
    P3["<b>3. Voice socket</b> — /voice<br/>media signalling<br/><i>lifetime: the voice session</i>"]
    P4["<b>4. Room session</b> — WebTransport<br/>activity state<br/><i>lifetime: the room</i>"]
  end
  R --> P1 & P2 & P3 & P4
```

| Plane | Transport | Carries | On failure |
| ----- | --------- | ------- | ---------- |
| **1. REST** | HTTPS, `Pylon-Api-Version: 1`, bearer credential attached by the main process | Login/register/refresh, server metadata, message history and sends, uploads, roles, bans, vanity groups, channel CRUD and overwrites, read-state acks, typing, DM creation, ring/decline, activity listing and room tickets | Caller handles it. A `401 token_expired` triggers one serialised refresh and one retry; a `426` means the client is too old and the app says so. |
| **2. Event socket** (`/ws`) | WSS, JSON `{ op, data, nonce? }` frames, heartbeat, **resumable with event replay** | The authoritative `Ready` snapshot and every subsequent delta: roster, presence, voice states, messages, reactions, channels, read states, bans, vanity, typing, activity rooms, call ringing. Also voice-ticket pushes and stream leases. | Exponential backoff with jitter, then resume from the last sequence; a refused resume falls back to a fresh identify, which re-pushes `Ready`. Chat and roster are stale but present throughout. |
| **3. Voice socket** (`/voice`) | WSS to the **voice node**, JSON externally-tagged enum frames, per-session sequence numbers, **resumable within a grace period** | Transport/source/sink lifecycle, router and E2EE capabilities, channel snapshot and deltas, speaking flags, SVC layer selection, MLS group events | Rebuild: ask the event socket for a fresh ticket (op 14), identify, recreate transports, republish the mic, re-consume remote sources. Screen shares are not auto-restored (re-capturing needs a user gesture). Chat is untouched. |
| **4. Room session** | **WebTransport (HTTP/3)** with `serverCertificateHashes`, length-prefixed frames on a control stream plus a server-opened state stream, plus datagrams for volatile state | Activity actions in, authoritative snapshots and deltas out, volatile cursor-style updates over datagrams | Reconnect with a 1/2/4/8 s ladder while the room is still listed in the roster; the controller survives tab moves so a reconnect does not lose the session. |

**Why media signalling is not on the event socket.** The voice node is a
different process, possibly a different machine, and its session lifetime is the
*call*, not the login. Keeping them separate means a voice-node restart cannot
take chat with it, a chat reconnect cannot interrupt media, and the node never
needs to know about messages or roles. The *authorisation* for a stream still
comes from the backend — the event socket mints stream keys and voice tickets —
so the node stays a dumb, fast forwarder that verifies tickets and leases.

## 2.3 Process model inside the client

The desktop app is not one process. It is an Electron main process, a renderer
per window, two Web Workers, a utility process, an optional native sidecar, and
two N-API addons loaded in-process.

```mermaid
flowchart TB
  subgraph MAIN["Electron main process (Node.js)"]
    IDX["index.js<br/>windows, IPC, persistence,<br/>screen sources, vibrancy"]
    SESS["session.js<br/>the rotating token pair<br/>(the only place tokens live)"]
    HDR["onBeforeSendHeaders hook<br/>attaches the credential to<br/>requests for the active origin"]
    TRAY["tray.js · keybinds.js · updater.js<br/>osNotifications.js · diagnostics.js"]
    MECTL["mediaEngine.js<br/>sidecar supervisor"]
    ACTL["audioCapture.js"]
  end

  subgraph PRELOAD["Preload (context-isolated bridge)"]
    BR["window.electron.ipcRenderer<br/>window.api.{mediaEngine, screenAudio,<br/>session, notifications, deepLink, diagnostics}"]
  end

  subgraph RENDERER["Renderer: main window (Chromium + React 19)"]
    APP["React tree<br/>Main.jsx orchestrates"]
    SOUP["lib/soup/*<br/>mediasoup-client driver"]
    PROTO["lib/soup/protocol.js<br/>pure wire layer"]
    AUDIO["Web Audio graphs<br/>mic chain · playback"]
    IFRAME["Activity iframe<br/>sandbox=allow-scripts, srcdoc"]
  end

  subgraph WORKERS["Workers in the renderer"]
    E2EE["E2EE worker<br/>+ pylon_e2ee WASM<br/><b>holds all key material</b>"]
    WL["AudioWorklets<br/>RNNoise · pcm-source-processor"]
  end

  subgraph POPOUT["Renderer: video pop-out"]
    PO["Popout.jsx<br/>reads live MediaStreams<br/>off window.opener"]
  end

  subgraph CHILD["Child processes"]
    ACH["audioCaptureHost<br/>(utilityProcess)<br/>+ audio-capture addon (Rust)"]
    SIDE["pylon-media-host<br/>(Rust sidecar)<br/>capture · GPU encode · str0m WebRTC"]
  end

  UIO["uiohook-napi addon<br/>(passive key hook)"]

  IDX <--> BR
  BR <--> APP
  APP --> SOUP --> PROTO
  APP --> AUDIO --> WL
  SOUP <--> E2EE
  APP --> IFRAME
  APP -.->|"window.open"| PO
  IDX --- SESS --- HDR
  IDX --- TRAY
  TRAY --- UIO
  MECTL <-->|"JSON lines on stdio"| SIDE
  ACTL <-->|"MessagePort PCM"| ACH
  ACH -.->|"PCM via postMessage"| WL
  SIDE ==>|"DTLS/SRTP direct to the node"| EXT[("Voice node")]
  SOUP ==>|"DTLS/SRTP"| EXT
```

### Who does what, and why it lives there

| Process / context | Why it exists separately |
| ----------------- | ------------------------ |
| **Main process** | Owns everything the renderer must not: the token pair, OS keychain access, the native key hook, tray, notifications, child processes, window lifecycle. Also makes the one HTTP request the Fetch spec forbids the renderer from making (see below). |
| **Preload** | `contextIsolation` is on. The renderer gets a curated `window.api` surface and an `ipcRenderer` handle, never Node. `MessagePort`s cannot cross the bridge, so the PCM port from main is relayed into the page with `window.postMessage`. |
| **Renderer** | React 19, `HashRouter` (files load from disk, so there is no server to route paths), and all media policy. `backgroundThrottling` is disabled because live calls run 25 Hz timer loops for the voice gate and speaking detection, which Chromium would otherwise throttle to ~1 Hz when the window is hidden. |
| **E2EE worker** | A hard boundary around key material. MLS group state and every `RTCRtpScriptTransform` live inside it; the main thread only carries opaque group events in and group requests out. Nothing in the worker is logged. |
| **AudioWorklets** | Real-time audio threads: RNNoise suppression on the mic, and `pcm-source-processor` turning native-captured PCM into a WebRTC track. |
| **`audioCaptureHost` (utilityProcess)** | Hosts the Rust audio-capture addon out-of-process so a WASAPI or PipeWire fault cannot take the app down with it. |
| **`pylon-media-host` (sidecar)** | The native media engine. Captures the screen, encodes on the GPU, encrypts, and sends RTP to the node over its **own** DTLS transport — it is a WebRTC peer in its own right, not a producer inside Chromium. Driven by JSON lines over stdio. |
| **Video pop-out window** | Opened with `window.open(url, 'video-popout')` so it stays same-origin and same-process as its opener, which is what lets it read live `MediaStream` objects straight off `window.opener` instead of renegotiating. |
| **`uiohook-napi`** | A passive OS-wide keyboard hook — it observes without consuming, so a push-to-mute key still reaches the focused app. Wayland forbids passive observation, so there the client registers shortcuts through the XDG Global Shortcuts portal instead. |

### Why the credential is attached in the main process

The renderer never holds a token, which raises an obvious problem: a private
attachment is rendered with `<img src="https://host/files/abc">`, and a plain
`src=` cannot carry an `Authorization` header.

The fix is to attach the credential one layer lower. Main installs an
`onBeforeSendHeaders` hook on the session and adds the bearer token to every
request whose origin matches the active API origin — excluding the credential
endpoints (`/auth/login`, `/auth/register`, `/auth/refresh`, `/auth/recovery`),
which carry no session of their own. The consequence is that `fetch`, `<img>`,
`<video>` and the download helper are all authenticated by construction, and the
renderer has no token to leak.

*(Historical note: message history used to be `GET` with a JSON body, which the
Fetch spec forbids, so it was proxied through the main process. The server moved
those cursors to the query string and the proxy was deleted.)*

## 2.4 Trust boundaries and what each party can see

```mermaid
flowchart LR
  subgraph User["User's machine"]
    direction TB
    K["OS keychain<br/>(safeStorage)"]
    M["Main process<br/>tokens in memory only"]
    W["E2EE worker<br/>MLS keys, frame keys"]
    RD["Renderer<br/>plaintext media, plaintext chat"]
  end
  subgraph Net["Network"]
    T["TLS 1.3<br/>(HTTPS / WSS / HTTP3)"]
    S["SRTP<br/>+ per-frame AEAD"]
  end
  subgraph Srv["Server operator"]
    direction TB
    B["Backend<br/>sees: accounts, roster, messages,<br/>attachments, activity state"]
    N["Voice node<br/>sees: RTP headers, sizes, timing<br/><b>cannot decrypt payloads</b>"]
  end
  K --> M --> T --> B
  RD --> W --> S --> N
```

| Asset | Where it is at rest | Who can read it |
| ----- | ------------------- | --------------- |
| Server bookmarks + credentials | `servers.json` in `userData`, **encrypted with `safeStorage`** (OS keychain; on Linux the `basic` password store is forced so encryption is always available) | The local user only. |
| Access / refresh token pair | **Main process memory only** — never persisted, never exposed to the renderer | The main process. The renderer can ask for an access token for exactly one purpose (the event-socket identify) and does not keep it. |
| Media (voice, screen, webcam) | Not at rest | **Only the participants.** The node forwards ciphertext; it can see packet sizes and timing, not content. |
| MLS and frame keys | Worker memory, and the sidecar's memory for a native share | The worker (and the sidecar, for its own sending key). Never logged, never sent to the main thread, never written to a capture file in encrypted mode. |
| Text messages, attachments, avatars, activity state | The server's database and file store | The server operator. **Chat is not end-to-end encrypted** — it is TLS in transit and operator-visible at rest, exactly like a self-hosted forum. This is a deliberate scope decision: media E2EE protects the thing the operator could otherwise silently listen to in real time, while searchable history, moderation and server-authoritative games all require server-side plaintext. |
| Screen previews | Renderer memory and the owning window's IPC channel | The sharer only. Preview frames are never logged, and their dimensions are not logged either. |

Renderer hardening: a strict CSP in
[`src/renderer/index.html`](../../src/renderer/index.html) (`default-src 'self'`,
no remote scripts, `wasm-unsafe-eval` for RNNoise, YouTube frames only for
embeds), `contextIsolation` on, and `setWindowOpenHandler` allowing exactly one
child window (`video-popout`) and treating everything else as an external link
for the OS to open.

## 2.5 End-to-end walkthroughs

### (a) A chat message

```mermaid
sequenceDiagram
  autonumber
  participant A as Client A (sender)
  participant API as Backend
  participant B as Client B (receiver)
  A->>A: Composer (TipTap) → markdown + mentions
  A->>API: POST /channels/:id/messages<br/>multipart: payload_json + files[i]
  Note right of API: credential attached by main's<br/>onBeforeSendHeaders hook
  API-->>A: 200 { message }
  API-->>A: op 3 MessageCreated (echo)
  API-->>B: op 3 MessageCreated
  B->>B: Append to feed, bump last_message_id,<br/>derive unread dot, play chime,<br/>OS notification if mentioned
  API-->>B: op 3 MessageUpdated (link embed, later)
  B->>API: PUT /channels/:id/read-state<br/>{ last_acknowledged_message_id }
  API-->>B: op 3 ReadStateUpdated (to all B's devices)
```

The sender does not insert its own message locally and reconcile later: the
server's `MessageCreated` echo is what appears, so every client (including other
devices of the sender) applies the same event through the same code path.
Embeds and reactions arrive afterwards as `MessageUpdated` / `ReactionAdded`,
which is why an embed appearing a second later is a normal event rather than a
re-render hack.

### (b) A frame of voice

```mermaid
sequenceDiagram
  autonumber
  participant A as Client A
  participant API as Backend (/ws)
  participant N as Voice node (/voice)
  participant B as Client B

  A->>API: op 5 VoiceStateUpdate { channel_id, self_mute, self_deaf }
  API-->>A: op 7 voice ticket + voice_endpoint
  A->>N: WS connect, Identify { ticket }
  N-->>A: Session { id, resume_token }
  N-->>A: seq 1 RoutingParams { router_capabilities }
  A->>N: CreateTransport Send + CreateTransport Receive
  N-->>A: Transport { ice/dtls parameters } ×2
  A->>N: SetCapabilities { recvRtpCapabilities, e2ee_formats }
  N-->>A: Channel snapshot (session READY)
  A->>A: Mic → RNNoise → gate → Opus encoder
  A->>N: CreateSource { Microphone, rtpParameters }
  Note over A,N: MLS: Group events ↔ key packages,<br/>epoch keys derived in the E2EE worker
  A->>N: DTLS/SRTP: frames AEAD-encrypted per frame
  N-->>B: SourcesAdded { NodeId "session:local" }
  B->>N: CreateSink { source }
  N-->>B: Sink { rtpParameters }
  N-->>B: forwarded ciphertext (node cannot decrypt)
  B->>B: Decrypt in worker → decoder →<br/>per-peer GainNode → shared playback graph
```

Three things worth noticing:

- The **backend** mints the ticket; the **node** verifies it. The two never need
  a shared session store beyond ticket validation.
- `SetCapabilities` *is* the join. Its success is signalled by the `Channel`
  snapshot that follows, not by an acknowledgement — one fewer round trip, and
  the snapshot is needed anyway.
- Encryption is established in parallel with transport setup, and sending under a
  new epoch waits for the node's `Execute` barrier, so no peer ever receives a
  frame keyed to an epoch it has not yet entered.

### (c) A screen share (native path)

```mermaid
sequenceDiagram
  autonumber
  participant UI as Renderer
  participant MAIN as Main process
  participant SC as pylon-media-host (sidecar)
  participant API as Backend (/ws)
  participant N as Voice node
  participant V as Viewer

  UI->>MAIN: get-screen-sources → picker with live thumbnails
  UI->>MAIN: mediaengine:capture { maxFps, id }
  MAIN->>SC: spawn, {"hello":{"protocol":1}}
  SC-->>MAIN: hello { sources, codecs }
  MAIN->>SC: capture (Windows: chosen source · Wayland: portal dialog)
  SC-->>MAIN: capture_ready { width, height }
  UI->>API: op 8 CreateStream { channel_id }
  API-->>UI: op 12 StreamCreated { stream_key }
  UI->>N: CreateTransport Send (an extra transport for the sidecar)
  N-->>UI: Transport { ice/dtls }
  UI->>SC: open { transport params, codec, e2ee key, bitrate }
  SC-->>UI: opened { dtls_parameters, rtp_parameters }
  UI->>N: ConnectTransport (sidecar's DTLS) + CreateSource { Stream, stream_key }
  UI->>SC: start
  SC->>N: DTLS/SRTP directly — GPU-encoded, encrypted frames
  N-->>V: SourcesAdded (stream_key on the source kind)
  V->>API: op 9 WatchStream { stream_key }
  API-->>V: op 13 StreamWatching (lease)
  V->>N: CreateSink { source }
  V->>N: SetConsumerPreferredLayers (by view role)
```

The renderer is the **signalling proxy** for a process that is not even in the
browser: it owns the protocol conversation, while the sidecar owns pixels, the
GPU encoder and its own ICE/DTLS. Stream *authorisation* (the `stream_key` and
the watch lease) comes from the backend, and the node refuses a source or sink
that has no lease (`Denied`).

## 2.6 State ownership map

Who may mutate what. This is the table to read before adding state anywhere.

| State | Owner | Distributed how |
| ----- | ----- | --------------- |
| Token pair, API origin | `main/session.js` | `window.api.session` for refresh/token requests; credential attached at the transport layer so plain `<img src>` works for private files |
| Server bookmarks | main (`servers.json`, encrypted) | `get-servers` / `store-servers` |
| Main-owned prefs (hardware acceleration, window bounds, native-share settings, launch-update check) | main (`app-settings.json`) | `get-app-settings` / `set-app-settings`; some need `relaunch-app` |
| Roster, channels, presence, read state, rooms, messages | the **server**, applied by `Main.jsx`'s `handleEvent` | event socket dispatches; `Ready` replaces wholesale, deltas merge |
| Voice media (transports, producers, consumers, layers, speaking) | `lib/soup/*` | callbacks into React via `useVoiceSessionOwner` |
| MLS group + frame keys | the E2EE worker | nothing leaves except opaque group requests |
| Tabs, panes, split ratio, preview tabs | `lib/tabs.js` reducer in `Main.jsx` | local; persisted per server |
| Appearance, audio, keybind, sound settings | `SettingsContext` (localStorage) | applied pre-paint in `main.jsx`; theme changes broadcast to other windows over IPC |
| Activity room session | one controller per room in `lib/activities/sessionStore.js`, outside React | views subscribe; survives tab moves and pane changes |

## 2.7 Failure domains

The planes are also the blast radius. What breaks, and what does not:

| Failure | Effect | Recovery |
| ------- | ------ | -------- |
| Event socket drops | Overlay appears; chat and roster go stale; **voice keeps running** (the backend holds membership for a grace period) | Backoff + jitter, resume from last seq; replay of missed events; a refused resume re-identifies and re-pushes `Ready` |
| Voice socket drops | Audio stops; chat unaffected | Fresh ticket (op 14) → identify or resume → transports → republish mic → remote sources return via replayed `SourcesAdded`. A bounded watchdog performs exactly one full reconnect before giving up and reporting it |
| Refresh token rejected | Session is over | `onExpired` → drop to disconnected, require a fresh login |
| Server answers `426` | This build is too old for the API version | The app stops retrying and tells the user to update |
| Sidecar dies mid-share | Native share ends | The share **continues through the Chromium path**; the failure is reported, not fatal |
| Encoder refuses a codec | `encoder_failed`, nothing is sent | The client steps down the codec ladder (`set_codec`) on the same capture and transport |
| RNNoise / mic chain fails to build | Publish still happens | Speaking detection falls back to reading the raw capture — the thing actually being sent |
| `safeStorage` unavailable | Bookmarks cannot be encrypted | Plaintext fallback, only where the OS offers no encryption at all |
| Activity room session drops | That tab reconnects | 1/2/4/8 s ladder while the room is still listed; other tabs and voice unaffected |

## 2.8 Technology inventory

| Concern | Choice | Why this one |
| ------- | ------ | ------------ |
| Desktop shell | **Electron 45** | Chromium's WebRTC stack and Web Audio with full Node access in the same app; the frameless window and tray integration the product wanted. |
| UI | **React 19**, React Router 7 (`HashRouter`) | Hash routing because the renderer loads from `file:`, so there is no server to resolve paths. |
| Build | **electron-vite 5** + Vite 7, **electron-builder 26** | One config for three targets (main/preload/renderer), fast HMR in the renderer, `externalizeDepsPlugin` so native `.node` modules load at runtime instead of being bundled. |
| Media signalling | **mediasoup-client 3** | Mature SFU client; the project replaced its *signalling* with a protocol of its own but kept its SDP and transport machinery. |
| Native media | **Rust**, FFmpeg (lean LGPL build), **str0m** (forked) | GPU encode (NVENC, Quick Sync, VCN, VideoToolbox-adjacent paths), sans-IO WebRTC that can be driven from a plain send loop, and frame timing from the compositor's clock. |
| Encryption | **OpenMLS 0.9** (RFC 9420) + AES-CTR/GHASH frame AEAD, compiled to WASM | Standards-based group key agreement with forward secrecy and post-compromise security; per-frame AEAD so the SFU can still route by RTP header. |
| Noise suppression | `@sapphi-red/web-noise-suppressor` (RNNoise WASM) | Runs in an AudioWorklet, good quality for speech, no native dependency. |
| Per-app audio | Rust N-API addon (WASAPI process loopback / PipeWire) | Chromium cannot capture one application's audio; the OS can. |
| Global hotkeys | `uiohook-napi` (+ XDG Global Shortcuts portal on Wayland) | Passive observation, so a hotkey does not steal the keystroke from the focused app. |
| Rich text | **TipTap 3** (ProseMirror) | Mentions, pasting behaviour and markdown-on-type in the composer, with a document model instead of a `contenteditable` guess. |
| Chat rendering | `simple-markdown`, `highlight.js`, `mermaid`, `unicode-emoji-json` | Small, synchronous, no remote fetches. |
| Charts | `uPlot` | Thousands of points at 60 fps in the stream debug panel with a tiny footprint. |
| Animation | **Motion** | Spring and layout animation with per-category opt-outs and OS reduced-motion support. |
| Activities transport | **WebTransport** (HTTP/3) | Unordered, unreliable datagrams for volatile state *and* reliable streams for authoritative state over one connection, with `serverCertificateHashes` so a self-hosted node needs no CA. |
| Packaging | NSIS, dmg, AppImage/deb/snap, **Nix flake** | Covers the three desktops plus reproducible builds for Nix users. |
| Updates | `electron-updater` against GitHub Releases | Manual check → download → install, with an opt-out silent check on launch. Nothing downloads unattended. |

## Glossary

| Term | Meaning |
| ---- | ------- |
| **Backend** | The REST + event-socket server. The authority on everything non-media. |
| **Node** / **voice node** | One SFU process. Serves `/voice`, routes RTP, runs the MLS delivery service. |
| **SFU** | Selective Forwarding Unit: forwards each sender's stream to receivers without decoding or mixing. |
| **Soup layer** | [`src/renderer/src/lib/soup/`](../../src/renderer/src/lib/soup/) — the mediasoup-client driver plus the pure protocol module. |
| **Source** | Something a client sends: `Microphone`, `Webcam`, `Stream` (screen video), `StreamAudio`. A mediasoup *producer*. |
| **Sink** | Something a client receives: one remote source. A mediasoup *consumer*. |
| **LocalId** | A `u32` the client picks for its own transport/source/sink. Monotonic per socket, never reused. |
| **NodeId** | `"<session>:<local>"` — how the server names *another* client's source. Only ever echoed back, never constructed. |
| **Snowflake** | A server-generated id (client, channel, message), carried as a JSON string. |
| **Ticket** | A single-use, 30-second credential minted by the backend to open a voice socket or a room session. |
| **Stream key** | An opaque public string naming one screen share. Issued by the backend (op 12) and required on the source and on every sink. |
| **Lease** | The authorisation to publish a stream or to watch one. The node refuses unleased sources and sinks with `Denied`. |
| **View role** | `focused` / `grid` / `thumbnail` / `hidden` — how the grid is currently showing a stream, which determines the SVC layers requested. |
| **Epoch** | An MLS group generation. Membership changes advance it; keys are derived per epoch. |
| **kid** | Key id — identifies which sending key a frame was encrypted under. |
| **Sidecar** | `pylon-media-host`, the native media engine child process. |
| **Activity / room** | A shared surface (whiteboard, game, watch-together) and its server-authoritative session. |

---

Next: [Protocols & API](03-protocols-and-api.md) — every wire format in detail.
