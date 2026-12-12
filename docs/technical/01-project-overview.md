# 1. Project Overview

> **In one sentence:** Pylon is a self-hosted desktop client for voice, video,
> screen sharing and text chat — a Discord-shaped experience that an individual
> or a small group can run on their own server, with end-to-end encrypted media
> and screen shares good enough to read code off.

---

## 1.1 The problem

Group voice and screen sharing for small circles of friends, study groups and
small teams is dominated by a handful of hosted products. They work, but they
share a set of properties that a self-hoster finds objectionable:

| Problem | What it looks like in practice |
| ------- | ------------------------------ |
| **Quality is the paywall** | Screen sharing above 720p30 — the threshold where text stops being readable — is a subscription feature on the dominant products. The hardware encoder that could do better is already in the user's machine. |
| **No ownership of the room** | The server, the roster, the message history and the moderation policy belong to a company. An account ban or a product decision takes the community with it. |
| **Server-side access to media** | Conventional SFU-based products decrypt media at the server; the operator is in a position to listen. "Trust us" is the only guarantee on offer. |
| **Monetised surface** | Store fronts, subscription upsells, telemetry, and ads adjacent to a private conversation. |
| **Resource cost** | Heavyweight clients that idle at hundreds of megabytes and throttle their own timers when backgrounded, which breaks voice-activity detection and push-to-talk. |

The alternatives at the other end — TeamSpeak, Mumble — give you ownership and
efficiency, but stop at voice: no modern screen sharing, no video, and no chat
feature set anyone would describe as contemporary.

**The gap Pylon targets:** the ownership and efficiency of the self-hosted
tools, with the feature set and polish of the hosted ones, plus two things
neither side offers — *end-to-end encrypted media* and *screen shares that
preserve detail at 1080p60*.

## 1.2 Goals

These are the goals the project was actually built against; each one is
traceable to concrete architecture later in these documents.

