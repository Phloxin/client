# 4. Media Pipeline

This is where the project's engineering mass sits: capture, processing,
encoding, encryption, transport, decryption, decoding, playback — twice over for
video, because there are two sending implementations.

**Source-of-truth files**

| Concern | File |
| ------- | ---- |
| Voice session driver | [`lib/soup/index.js`](../../src/renderer/src/lib/soup/index.js) |
| Mic capture and chain | [`lib/soup/localAudio.js`](../../src/renderer/src/lib/soup/localAudio.js), [`lib/micGraph.js`](../../src/renderer/src/lib/micGraph.js), [`lib/levelActivity.js`](../../src/renderer/src/lib/levelActivity.js) |
| Opus / capture policy | [`lib/micAudioProfile.js`](../../src/renderer/src/lib/micAudioProfile.js) |
| Playback graph | [`lib/soup/playback.js`](../../src/renderer/src/lib/soup/playback.js), [`lib/streamAttenuation.js`](../../src/renderer/src/lib/streamAttenuation.js) |
| Screen share (Chromium) | [`lib/soup/screenShare.js`](../../src/renderer/src/lib/soup/screenShare.js), [`lib/screenVideoProfile.js`](../../src/renderer/src/lib/screenVideoProfile.js) |
| Screen share (native) | [`lib/soup/nativeShare.js`](../../src/renderer/src/lib/soup/nativeShare.js), [`main/mediaEngine.js`](../../src/main/mediaEngine.js), [`native/media-engine/PROTOCOL.md`](../../native/media-engine/PROTOCOL.md) |
| Codec ladder | [`lib/soup/nativeCodec.js`](../../src/renderer/src/lib/soup/nativeCodec.js) |
| Screen-share audio | [`lib/screenAudio.js`](../../src/renderer/src/lib/screenAudio.js), [`native/audio-capture/`](../../native/audio-capture/) |
| E2EE | [`lib/e2ee/index.js`](../../src/renderer/src/lib/e2ee/index.js), [`lib/e2ee/worker.js`](../../src/renderer/src/lib/e2ee/worker.js), the `pylon-e2ee` crate |
| Stats | [`lib/streamStats.js`](../../src/renderer/src/lib/streamStats.js), [`components/StreamDebugPanel.jsx`](../../src/renderer/src/components/StreamDebugPanel.jsx) |

---

## 4.1 The SFU model

Pylon uses a **Selective Forwarding Unit**, not a mesh and not a mixer.

```mermaid
flowchart LR
  subgraph Mesh["Full mesh — rejected"]
    A1((A)) --- B1((B))
    A1 --- C1((C))
    A1 --- D1((D))
    B1 --- C1
    B1 --- D1
    C1 --- D1
  end
  subgraph SFU["SFU — chosen"]
    A2((A)) --> S{{Node}}
    B2((B)) --> S
    C2((C)) --> S
    D2((D)) --> S
    S --> A2
    S --> B2
    S --> C2
    S --> D2
  end
```

| Topology | Uplinks per sender | Server CPU | Can it be E2EE? | Verdict |
| -------- | ------------------ | ---------- | --------------- | ------- |
| Full mesh | n−1 — a 1080p60 share would need six uplinks in a 7-person channel | none | yes | Uplink-infeasible for screen sharing |
| MCU (mixing) | 1 | high — decode + re-encode every stream | **no** — mixing requires plaintext | Rejected: incompatible with E2EE |
| **SFU (forwarding)** | **1** | low — route packets, never decode | **yes** | Chosen |