1. **Self-hosted, multi-server.** No central directory, no sign-up with a third
   party. The client keeps a bookmark list of servers (`ip:port`), each with its
   own identity and credentials, and every endpoint is built from the active
   host at call time — never a compile-time constant.
   → [Sessions, bookmarks and credentials](05-client-internals.md#54-sessions-bookmarks-and-credentials)
2. **Voice that holds up.** Low latency, noise suppression, a working voice gate,
   per-speaker volume control, and state (mute / deafen / speaking) that is
   correct on every client, including after a network drop.
   → [The voice path](04-media-pipeline.md#42-the-voice-path)
3. **Screen sharing that preserves detail.** 1080p60 with sharp text, AV1/H264
   with hardware encoding, and a deliberate choice between *detail* and *motion*
   when the link cannot carry both.
   → [Screen sharing: two paths](04-media-pipeline.md#44-screen-sharing-two-paths)
4. **Bandwidth proportional to attention.** A ten-person channel with six live
   streams must not cost ten downstreams. Nothing is consumed until the viewer
   opts in, and what is consumed is sized to how the viewer is looking at it.
   → [Bandwidth rationing by view role](04-media-pipeline.md#46-bandwidth-rationing-by-view-role)
5. **End-to-end encrypted media, mandatory.** The SFU forwards ciphertext it
   cannot read. Not a toggle, not a premium tier: there is no code path that
   joins voice unencrypted in a packaged build.
   → [End-to-end encryption](04-media-pipeline.md#48-end-to-end-encryption)
6. **A real desktop application.** Frameless window with custom chrome, tray
   integration, global hotkeys, OS notifications, native save dialogs,
   window-state retention, launch-on-startup, auto-update — and timers that keep
   running when the window is hidden.
   → [OS integration](05-client-internals.md#57-os-integration)
7. **Survivable connections.** A laptop that sleeps, a Wi-Fi handover or a
   backend restart must not require a relaunch, a re-login, or a manual rejoin.
   Both sockets recover; voice re-establishes; the UI says what is happening.
   → [Connection lifecycles and recovery](03-protocols-and-api.md#36-connection-lifecycles-and-recovery)
8. **Comprehensible under maintenance.** Two developers, no QA department.
   Protocol and policy logic lives in pure modules with self-checks that run on
   plain Node; design rationale lives in file headers next to the code it
   explains.
   → [Testing strategy](06-build-test-release.md#64-testing-strategy)

## 1.3 Non-goals

Stating these is as important as the goals — several architectural decisions only
make sense in light of what was deliberately left out.

- **Not a federated network.** A server is an island. There is no cross-server
  identity, no friend graph spanning hosts, no global search. A user id is only
  meaningful within one host, which is why per-user client state (saved volumes,
  read cursors) is scoped by host.
- **Not a mobile or web client.** The client assumes a desktop OS: hardware
  encoders, process-loopback audio capture, OS-wide key hooks, a tray, a sidecar
  process. The architecture leans on all of it.
- **Not a plugin platform.** Activities (the in-app games and shared surfaces)
  are a fixed, first-party set shipped with the client and sandboxed anyway. No
  third-party extension API, no remote code execution.
- **Not infinitely scalable.** The design target is tens of concurrent users per
  server, not thousands. One voice node per server is the normal deployment.
- **Not a hosted product.** There is no account system, billing, directory
  service or telemetry pipeline, and no component that phones home. Apart from
  the chosen server, the client contacts exactly two kinds of external endpoint,
  both of them visible: the GitHub release feed when an update check runs, and
  whatever host a chat embed points at when that embed is displayed (an image
  URL, or a YouTube frame).

## 1.4 Design principles

Five rules the codebase actually follows, each with an observable consequence.

**1. One owner per piece of state.**
Every piece of state has exactly one module that may change it. Tokens live in
the Electron main process and nowhere else — the renderer never holds one. The
roster is owned by the event socket's dispatch handler and is never patched
optimistically. Voice media state is owned by the soup layer. Where a second
window needs the same state, it gets it by message, not by keeping its own copy.
*Consequence:* no "two sources of truth" bugs, and a reconnect always has an
obvious authority to resync from.

**2. The server is authoritative; the client is a cache with opinions.**
Permission checks are mirrored client-side only to grey out menu items. Presence
is not applied optimistically — the server echoes it back, and the echo is the
truth, because another device on the same account may win the race. A voice-state
send carries the *full desired state*, not a delta, so a lost frame cannot leave
the two sides disagreeing.
*Consequence:* the client can be wrong without being broken.

**3. Separate planes by lifetime, not by feature.**
Request/response goes over REST. Long-lived, account-wide state goes over the
event socket, which resumes. Media signalling goes over a voice socket whose
lifetime is the voice session and which can be torn down and rebuilt without
touching chat. Activity rooms get their own transport entirely.
*Consequence:* a voice failure never drops chat; a chat reconnect never
interrupts a screen share.

**4. Push the expensive work out of Chromium.**
Chromium's capture and encode path is convenient and mediocre: no per-app audio,
no control over encoder presets, and adaptation that trades away resolution
first. So the hard media work moved into native Rust processes — a loopback audio
capture addon and a full WebRTC-sending media engine sidecar — while Chromium
remains the fallback path for both.
*Consequence:* two code paths to maintain, and quality the browser path cannot
reach.

**5. Pure logic, impure edges.**
Protocol encoding, state reducers, layout maths, recovery policy, permission
arithmetic and wire framing are pure functions in modules with no DOM, Electron
or mediasoup imports. The impure shells (sockets, `AudioContext`s, React
effects) inject their collaborators. 85 self-check files exercise the pure half
under `node --test` with no browser and no framework.
*Consequence:* the parts most likely to be wrong are the parts that are cheapest
to test.

## 1.5 How the goals became architecture

A compressed map from goal to mechanism — the detail is in documents 2–6.

```mermaid
flowchart LR
  subgraph Goals
    G1["Self-hosted,<br/>multi-server"]
    G2["Voice that<br/>holds up"]
    G3["Detail-preserving<br/>screen share"]
    G4["Bandwidth follows<br/>attention"]
    G5[Mandatory E2EE]
    G6[Real desktop app]
    G7["Survivable<br/>connections"]
    G8[Maintainable by two]
  end
  subgraph Mechanisms
    M1["Host-relative endpoints<br/>plus encrypted bookmarks<br/>(serverConfig.js)"]
    M2["Web Audio mic chain:<br/>RNNoise and level gate,<br/>per-peer GainNodes"]
    M3["Rust media-engine sidecar:<br/>hardware AV1/H264,<br/>size ladder, str0m WebRTC"]
    M4["Opt-in watch plus view roles<br/>driving preferred-layer<br/>requests and server pause"]
    M5["MLS group per channel<br/>plus per-frame AEAD in a<br/>Worker; SFU sees ciphertext"]
    M6["Electron main: tray, uiohook,<br/>portals, notifications,<br/>background throttling off"]
    M7["Resumable event socket,<br/>rebuildable voice socket,<br/>rotating token pair in main"]
    M8["Pure modules, 85 node:test<br/>self-checks, rationale in<br/>file headers"]
  end
  G1 --> M1
  G2 --> M2
  G3 --> M3
  G4 --> M4
  G5 --> M5
  G6 --> M6
  G7 --> M7
  G8 --> M8
```

## 1.6 Development timeline

Reconstructed from the repository's history: 72 commits on `main`, 14 release
tags in this clone (`v0.0.1`–`v0.1.4`) plus the `0.1.5`–`0.1.7` releases that
followed, two primary contributors, June–December 2026.

### Phase 0 — Proof of transport (June 4–7, 2026)

The first week answered one question: can an Electron renderer hold a
mediasoup-client session against the backend and carry two-way audio?

- `initial commit` — Electron + React + Vite scaffold.
- `soup client integration - auth and prod. transport working` — the first
  authenticated send transport.
- `Audio communication working`, then `two way audio functioning, skip
  consuming own producer` — the first real call.
- `experimental audio settings added`, `testing bitrate settings` — the first
  encoder-policy experiments.

### Phase 1 — Becoming an application (June 11 – July 14, 2026)

Everything that turns a transport into a product: UI, screen sharing, multiple
servers, packaging, CI.

| Date | Milestone |
| ---- | --------- |
| Jun 11 | UI/settings overhaul; Electron packaging fixed (PRs #2, #3) |
| Jun 14 | Screen-share **source picker** with live thumbnails (#5) |
| Jun 16 | **Server browser** (multi-server bookmarks) and webcam streams (#6) |
| Jun 19 | Chat/stream **tab view**; resolution ladder trimmed to what the encoder could actually sustain (#7) |
| Jun 20 | **GitHub Actions** build workflow (#8, #10); notification sounds, connectivity upgrades, markdown and code blocks in chat (#9) |
| Jul 10 | "Massive UI overhaul, addition of many features, v0.1 near ready" (#14) |
| Jul 13 | Video streaming hardened; **scroll-to-zoom with minimap**; an over-engineering audit that deleted unused files and shrank speculative abstractions |
| **Jul 14** | **`v0.0.1`** — first tagged release |

### Phase 2 — Release cadence (July 16 – September 7, 2026)

Nine releases in eight weeks, each small and shippable.

| Tag | Date | Theme |
| --- | ---- | ----- |
| `v0.0.2`–`v0.0.4` | Jul 16–17 | Registration page, theme styling, notification-sound previews, `esc` navigation (#19, #20, #21) |
| `v0.0.5`–`v0.0.7` | Jul 19–21 | Release-pipeline fixes, incremental UI work (#24, #26, #28, #30) |
| `v0.0.8`–`v0.0.9` | Jul 25 | Video-grid controls, theatre mode, release-asset hygiene (#32, #35) |
| `v0.1.0` | Jul 29 | First `0.1` line (#37); GitHub Pages site (#40) |
| `v0.1.1`–`v0.1.3` | Aug 7–18 | Channel moves no longer disconnect clients; screen share survives Chromium fullscreen; icon cropping; links in channel descriptions (#41, #44, #45) |
| `v0.1.4` | Sep 7 | Codec selection under advanced stream settings; chat reliably opens at the newest message (#47, #48) |

### Phase 3 — The protocol rewrite (September – November 3, 2026)

The largest single change in the project's history: **PR #53, "Implement idle
timer, audio fixes, tab layout, and backend protocol rewrite"** (`0.1.5`).

The original signalling was a thin wrapper over mediasoup's own vocabulary. It
was replaced with a **versioned protocol of the project's own**, designed around
four properties the original lacked:

- **Client-chosen local ids.** Transports, sources and sinks are `u32` ids the
  client picks and never reuses, instead of server-issued strings. A reply can be
  matched to its request without a round trip of id discovery.
- **A real request/answer matcher.** Every request has a defined answer or error,
  and `Sync` establishes a barrier ("everything sent before this is handled"),
  which is what makes reconnection reconciliation tractable.
- **Resumable voice sessions.** A rotating resume token plus a per-session
  sequence number, so a dropped voice socket continues its event stream rather
  than rebuilding the world.
- **Snapshot plus delta channel state.** One `Channel` snapshot, then
  `ClientsJoined` / `SourcesAdded` / `SourceReplaced` / `Closed` deltas, with
  stream authorisation moved onto the event socket as a lease.

The same release brought the **browser-style tab and pane shell**, auto-idle
presence, and a round of audio fixes.
[`soup/protocol.js`](../../src/renderer/src/lib/soup/protocol.js) (1,715 lines)
and its 1,916-line self-check are the artefacts of this phase.

### Phase 4 — Native media and encryption (November 4–30, 2026)

| Date | Milestone |
| ---- | --------- |
| Nov 25 | **`v0.1.6`** — the **native media engine** (#55): a Rust sidecar (`pylon-media-host`) that captures, encodes on the GPU and sends WebRTC directly via a fork of [`str0m`](https://github.com/algesten/str0m), bypassing Chromium entirely. Smooth 1080p60, a size ladder for motion content, compositor-clocked frame timing, Windows priority and wait-loop tuning. Also: multi-window state fixes, mermaid diagrams in chat, click-to-watch streams. |
| Nov 30 | **`v0.1.7`** — Linux support for the native encoder; OS notifications; minimised layers for unwatched streams; the mic chain rebuilt so the live chain and the settings meter come from one shared module; TipTap rich-text composer; Electron 45. |

End-to-end encryption belongs to this period as well: the `pylon-e2ee` crate
(OpenMLS plus per-frame AEAD) is wired in as a WASM worker on the client and as
the delivery service on the node, and voice becomes encrypt-only.

### Phase 5 — Activities and polish (December 2026, `0.1.8` in progress)

- **Activities**: server-authoritative shared rooms over **WebTransport**, with
  ten first-party surfaces (whiteboard, watch-together, chess, UNO, poker,
  blackjack, codewords, Lucky Seven, Connect 4, tic-tac-toe) running in
  sandboxed iframes.
- **H264 High plus preferred-codec step-down** on both share paths, mid-session
  codec switching, and VCN / Quick Sync preset tuning.
- Attachment editing, long pastes converted to text files, mermaid preview
  windows, optional stream attenuation (ducking), per-window-manager title-bar
  behaviour, Hyprland transparency fixes, right-click DM calls.

```mermaid
timeline
  title Pylon release history
  section Proof of transport
    Jun 2026 : First commit : Two-way audio over mediasoup
  section Becoming an application
    Jun 2026 : Source picker : Server browser : CI builds
    Jul 2026 : v0.0.1 first tag : Stream zoom and minimap
  section Release cadence
    Jul 2026 : v0.0.2 to v0.1.0 (nine releases)
    Aug 2026 : v0.1.1 to v0.1.3 stability
    Sep 2026 : v0.1.4 codec selection
  section Protocol rewrite
    Nov 2026 : v0.1.5 voice protocol v2 : Tab and pane shell : Auto-idle
  section Native media and E2EE
    Nov 2026 : v0.1.6 native media engine : v0.1.7 Linux encoder and MLS E2EE
  section Activities
    Dec 2026 : 0.1.8 activity rooms over WebTransport : H264 High step-down
```

## 1.7 What the system accomplishes

### Capability

- **Voice** for a channel of users over an SFU, with RNNoise suppression, a level
  gate, per-peer volume and mute overrides (boostable past 100%), server-side
  mute and deafen, output-device selection, global hotkeys that observe rather
  than consume the keystroke, and a tray icon that reflects live mic state.
- **Screen share and webcam** at up to 1440p, 30 or 60 fps, with AV1 / H264 High
  / H264 selection and automatic step-down, a *Detail vs Motion* degradation
  policy, per-app or system screen-share audio captured outside Chromium, zoom
  with drag-pan and a minimap, a pop-out window, and a live WebRTC statistics
  panel with guide lines for the values that matter.
- **Text chat** with markdown, syntax highlighting, mermaid diagrams, emoji and
  reactions, replies, mentions, editable attachments, image and video viewers,
  link embeds, typing indicators, read-state synchronised across devices, and
  history pagination.
- **Direct messages and calls**, presence with custom status and auto-idle, a
  notification inbox, OS notifications, and a server activity log.
- **Moderation and structure**: roles with 64-bit permission bitflags,
  per-channel allow/deny overwrites, kicks, timed bans, invite codes with
  `pylon://` deep links, admin-issued recovery codes, vanity groups, and
  drag-to-reorder channels.
- **Activities**: ten shared, server-authoritative surfaces that run in a
  sandboxed frame with no network access of their own.
- **Shell**: ten themes, transparency/Acrylic, gradient and shadow controls,
  per-category animation toggles that respect OS reduced-motion, cozy/compact
  message density, configurable UI sounds, a two-pane tab shell with preview
  tabs, and in-app updates.

### Engineering outcomes

| Property | Result |
| -------- | ------ |
| Media privacy | Every media frame is AEAD-encrypted under an MLS group key the server never holds. E2EE cannot be switched off in a packaged build. |
| Idle stream cost | A stream nobody watches costs **zero bytes**: consumers start server-paused and are unpaused only on an explicit watch. |
| Attention-proportional bandwidth | Focused / grid / thumbnail / hidden view roles map to concrete SVC layer requests, so a nine-tile grid costs a fraction of nine full streams. |
| Share quality | 1080p60 with hardware AV1/H264 through the native engine, with a ladder that degrades size before frame rate for motion content and frame rate before size for detail content. |
| Reconnection | The event socket resumes with event replay; voice rebuilds (ticket → identify → transports → republish) with backoff and jitter; the token pair rotates in the main process on a timer, serialised so a single-use refresh token is never spent twice. |
| Cross-platform | Windows (NSIS), macOS (dmg), Linux (AppImage, deb, snap, Nix flake), all built in CI on every pull request, including a packaged-sidecar smoke test. |
| Code volume | ~90k lines of JS/JSX under `src/` (of which ~28k is activity bundles and ~21k is self-checks), ~24k lines of CSS, ~24k lines of first-party Rust across three native modules. |
| Verification | 85 self-check files under `node --test`, no framework, no fixtures, no browser — covering protocol encoding and matching, recovery policy, permission arithmetic, layout maths, wire framing and reducers. |

### Engineering themes

- Designing and versioning a **realtime signalling protocol** (local ids,
  request/answer matching, barriers, snapshot/delta state, resume semantics, a
  close-code taxonomy) rather than consuming someone else's.
- **WebRTC below the convenience API**: SFU topology, simulcast and temporal SVC
  layer selection, ICE and DTLS lifecycle, jitter-buffer and concealment
  metrics, and a second sending implementation written against a sans-IO Rust
  stack.
- **Applied cryptography integration**: MLS group membership, epoch barriers,
  key retirement, replay windows, AEAD with associated-data binding, and key
  material confined to a Worker and never logged.
- **Cross-process, cross-language systems work**: Electron main/renderer
  isolation, a JSON-line sidecar protocol, N-API addons, WASM, AudioWorklets,
  and platform APIs (WASAPI loopback, PipeWire, XDG portals, MMCSS).
- **Pragmatic engineering under constraint**: two developers, no QA, a release
  every couple of weeks, and a testing strategy aimed at the logic most likely to
  be wrong instead of at a coverage number.

---

Next: [System Architecture](02-system-architecture.md) — the topology, the four
planes, and the process model.