The SFU property that makes E2EE possible is that it *routes without decoding*.
It reads RTP headers and the few codec bytes it needs for keyframe and dimension
detection; the payload can be ciphertext it has never been able to read. That is
exactly what the frame format preserves ([§4.8](#48-end-to-end-encryption)).

The client side of this is `mediasoup-client`: it keeps the SDP munging, ICE/DTLS
transport handling and layer selection, while the signalling that drives it is
the project's own protocol ([§3.4](03-protocols-and-api.md#34-the-voice-socket-voice)).

## 4.2 The voice path

### Capture → encode

```mermaid
flowchart LR
  MIC["getUserMedia<br/>micConstraints()"] --> SRC["MediaStreamSource"]
  SRC --> FOLD["Voice input<br/>(mono fold, or stereo for Hi-Fi)"]
  FOLD --> RNN["RNNoise AudioWorklet<br/>(pooled nodes)"]
  RNN --> LVL(["level<br/>read point"])
  RNN --> GATE["Level gate<br/>(threshold, hysteresis)"]
  GATE --> OUT(["output<br/>read point"])
  OUT --> DEST["MediaStreamDestination"]
  DEST --> PROD["producer: Opus<br/>(profile-driven)"]
  PROD --> XF["E2EE send transform"]
  XF --> RTP["SRTP → node"]
  LVL -.-> METER["Settings meter<br/>+ gate decision"]
  OUT -.-> RING["Speaking ring,<br/>muted warning,<br/>auto-idle, Test Mic"]
```

**Two read points, one graph.** The graph is built in exactly one place
([`micGraph.js`](../../src/renderer/src/lib/micGraph.js)) and exposes two taps:

- `level` — *after* suppression, *before* the gate. This is what the gate
  decides on and what the settings bar displays, so the bar shows the signal the
  gate is judging.
- `output` — the last node before the encoder. This is what is actually sent, so
  the speaking ring, the "you are muted" warning, auto-idle and Test Mic all read
  here.

Before `0.1.7` the live chain and the settings meter were built separately and
drifted; now one module builds both, and `micGraph.js` takes its collaborators as
arguments so `node --test` can verify the wiring with no browser at all.

**Opus profiles** ([`micAudioProfile.js`](../../src/renderer/src/lib/micAudioProfile.js)):

| Profile | Bitrate | DTX | Stereo | Browser DSP | Rationale |
| ------- | ------- | --- | ------ | ----------- | --------- |
| `speech` (default) | 96 kbps, 48 kHz, FEC + NACK, ptime 20 | on | no | user's AEC/NS/AGC toggles | Speech-optimised; DTX saves bandwidth during silence |
| `hifi` ("Hi-Fi Voice") | **128 kbps** stereo fullband, FEC + NACK | **off** | **yes** | **all off** | TeamSpeak "Opus Music" parity |

The Hi-Fi profile encodes two non-obvious facts about libwebrtc:

1. Opus' music mode (`OPUS_APPLICATION_AUDIO`) is only selected for a **stereo**
   track — so "hi-fi" must capture and keep stereo all the way to the encoder,
   not just raise the bitrate.
2. The browser's voice DSP (AEC / NS / AGC) is speech-tuned: it collapses the
   stereo image and pumps on music. Hi-Fi therefore disables it wholesale, while
   every other profile leaves the user's own toggles alone.

The same 128 kbps ceiling is shared with screen-share audio, because captured
app/system audio is the same problem — one constant, so the two cannot silently
diverge.

**Capture identity.** Chromium binds audio processing to the *shared capture
source for a device*, not to a track. So two settings objects with identical
constraints can share one open capture, and two that differ cannot — which is
why `micConstraints()` is also the definition of "a different capture", and why
changing a processing toggle triggers a release-then-reopen rather than a
parameter tweak. `micRepublishScope.js` classifies every settings change into
*nothing*, *reconfigure*, or *full republish*, so flipping a volume slider does
not renegotiate a producer.

**RNNoise** runs in an AudioWorklet from
`@sapphi-red/web-noise-suppressor` (WASM, SIMD build when available). The WASM
binary is fetched once and reused across `AudioContext`s, and worklet nodes come
from a pool — a leak here was a real bug (`0.1.7`: "fix rnnoise node leak; fix
voice meter graph no longer showing up after a while").

### Transport → playback

```mermaid
flowchart LR
  RTP["SRTP from node"] --> XF["E2EE receive transform<br/>(per-consumer)"]
  XF --> DEC["Opus decoder"]
  DEC --> MS["MediaStream per peer"]
  MS --> GN["GainNode per peer<br/>(volume, can exceed 1.0)"]
  GN --> DUCK["Attenuation / ducking"]
  DUCK --> MASTER["Master gain"]
  MASTER --> CTX["Shared playback AudioContext<br/>(sinkId = chosen output device)"]
  CTX --> SPK["Speakers"]
```

Remote audio goes through a **shared `AudioContext`** with one `GainNode` per
peer rather than one `<audio>` element per peer, for one concrete reason: an
`HTMLAudioElement`'s `volume` is capped at `1.0`, so a quiet speaker could never
be boosted. A `GainNode` can go past unity, so "set this person to 150%" is
expressible. Per-peer volume and mute overrides are persisted **scoped by server
host**, because a user id is only unique within one server.

Also in the playback path:

- **Output device selection** via `sinkId`, applied to the shared context.
- **Stream attenuation** (optional ducking): when someone is speaking, a live
  stream's audio is ramped down and back up on a computed ramp plan rather than
  stepped, so it does not click.
- **Only the focused stream's audio plays**, with its own volume and mute — a
  grid of six shares does not produce six overlapping soundtracks.

### Voice state, speaking and mute

Three different concepts, deliberately carried on three different mechanisms:

| Concept | Mechanism | Why |
| ------- | --------- | --- |
| Self mute / deafen / channel | Event socket **op 5**, always the **full desired state** | It is account-wide state, visible to everyone, and must survive a lost frame: a mute toggle must never drop the channel, and a channel move must never reset mute. A merged local ref produces the full triple on every send. |
| Speaking | Voice socket `SetSpeaking { flags }` → `Speakers` event | High frequency, only interesting to the people in the channel, and worthless after the fact. It belongs on the media plane. |
| Source pause (webcam/stream) | Voice socket `SetSourcePaused` | A property of one source, not of the client. A `Microphone` pause is explicitly refused (`NotSupported`) — mute is op 5, and allowing both would create two sources of truth for one fact. |

That last row is principle 1 ([one owner per piece of state](01-project-overview.md#14-design-principles)) enforced *by the protocol*, not by convention.

## 4.3 Video: what gets sent

| Source type | Codec preference | Layering | Notes |
| ----------- | ---------------- | -------- | ----- |
| `Stream` (screen video) | AV1 → VP9 → H264 High → H264 → VP8 on the Chromium path; H264 High → H264 (AV1 on request) on the native path | **One spatial layer + temporal SVC** (`L1T3`, degrading `L1T2` → plain) | A single full-resolution encoding with a resolution-scaled bitrate ceiling keeps text sharp instead of splitting bits across spatial tiers nobody asked for. |
| `StreamAudio` | Opus, 128 kbps stereo | — | Captured app or system audio; same ceiling as Hi-Fi voice. |
| `Webcam` | H264 preferred (usually hardware) | SVC or two-encoding simulcast | A camera at 720p has spatial tiers worth having. |
| `Microphone` | Opus per profile | — | |

**Why temporal SVC and not spatial simulcast for screens.** A screen share's
value is in its *detail*: 1080p text at 30 fps is useful, 540p text at 60 fps is
not. Temporal SVC (`L1T3`) lets a receiver take every frame, every second frame
or every fourth frame of **one full-resolution encoding** — so a thumbnail costs
a fraction of the bitrate without the encoder ever spending bits on a smaller
copy. The choice is documented in
[`screenShare.js`](../../src/renderer/src/lib/soup/screenShare.js) alongside the
rung state machine (`L1T3 → L1T2 → plain`), which exists because MediaFoundation
rejects `scalabilityMode` on its screen encoder — so the ladder has to degrade
gracefully rather than fail.

**Bitrate policy** ([`screenVideoProfile.js`](../../src/renderer/src/lib/screenVideoProfile.js))
is a pure function of resolution, frame rate, codec and the optimise choice:

```
base          = 8 Mbps at 1080p30
pixelFactor   = pixels / (1920 × 1080)      → clamped to [5, 12] Mbps
frameRate     = max(1, fps / 30)            → 60 fps gets double, so bits/frame hold
motion        = 1.05 when optimising for motion
codec         = H264 × 1.2, VP9 × 1.08, AV1 × 1.0   (H264 needs more bits for the same quality)
ceiling       = round(base × pixel × frameRate × motion × codec) → capped at 20 Mbps
startBitrate  = half the ceiling, clamped to [2.5, 8] Mbps
```

Two deliberate choices in there:

- The frame-rate factor means **60 fps is not punished**. Without it, doubling
  the frame rate halves the bits per frame and the picture falls apart exactly
  when motion needs it most.
- The 20 Mbps cap exists because the SFU caps the aggregate producer transport at
  25 Mbps; leaving 5 Mbps covers audio and retransmission bursts.
- These are **congestion-control ceilings, not targets**. WebRTC sends below
  them on a constrained link; the ceiling only stops it from over-sending.

The old failure mode this replaced was the "2.5 Mbps crawl": a 1080p60 share
would start at Chromium's conservative default and ramp so slowly that the first
thirty seconds were mush. Starting at half the ceiling fixed it without being
reckless for viewers on thin links.

**Detail vs Motion** is surfaced to the user and maps to one WebRTC knob plus one
engine behaviour:

| Choice | `degradationPreference` | Under load, what gives first | For |
| ------ | ----------------------- | ---------------------------- | --- |
| **Detail** | `maintain-resolution` | frame rate | Code, documents, art |
| **Motion** | `maintain-framerate` | resolution (the native engine walks a 1080p → 720p → 540p size ladder, padding the sustain rate toward what the next size needs) | Games, video |

## 4.4 Screen sharing: two paths

```mermaid
flowchart TB
  P["User picks a source"] --> Q{"Native share<br/>configured and<br/>sidecar present?"}
  Q -->|yes| N["<b>Native path</b><br/>pylon-media-host"]
  Q -->|no| C["<b>Chromium path</b><br/>getDisplayMedia"]
  N -->|"fails mid-share"| C
  subgraph NativeDetail["Native path"]
    N1["capture: Windows Graphics Capture<br/>or the PipeWire portal"] --> N2["GPU encode via libavcodec<br/>NVENC · Quick Sync · VAAPI"]
    N2 --> N3["E2EE seal with the engine's own kid"]
    N3 --> N4["str0m: RTP + DTLS/SRTP<br/>on its own transport"]
  end
  subgraph ChromiumDetail["Chromium path"]
    C1["getDisplayMedia with the chosen source"] --> C2["Chromium encoder<br/>(hardware where available)"]
    C2 --> C3["E2EE RTCRtpScriptTransform"]
    C3 --> C4["mediasoup producer on the send transport"]
  end
  N --> NativeDetail
  C --> ChromiumDetail
```

The native path exists on **Windows and Wayland** (the setting's row only
appears there, and only when a sidecar binary is staged); macOS and X11 use the
Chromium path. A screen-share pixel therefore has two possible journeys, and the
client treats the Chromium one as the floor it can always fall back to.

### Why a second path exists

| Limitation of the Chromium path | What the native engine does instead |
| ------------------------------- | ----------------------------------- |
| No control over encoder presets or rate control | Opens libavcodec directly with tuned options (`low_power` for Quick Sync's fixed-function encoder, `compression_level` for VCN/radeonsi, `preset=fast` for Quick Sync), all overridable with `PYLON_MEDIA_ENCODER_OPTIONS` |
| Frame timing from Chromium's own clock, with no visibility into capture pacing | Frames timed by **the compositor's clock** (PipeWire `pts` on Linux, `SystemRelativeTime` on Windows), and the inter-frame time reported in the statistics |
| No say in thread priority — a busy game starves the capture | On Windows, priority without elevation (`PYLON_MEDIA_PRIORITY`): process class above normal, media threads in MMCSS, GPU thread priority, GPU scheduling class |
| A sleep-based send loop that jitters | A send loop that waits on the socket's read event plus a high-resolution timer (`PYLON_MEDIA_WAIT`) |
| Capture update interval fixed by Windows (~16 ms observed) | Tunable (`PYLON_MEDIA_MIN_UPDATE_MS`), with the trade-off measured and documented: on a 240 Hz monitor one frame time yields 41–55 of 60 requested frames, `1 ms` gives 60.0 — but on a 60 Hz laptop with integrated graphics, sub-frame intervals cost the *shared application* ~9 fps. The default is one frame time, and the reason is written down. |
| Degradation that drops resolution unpredictably | An explicit size ladder (1080p → 720p → 540p) before frame rate gives way, with a sustain rate that pads toward what the next size needs while degraded |
| Cannot change codec without rebuilding the capture | `set_codec` switches H264 / H264High / AV1 **on the same capture and the same transport**; the new stream replaces the old source atomically on the node |

That last line of the table is the one that shows the architecture paying off: a
mid-session codec change is a `set_codec` to the sidecar plus a `CreateSource`
with `replaces` — peers see `SourceReplaced`, not a share that stopped and
restarted.

### The sidecar protocol

[`native/media-engine/PROTOCOL.md`](../../native/media-engine/PROTOCOL.md) (725
lines) defines it: one JSON object per line on stdio, externally tagged
(`{"open": {…}}`), every sidecar message carrying `t_ms` since start, logs on
stderr only.

```mermaid
sequenceDiagram
  participant H as Host (main process)
  participant S as pylon-media-host
  H->>S: {"hello":{"protocol":1}}
  S-->>H: {"hello":{ sources, codecs, ... }}
  H->>S: {"capture":{"screen":{"restore_token":null}}}
  Note right of S: Wayland: the portal dialog,<br/>for as long as the person takes
  S-->>H: {"capture_ready":{ width, height }}
  H->>S: {"open":{ transport, codec, e2ee key, bitrate }}
  S-->>H: {"opened":{ dtls_parameters, rtp_parameters }}
  Note over H: host does ConnectTransport +<br/>CreateSource with those parameters
  H->>S: {"start":{}}
  S-->>H: {"ice_state":{"state":"checking"}} → "completed"
  S-->>H: {"connected":{...}}
  loop once a second
    S-->>H: {"stats":{...}}
  end
  S-->>H: {"key_frame_request":{...}}
  H->>S: {"key":{...}} on epoch change
  H->>S: {"preview":{ fps, max_width, mode }}
  S-->>H: {"preview":{...}} JPEGs, or {"preview_frame":{...}} every frame
  H->>S: {"close":{}}
  S-->>H: {"closed":{"reason":"close"}} → exit 0
```

Design details worth noting:

- **Capture happens before `open`.** A person may sit in the Wayland portal
  dialog for ten seconds, and the node's stream should not exist before there is
  something to send.
- **ICE and DTLS start as soon as `open` is answered**, so `ice_state` and
  `connected` may arrive before or after `start`. Media flows once both `start`
  has been received *and* the transport is connected.
- **An encoder that fails to open is not fatal.** The sidecar reports
  `encoder_failed` and sends nothing; the host steps the codec down (or closes).
- **Nothing written to a sidecar is ever logged**, because `open` and `key` carry
  the frame key. Preview frames are the sharer's screen: they go only to the
  window that owns the sidecar, and neither the frames nor their dimensions are
  logged.
- **Failure falls back.** If the native share dies once live, `onFailed` fires
  and `screenShare.js` carries the share on through Chromium. The user keeps
  sharing.

The sidecar is also where the `str0m` fork earns its place: a sans-IO WebRTC
implementation can be driven from a plain send loop with the project's own
timing, which is precisely what a dedicated encoder process wants and precisely
what a callback-driven stack would fight.

### Health watchdogs

A native share is monitored from the renderer with three independent timeouts,
because a stuck sidecar looks exactly like a working one from the outside:

| Watchdog | Threshold | Reasoning |
| -------- | --------- | --------- |
| Connect | 10 s | ICE/DTLS should be done long before this |
| ICE disconnected | 5 s | Brief disconnects recover; a sustained one is a failure |
| Stats stall | 5 s | The sidecar sends stats every second once connected; silence means it is hung |

## 4.5 Screen-share audio

Chromium cannot capture one application's audio. The OS can, so a Rust N-API
module does it ([`native/audio-capture/`](../../native/audio-capture/)), hosted
in a utility process so a driver-level fault cannot take the app down.

| Platform | Backend | Modes |
| -------- | ------- | ----- |
| Windows | **WASAPI process loopback** | the shared app only · entire system · system **minus Pylon** · off |
| Linux | **PipeWire** | selected playback app(s) · system mix · off |
| Elsewhere / no backend | Chromium `getDisplayMedia` loopback (Windows only in practice) | on · off |

The capability probe decides what the picker offers, per platform *and* per tab,
so the UI never offers a mode that would silently produce a video-only stream —
a real bug that shipped once and is now specifically prevented.

The PCM path is a small tour of IPC:

```mermaid
flowchart LR
  ADDON["Rust addon<br/>WASAPI / PipeWire"] --> HOST["audioCaptureHost<br/>(utilityProcess)"]
  HOST -->|"MessagePort"| MAIN["Main process"]
  MAIN -->|"MessagePort"| PRE["Preload"]
  PRE -->|"window.postMessage<br/>(ports cannot cross contextBridge)"| PAGE["Renderer"]
  PAGE -->|"port transferred in"| WL["pcm-source-processor<br/>AudioWorklet"]
  WL --> DEST["MediaStreamDestination"]
  DEST --> PROD["StreamAudio producer<br/>(stereo Opus 128 kbps)"]
```

The `window.postMessage` hop exists because a `MessagePort` cannot cross
Electron's `contextBridge`. The worklet module is also force-loaded as a real
same-origin asset (`?url&no-inline`): Vite would otherwise inline a file that
small as a `data:` URL, which the app's own CSP correctly blocks, and Chromium
reports it only as "Unable to load a worklet's module."

## 4.6 Bandwidth rationing by view role

Nothing is consumed until the viewer asks ("watch"), and what is consumed is
sized by how it is being looked at.

```mermaid
flowchart LR
  G["Video grid tells soup<br/>which streams are visible<br/>and which is focused"] --> R["viewRoleFor(consumerId)"]
  R --> F["focused"] --> CF["paused: false<br/>layers: max spatial + max temporal<br/>priority: 2"]
  R --> GR["grid"] --> CG["paused: false<br/>layers: min(1, maxSpatial) + max temporal<br/>priority: 1"]
  R --> TH["thumbnail"] --> CT["paused: false<br/>layers: spatial 0, temporal 0<br/>priority: 1"]
  R --> HI["hidden"] --> CH["<b>paused: true</b><br/>(zero bytes, server side)"]
  CF & CG & CT & CH --> D["sinkConfigChanges(current, desired)"]
  D -->|"only the deltas"| S["ConfigureSink / CreateSink"]
```

| Role | When | Layers requested | Priority |
| ---- | ---- | ---------------- | -------- |
| `focused` | The stream being watched | all available spatial + temporal | 2 (first claim on a short downlink) |
| `grid` | Visible, nothing focused | `min(1, maxSpatial)` + full temporal — a screen share (`L1Tx`) has no spatial tier to drop, so it keeps its one resolution; an SVC camera takes its middle layer | 1 |
| `thumbnail` | Visible in the carousel while something else is focused | spatial 0, temporal 0 — the lowest, lowest-fps layer | 1 |
| `hidden` | Off-screen or not watched | **paused server-side** | — |

Two implementation details that matter more than they look:

- Video consumers are created **paused**, so a stream costs nothing from the
  moment it is announced until someone actually watches it.
- `sinkConfigChanges` diffs against what was last asked for and sends only the
  changed fields. Scrolling a carousel therefore does not spray hundreds of
  identical `ConfigureSink` frames at the node.

## 4.7 Observability: the stream debug panel

A draggable panel of live uPlot charts, fed from `getStats()` and the sidecar's
own `stats` lines, with dashed **"should not be this high" guide lines** drawn as
an extra series so the chart's auto-range is not distorted by an empty signal.

| Group | Series |
| ----- | ------ |
| Send (video) | bitrate sent vs available, fps, encode time (ms), RTT, packets lost, NACK / PLI / retransmit counts, encoder implementation string |
| Send (audio) | bitrate sent vs target, RTT, jitter, packets sent/lost |
| Receive | jitter, packet loss, **jitter-buffer delay** (computed as a true average from `jitterBufferDelay`/`jitterBufferEmittedCount` deltas), concealment events, inter-frame jitter |
| Transport | RTT, available bitrate, connection quality classification |

`extractNativeSendMetrics` folds the sidecar's statistics into the same shape as
Chromium's `getStats()` output, so one panel and one set of guide lines serve
both paths. In development the client also logs outbound encoder stats — codec
implementation, limitation reason, resolution and frame rate — every three
seconds during a share, which is how "is this actually hardware-encoding?" gets
answered without guessing.

## 4.8 End-to-end encryption

**Every media frame is encrypted end to end, and voice cannot be joined without
it.** The SFU forwards ciphertext. The implementation is the `pylon-e2ee` Rust
crate, compiled to WASM for the client and linked natively into the media engine.

### Component layout

```mermaid
flowchart TB
  subgraph RT["Renderer main thread"]
    SOUP["soup layer"]
    IDX["lib/e2ee/index.js<br/>carries group events in,<br/>group requests out"]
  end
  subgraph WK["E2EE Worker — the only place keys exist"]
    MLS["OpenMLS group state<br/>(epochs, roster, commits)"]
    SCH["Key schedule<br/>HKDF per sender per epoch"]
    TR["Every RTCRtpScriptTransform<br/>(send and receive)"]
  end
  subgraph SC["Media engine sidecar"]
    EK["Its own kid + sending key<br/>(handed over on open / key)"]
  end
  N["Voice node<br/>MLS delivery service<br/>+ external sender"]
  SOUP <--> IDX <--> WK
  IDX -. "engine key, never logged" .-> SC
  IDX <-->|"Group requests / events<br/>over /voice"| N
  WK ==>|"ciphertext frames"| N
  SC ==>|"ciphertext frames"| N
```

The worker boundary is the design's backbone: MLS state *and* every transform
live inside it, so key material never reaches the main thread. The main thread's
entire involvement is carrying opaque `Group` payloads between the worker and the
voice socket.

### Transforms attach before negotiation

Every producer and consumer gets an `RTCRtpScriptTransform` through
mediasoup-client's `onRtpSender` / `onRtpReceiver` hooks. Those run **right after
the transceiver is created and before any negotiation**, which is what
guarantees no frame ever leaves (or reaches a decoder) untransformed. A runtime
without `RTCRtpScriptTransform` cannot encrypt, so `ensureWorker()` throws and
the client cannot join voice at all — the fail-closed path is the only path.

### Key schedule

```
MLS epoch → exporter("pylon frame root", 32 bytes)
          → sender_key = HKDF-SHA256(
                salt = "pylon frame v1",
                ikm  = epoch root,
                info = client_id (big-endian u64),
                L    = 16 bytes)
```

One key per **sender** per **epoch**. All of one client's senders share one
session (one `kid`, one counter), so nonces can never repeat across that client's
sources.

### Frame format

Partial encryption, SFrame-style: the codec bytes the SFU and Chromium's
depacketizer must read stay in the clear, everything else is sealed.

| Codec | Clear prefix |
| ----- | ------------ |
| VP8 | 10 bytes on a keyframe (Chromium reads dimensions), 1 byte otherwise (mediasoup reads the inverse-keyframe bit) |
| VP9 / Opus | computed clear length |
| AV1 | OBU-aware split |
| H264 / H265 | NAL-aware split |

The receiver **recomputes every split from the clear bytes alone**, because
Chromium does not hand the receiver the sender's exact bytes.

**AEAD**: AES-128-GCM with a **64-bit tag**, built from AES-CTR + GHASH because
RustCrypto's `aes-gcm` does not go below 96-bit tags — and checked against
`aes-gcm` in the crate's tests. A short tag matters when it is paid per frame at
60 fps.

**Trailer** (at the end of the frame, so the clear header stays where parsers
expect it):

```
tag (8 bytes) | counter (LEB128, 1–5 bytes) | kid (1) | epoch (1) | size (1) | magic 0xFA 0xFA
```

**AAD** binds the format byte and a **source binding** — `1` mic, `2` webcam,
`3` stream, `4` stream audio, with `uleb128(len) || stream_key` for the two
stream kinds. The reason is worth stating plainly: a sender's key covers all of
its sources, so without the binding **the node could play a sender's microphone
frames into its stream-audio sink, or present its webcam as its screen share.**
The sender passes the source it published under; the receiver takes it from
`ChannelSource.kind`. A mismatch fails authentication.

### Membership, barriers and retirement

```mermaid
sequenceDiagram
  participant C as Client (worker)
  participant N as Node (delivery service)
  participant P as Peers
  C->>N: Group { KeyPackage }
  N-->>C: Group Welcome + ratchet tree (epoch E)
  Note over C: E is decryptable immediately —<br/>but nothing is sent under it yet
  N-->>P: Group Commit (epoch E)
  N-->>C: Group Execute (epoch E)
  Note over C: NOW frames may be sent under E;<br/>video resumes from a keyframe<br/>the newcomer can decrypt
  Note over C: previous epoch stays decryptable<br/>for 10 s, then retires
```

| Rule | Value | Why |
| ---- | ----- | --- |
| Epoch barrier | decryptable on entry, **sendable only after the node's `Execute`** | No peer can receive a frame keyed to an epoch it has not yet entered |
| Epoch retirement | 10 s after the `Execute` that replaced it | In-flight frames under the old key still decode |
| Replay window | 1024 counters behind a sender's newest | Late and duplicate frames are rejected without rejecting normal reordering |
| Join timeout | 15 s unkeyed → send a fresh key package | Recovers from a lost or dropped key package |
| Failed joins | 3 in a row → give up on the call | Fail loudly rather than sit in a silent call |
| `RateLimited` key package | retry after 5 s | Matches the node's refill interval |
| Keyframe after rekey | `RequestKeyFrame` on the sink | A newcomer needs a keyframe it can actually decrypt |
| Counter exhausted | the key must change before that sender sends again | Hard error, never nonce reuse |

### Sidecar keys

The native engine encrypts its own frames. It gets **its own `kid`** and sending
key from the worker (`e2eeEngineKey`), handed over in `open` and refreshed with
`key` on each epoch change, released when the share ends. The key is never
written to a log, an error, or the test hooks — which is checked by
`engineKids.test.mjs` rather than left as an intention.

### What is deliberately *not* end-to-end encrypted

Text messages, attachments, avatars and activity-room state are TLS in transit
and visible to the server at rest. The reasoning is in
[§2.4](02-system-architecture.md#24-trust-boundaries-and-what-each-party-can-see):
media E2EE closes the one hole the operator could otherwise exploit silently and
in real time, while searchable history, moderation, and server-authoritative
games all require server-side plaintext by construction.

### Debugging encrypted media

Encrypted media is undebuggable by inspection, so the module ships a devtools
handle (`pylonE2ee`): group status (epoch, call code, roster), per-transform
frame and drop counts, a `static` mode that derives every key from a shared text
root, a `passthrough` mode that touches nothing, and a capture facility that
records N seconds of frames to a file in a documented binary layout — optionally
starting at a wall-clock time so captures from several clients line up. The
capture tool in the `pylon-e2ee` crate verifies encrypted captures against the
static root. The test modes exist only for looking at frames and are not
persisted across reloads; every client in a call must be in the same mode.

---

Next: [Client Internals](05-client-internals.md) — the application around all of
this.
