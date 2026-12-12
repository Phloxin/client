# 3. Protocols & API

Every wire format between client and server, in the order a session uses them:
shared conventions, the REST API, the event socket, the voice signalling socket,
activity room sessions, then the lifecycles that tie them together and the close
codes that classify every failure.

**Source-of-truth files in this repository**

| Concern | File |
| ------- | ---- |
| Endpoint construction, protocol versions, error unwrapping | [`lib/serverConfig.js`](../../src/renderer/src/lib/serverConfig.js) |
| Session facade (renderer side) | [`lib/auth.js`](../../src/renderer/src/lib/auth.js) |
| Token pair, rotation, header attachment | [`main/session.js`](../../src/main/session.js) |
| Event-socket client | [`pages/Main.jsx`](../../src/renderer/src/pages/Main.jsx) (the events effect) |
| Voice wire format, matcher, channel state, close codes, stream ops | [`lib/soup/protocol.js`](../../src/renderer/src/lib/soup/protocol.js) + [`protocol.test.mjs`](../../src/renderer/src/lib/soup/protocol.test.mjs) |
| Voice session driver | [`lib/soup/index.js`](../../src/renderer/src/lib/soup/index.js) |
| Room framing / session / controller | [`lib/activities/frames.js`](../../src/renderer/src/lib/activities/frames.js), [`roomSession.js`](../../src/renderer/src/lib/activities/roomSession.js), [`sessionStore.js`](../../src/renderer/src/lib/activities/sessionStore.js) |

---

## 3.1 Shared conventions

**Versioning.** Each plane is versioned independently and refuses a mismatch
loudly rather than degrading.

| Plane | How the version travels | On mismatch |
| ----- | ----------------------- | ----------- |
| REST | `Pylon-Api-Version: 1` header on every request | `426 Upgrade Required` → the client stops and tells the user to update |
| Event socket | `?v=1` in the URL | close `4000 UpdateRequired` |
| Voice socket | `?v=1` in the URL | close `4000 UpdateRequired` |
| Room session | `?v=1` appended to the ticket's URL | the endpoint refuses before the session opens — invisible to a WebTransport client, so the client checks `protocols.activities` from `GET /server` first |
| E2EE frame format | `e2ee_formats` list in `SetCapabilities` | `UpdateRequired` error on the session |

**Identifiers.**

| Kind | Shape | Rules |
| ---- | ----- | ----- |
| Snowflake (client, channel, message, role, room) | JSON **string** | Server-generated. Compared as strings everywhere (`String(id)`), because a number would lose precision. |
| LocalId (voice transports, sources, sinks) | JSON **number** (`u32`) | *Client*-chosen. Strictly increasing per socket across all four kinds (one counter), never reused — not even after a failed create. |
| NodeId (another client's source) | `"<session>:<local>"` string | Only ever echoed back as the server sent it. A reconnect gives the owner's sources new ones. |
| Stream key | opaque string | Issued by the backend; echoed on the source and on every sink. |

**Error shape.** Failing REST calls answer `{ "code": "...", "message": "..." }`.
`throwIfError()` prefers the server's human message and keeps `err.code` and
`err.status`, so callers branch on the code (`invite_required`,
`invite_invalid`, `username_taken`, `invalid_reset_code`, `user_banned`,
`token_expired`, …) rather than on message text.

**Authentication.** Everything except the credential endpoints carries
`Authorization: Bearer <access token>`, attached by the Electron main process at
the transport layer (see [§2.3](02-system-architecture.md#why-the-credential-is-attached-in-the-main-process)).
The credential endpoints — `/auth/login`, `/auth/register`, `/auth/refresh`,
`/auth/recovery` — are explicitly excluded, even on the session's own origin.

## 3.2 REST API

Base URL is `https://<host>` for the active server (`http://` only in a dev
build with `PYLON_INSECURE=1`).

### Auth and session

| Method | Endpoint | Body / params | Notes |
| ------ | -------- | ------------- | ----- |
| `POST` | `/auth/login` | `{ username, password, device_name }` | Creates an **independent device session**. Returns the token pair. |
| `POST` | `/auth/register` | `{ username, password, device_name, invite? }` | First account creation; `invite` required when the server demands one (`invite_required`). |
| `POST` | `/auth/refresh` | `{ refresh_token }` | Rotates the pair. **Single-use** — see [§3.6.4](#364-token-rotation). |
| `POST` | `/auth/recovery` | `{ username, code, new_password, device_name }` | Password reset with an admin-issued recovery code; returns a logged-in pair. |
| `POST` | `/auth/password` | `{ current_password, new_password }` | Change password while logged in. |
| `POST` | `/clients/:id/reset-code` | — | Admin mints a recovery code for a user. |

The auth response carries the pair plus expiries (`access_expires_at`,
`refresh_expires_at`, and `server_time` where available, so the client converts
to local-clock deadlines and a skewed machine clock cannot make a fresh token
look expired).

### Server

| Method | Endpoint | Notes |
| ------ | -------- | ----- |
| `GET` | `/server` | **Unauthenticated.** Name, `limits`, and `protocols` (e.g. `protocols.activities`). Fetched before anything else: a host that cannot answer this cannot be connected to, and it lets the window title show the real server name on first paint. |
| `GET` | `/presences` | Presence resync after a resume that brought no fresh `Ready`. |
| `GET` | `/roles` | Roles with permission bitflags (including the `@everyone` role's bits). |
| `GET` / `POST` | `/vanity` | List / create cosmetic groups. |
| `GET` | `/bans` | Ban list — requested only when the client holds `BAN_MEMBERS`. |

### Channels and messages

| Method | Endpoint | Body / params |
| ------ | -------- | ------------- |
| `POST` | `/channels` | `{ name, user_limit, position }` |
| `PATCH` / `DELETE` | `/channels/:id` | position, description, icon / delete |
| `POST` | `/channels/dm` | `{ recipient_ids }` — get-or-create a DM channel |
| `PUT` / `DELETE` | `/channels/:id/permissions/:targetId` | `{ type, allow, deny }` (decimal bitfield strings); delete takes `?type=` |
| `GET` | `/channels/:id/messages` | `?limit=&before=&after=&around=` |
| `POST` | `/channels/:id/messages` | multipart: `payload_json` + `files[i]` |
| `PATCH` / `DELETE` | `/channels/:id/messages/:mid` | edit / delete own message |
| `PUT` / `DELETE` | `/channels/:id/messages/:mid/reactions/:emoji` | add / remove own reaction |
| `GET` | `/channels/:id/messages/:mid/reactions/:emoji?limit=` | who reacted → `{ user_ids }` |
| `POST` | `/channels/:id/typing` | announce typing (throttled client-side) |
| `PUT` | `/channels/:id/read-state` | `{ last_acknowledged_message_id }` |
| `GET` | `/channels/:id/files` | `?limit=&before=&q=&type=` — the channel file browser |
| `PATCH` / `DELETE` | `/channels/:id/files/:fileId` | rename / delete an attachment |
| `POST` | `/channels/:dmId/call/ring` · `/channels/:id/call/decline` | DM call ringing |

### Clients and moderation

| Method | Endpoint | Body | Notes |
| ------ | -------- | ---- | ----- |
| `PATCH` | `/clients/self` | e.g. `{ avatar }` | Own profile |
| `PATCH` | `/voice-states/:userId` | `{ channel_id }` or `{ mute }` | Move a member between channels, or server-mute ("gag") |
| `POST` | `/clients/:id/kick` | `{ reason? }` | |
| `PUT` / `DELETE` | `/bans/:userId` | `{ duration_seconds, reason? }` | Timed or permanent ban / unban |
| `PUT` / `DELETE` | `/clients/:id/roles/:roleId` | — | Assign / remove a role |
| `PUT` / `DELETE` | `/clients/:id/vanity/:vanityId` | — | Assign / remove a vanity group |
| `POST` | `/clients/:id/poke` | — | Fire a DM "poke" without leaving the current view |

### Activities

| Method | Endpoint | Returns |
| ------ | -------- | ------- |
| `GET` | `/activities` | `[{ id, name, required_clients: { min, max } }]` — what this server offers |
| `POST` | `/channels/:id/activities` | `{ room, ticket, url?, cert_hashes?, ttl_ms }` — opens a room |
| `POST` | `/activities/rooms/:roomId/ticket` | `{ ticket, url?, cert_hashes?, ttl_ms }` — join (or rejoin) an open room |
| `DELETE` | `/activities/rooms/:roomId` | force-close a room |

### Assets

Stored objects come back as **root-relative paths** (`/files/<key>`,
`/shared/<token>`) and are anchored to the active host by `assetUrl()` at use
time, so a host switch cannot leave a stale absolute URL pointing at the wrong
server. `data:`/`blob:`/absolute URLs (pending uploads, external embeds) pass
through untouched.

## 3.3 The event socket (`/ws`)

`wss://<host>/ws?v=1`. Every frame is `{ op, data, nonce? }`; server dispatches
add `seq` and `event`. Requests that can be refused carry a client-chosen
`nonce`, and the refusal (op 0) echoes it — that is how a failure is routed back
to the one caller that cares instead of becoming a global error.

### Opcodes

| Op | Direction | Name | Payload / meaning |
| -- | --------- | ---- | ----------------- |
| 1 | C→S | **Identify** | `{ token, version, resume?: { session_id, seq } }`. `version` is the app version + OS name, which the server attaches to the client record. |
| 15 | S→C | **Identify reply** | `{ session_id, resumed, heartbeat_interval_ms }`. One-shot. `resumed: false` means a fresh session, and `Ready` follows. |
| 2 | C→S | **Heartbeat** | `data` is the highest `seq` processed. Sent on the server's interval. |
| 4 | S→C | **Heartbeat ack** | No body. |
| 3 | S→C | **Dispatch** | `{ seq, event, data }` — see the event table below. |
| 0 | S→C | **Error** | `{ op, code, message }` + the request's `nonce`. One refused request, not a bad connection. |
| 5 | C→S | **VoiceStateUpdate** | `{ channel_id, self_mute, self_deaf }` — **always the full desired state** (`channel_id: null` leaves voice). |
| 6 | C→S | **PresenceUpdate** | A *patch*: `{ status?, status_message? }`. Omitted fields are preserved server-side; `status_message: null` clears it. |
| 7 | S→C | **VoiceTicket** | `{ ticket, voice_endpoint }` — pushed after an op 5 that moves into a channel, or in answer to op 14. Unsequenced, so a resume never replays it. |
| 14 | C→S | **RequestVoiceTicket** | Asks for a fresh ticket while already in a channel (used by voice reconnects). Answered with op 7. |
| 8 | C→S | **CreateStream** | `{ channel_id }` — asks for a publish lease. |
| 12 | S→C | **StreamCreated** | `{ stream_key }` — the lease. The source must be created within 30 s. |
| 9 | C→S | **WatchStream** | `{ stream_key }` — asks for a watch lease. |
| 13 | S→C | **StreamWatching** | `{ stream_key }` — the watch lease. |
| 10 | C→S | **StopWatchingStream** | Gives back a watch lease. No answer. |
| 11 | C→S | **EndStream** | Ends our own stream. No answer. A `stream_not_found` refusal means it had already ended — expected, and silently ignored. |

### Handshake and heartbeat

```mermaid
sequenceDiagram
  participant C as Client
  participant S as Backend
  C->>S: WS connect wss://host/ws?v=1
  C->>S: op 1 Identify { token, version }
  S-->>C: op 15 { session_id, resumed:false, heartbeat_interval_ms }
  S-->>C: op 3 seq 1 Ready { channels, clients, presences,<br/>voice_states, read_states, streams, rooms, dm_unreads }
  loop every heartbeat_interval_ms
    C->>S: op 2 (last seq processed)
    S-->>C: op 4 ack
  end
```

The server names the interval (the client's 10 s default is only a fallback) and
starts its own eviction deadline from the same point. If a beat is still
unacknowledged when the next is due, the client treats the socket as a zombie
and closes it, which runs the normal reconnect path. This is what makes a
force-killed client (`Ctrl+C`, a crash) stop appearing in a channel.

### Dispatch events

`Ready` **replaces** state wholesale; everything else merges.

| Event | Effect on client state |
| ----- | --------------------- |
| `Ready` | Authoritative snapshot: channels, roster, presences, voice states, read states, live streams, open rooms, unread DMs. Also the truth about our own voice state — if it does not list us in the channel we believe we are in, the backend lost us and voice rejoins with op 5. |
| `NewUser` / `ClientModified` / `ClientRemoved` | Roster add / merge (channel, roles, vanity, avatar, name) / remove |
| `VoiceStateUpdate` | Another client's mute/deafen, including server-imposed |
| `PresenceUpdate` | Status + status message, **replaced wholesale**, never merged |
| `ClientKicked` / `ClientBanned` | Drop from roster; record the ban |
| `MessageCreated` / `MessageUpdated` / `MessageDeleted` | Chat feed and `last_message_id`; embeds arrive as `MessageUpdated` |
| `ReactionAdded` / `ReactionRemoved` | Reaction chips and counts |
| `ReadStateUpdated` | Read cursor moved — by this device or another |
| `ChannelCreated` / `ChannelUpdated` / `ChannelDeleted` | Channel list, order, icons, descriptions, permission overwrites |
| `VanityCreated` / `VanityDeleted` | Vanity group catalogue |
| `TypingStarted` | Refreshes a 10 s typing entry |
| `StreamStarted` / `StreamViewersUpdated` / `StreamEnded` | The stream directory (applied on top of `Ready.streams`) |
| `ActivityRoomOpened` / `ActivityRoomUpdated` / `ActivityRoomClosed` | Open activity rooms |
| `CallRinging` / `CallRingEnded` | DM call ringing |

Join/leave and stream start/stop also play UI chimes, baselined on connect and
on channel change so a reconnect does not replay an hour of activity as new.

### Stream authorisation as a lease

Streams are the one place where the two sockets interlock: **the backend
authorises, the node carries**.

```mermaid
sequenceDiagram
  participant P as Publisher
  participant API as Backend (/ws)
  participant N as Voice node (/voice)
  participant W as Watcher
  P->>API: op 8 CreateStream { channel_id }
  Note right of API: checks: in that voice channel,<br/>holds STREAM, no other live stream
  API-->>P: op 12 StreamCreated { stream_key }
  P->>N: CreateSource { Stream, stream_key } (within 30 s)
  API-->>W: op 3 StreamStarted
  W->>API: op 9 WatchStream { stream_key }
  API-->>W: op 13 StreamWatching
  W->>N: CreateSink on the stream's sources
  Note over N: a source or sink without a lease<br/>is refused with Denied
  W->>API: op 10 StopWatchingStream
  P->>API: op 11 EndStream
```

Ops 7, 12 and 13 are **unsequenced**, so a resume never replays them. That is
deliberate: a replayed lease would be a lease the client already gave back. The
consequence is that when the socket closes, every stream reply still owed is
known to be lost, and the client fails those waiters immediately rather than
hanging.

## 3.4 The voice socket (`/voice`)

`wss://<voice-endpoint>/voice?v=1` — the origin comes from the ticket, not from
the API host. Protocol v2 (the `0.1.5` rewrite).

**Framing.** Messages are serde externally-tagged enums: `{ "CreateSink": { … } }`,
or a bare string for a fieldless variant (`{ "Group": "Rejoin" }`). Every server
frame is an envelope `{ seq, ev }` with `seq` numbering the session's events from
1 and continuing across a resume; only the handshake frames `Session` and
`Resumed` have no `seq`.

### Requests and their answers

| Request | Payload | Success answer | Notes |
| ------- | ------- | -------------- | ----- |
| `Identify` | `{ ticket }` | *(none; `RoutingParams` follows)* | First frame, exactly once. Answered by `Session { id, resume_token }`, then `RoutingParams` as seq 1. A refused ticket closes with `4003`. |
| `Resume` | `{ session, resume_token, last_seq }` | `Resumed { resume_token }` | The token **rotates on every resume**. The event stream simply continues from `last_seq + 1` with the original seq numbers — there is no snapshot to reconcile. |
| `SetCapabilities` | `{ capabilities, e2ee_formats }` | `Channel` (the snapshot) | This *is* the join. Once per socket. A build whose E2EE formats the node does not accept gets `UpdateRequired`. |
| `CreateTransport` | `{ new_transport, direction }` | `Transport { transport, parameters }` | Max 4 per session; a fifth is `InvalidState`. Allowed before the session is ready. |
| `ConnectTransport` | `{ transport, transport_parameters: { dtlsParameters } }` | `TransportConnected` | Once per transport. |
| `RestartIce` | `{ transport }` | `IceRestarted { ice_parameters }` | After a network change; feeds `transport.restartIce()`. |
| `CloseTransport` | `{ transport }` | `Closed { nodes }` (if any), then `TransportClosed` | Closes every source and sink on it. |
| `CreateSource` | `{ new_node, transport, kind, rtp_parameters, replaces?, stream_key? }` | `Source` | `replaces` swaps one of our own sources of the same kind **atomically** — peers see `SourceReplaced`, not a remove-then-add. |
| `CreateSink` | `{ new_node, transport, source, …SinkConfig }` | `Sink { rtp_parameters }` | Starts paused unless the config says otherwise. The answer does not name the source again — the caller tracks that. |
| `ConfigureSink` | `{ node, …SinkConfig }` | *(none)* | Pause/resume, preferred layers, priority. |
| `SetSourcePaused` | `{ node, paused }` | *(none)* | Owner's pause of a `Webcam`/`Stream`/`StreamAudio`. A `Microphone` is refused with `NotSupported` — mute is voice state (op 5), not a source pause. |
| `Close` | `{ node }` | `Closed { nodes: [node] }` | Only while the node is alive. |
| `Sync` | `{ callback }` | `Done { callback }` | A **barrier**: answered once every request sent before it has been handled and answered. The backbone of reconnect reconciliation. |
| `Group` | `{ KeyPackage } / { GroupCreated } / { Commit } / { Ready }` (base64 bytes) | *(none)* | MLS traffic to the channel's delivery service; results arrive later as `Group` events. |
| `RequestKeyFrame` | `{ node }` | *(none)* | Ask a source for a keyframe once its frames decrypt again. |
| `SetSpeaking` | `{ flags }` | *(none)* | `SpeakingFlags` bitfield (`MICROPHONE = 1`), sent on change. |

`SinkConfig` is flattened into `CreateSink` / `ConfigureSink`; every field is
optional and an omitted one leaves the server's value alone:

- `layers: { spatial, temporal? }` — preferred simulcast/SVC layers (video only)
- `priority: 1–255` — share of a short downlink (mediasoup priority)
- `paused` — our own pause; a sink flows only when this *and* our voice state allow it

The encoders validate before sending: a LocalId that is not a `u32`, a NodeId
that is not a string, a `priority` of 0 or a byte out of range throws
client-side. The alternative is a frame the server cannot parse, which costs the
whole socket (`4001 InvalidPayload`) — so the check happens where the caller is.

### Events

| Event | Meaning |
| ----- | ------- |
| `Channel` | The channel snapshot: members, their sources, codecs. Also the "session ready" signal after `SetCapabilities`. |
| `ClientsJoined` / `ClientsLeft` | Channel membership deltas |
| `SourcesAdded` / `SourcesRemoved` / `SourceReplaced` / `SourceUpdated` | Other members' sources (`SourceUpdated` currently carries the owner's pause) |
| `Codecs` | The channel's allowed video codecs, best first |
| `Speakers` | Who is speaking (driven by `SetSpeaking`) |
| `SinkLayers` | The layers one of our video sinks is actually forwarding (`null` = none) |
| `Group` | MLS delivery-service traffic for this session |
| `Closed` | Our own sources and sinks that closed, for any reason: our `Close`, a channel move, a revoked lease, the source leaving, a resync, or the producer dying server-side |

### Error codes

An `Error` settles one request and leaves the socket open. `object` names what
it was about: `"Session"`, `{ Transport: n }`, `{ Source: n }` or `{ Sink: n }`
— a failed create names its *new* id.

| Code | Meaning | Typical client reaction |
| ---- | ------- | ----------------------- |
| `InvalidState` | Not allowed right now (e.g. a fifth transport) | Bug or race; logged |
| `NotFound` | The source/sink is gone or was never in the channel | **Expected** for a `CreateSink` racing `SourcesRemoved`; swallowed via the `sourceGone` helper |
| `InvalidArgument` | Malformed field (e.g. a refused key package) | Logged |
| `NotSupported` | The operation does not apply (mic pause) | Bug; logged |
| `Denied` | No stream lease, or the lease expired | Stop, give the lease back, re-ask |
| `Internal` | Server-side failure | Retry / rebuild |
| `UpdateRequired` | This build's E2EE format is not the node's | Fatal, non-retryable: tell the user to update |

### The request matcher

Because answers are asynchronous and some requests are answered by *events*
(`Identify` → `RoutingParams`, `SetCapabilities` → `Channel`), the client needs
an explicit matcher rather than a promise per send.
[`protocol.js`](../../src/renderer/src/lib/soup/protocol.js) implements it as a
pure module:

- a `SUCCESS_ANSWER` table (request type → answer type),
- a `requestKey`/`answerKey` pair so an answer is matched by the id it names
  (`new_transport`, `new_node`, `callback`, `transport`) rather than by arrival
  order,
- an `errorObjects` table so an `Error` naming `{ Source: 7 }` settles exactly
  the request that created source 7,
- and *notified* bookkeeping (capped at 256) for requests a resume may have to
  send again.

All of it is exercised by a 1,916-line self-check that runs under `node --test`
with no browser, no mediasoup and no sockets. That ratio — 1,715 lines of
protocol, 1,916 lines of checks — is deliberate: this is the layer where a bug
is silent, intermittent and expensive.

## 3.5 Activity room sessions (WebTransport)

A room is opened over REST, then joined over **WebTransport** to the URL the
ticket names, with the ticket's SHA-256 certificate hashes passed as
`serverCertificateHashes` — which is what lets a self-hosted node present its
own certificate without a public CA.

```mermaid
sequenceDiagram
  participant C as Client
  participant API as Backend
  participant R as Room server
  C->>API: POST /channels/:id/activities { activity_id }
  API-->>C: { room, ticket, url, cert_hashes, ttl_ms }
  C->>R: WebTransport connect (url + ?v=1, cert hashes)
  C->>R: control stream: { t: "join", ticket }
  R-->>C: { t: "joined", you, creator, clients, now_ms }
  R-->>C: opens the state stream → snapshot (generation N)
  C->>R: { t: "action", id, data }
  R-->>C: { t: "ok", id, generation } or { t: "rejected", id, reason }
  R-->>C: state stream: delta (generation N+1), delta (N+2), …
  R-->>C: datagrams: volatile payloads (seq-ordered, lossy)
  R-->>C: { t: "clients", clients } when membership changes
  C->>R: { t: "leave" }
  R-->>C: { t: "closed", reason }
```

**Framing** ([`frames.js`](../../src/renderer/src/lib/activities/frames.js)):

| Channel | Layout |
| ------- | ------ |
| Stream frames | big-endian `u32` length, then the body |
| Control body | JSON object, max **4096 bytes** from the client (the server closes the session for more) |
| State body | kind byte (`snapshot` / `delta`), big-endian `u32` generation, then the activity's payload |
| Datagram | big-endian `u32` seq, then the payload; a datagram older than the last one taken is dropped |

**Why both.** Authoritative state must be reliable and ordered, so it goes on a
stream with a generation number. Volatile state (a cursor position, a drag in
progress) must be *timely*, so it goes on datagrams where loss is cheaper than
delay. One WebTransport session carries both; a WebSocket could not.

**Client-side guarantees.** One controller per room lives in
[`sessionStore.js`](../../src/renderer/src/lib/activities/sessionStore.js),
*outside* React, so switching tabs or dragging a room into the other pane never
drops the session. It keeps the last snapshot plus every delta after it, which is
how a view that mounts late catches up. A drop reconnects on a 1/2/4/8 s ladder
while the room is still listed in the roster; a connect that has not reached
`joined` within 10 s counts as a drop. Status is one of `connecting`, `joined`,
`reconnecting`, `closed`, `failed`.

## 3.6 Connection lifecycles and recovery

### 3.6.1 Cold connect

```mermaid
sequenceDiagram
  participant U as User
  participant R as Renderer
  participant M as Main process
  participant API as Backend
  U->>R: pick a saved server
  R->>M: get-servers (decrypt with safeStorage)
  R->>API: GET /server (unauthenticated)
  API-->>R: { name, limits, protocols }
  R->>API: POST /auth/login { username, password, device_name }
  API-->>R: token pair
  R->>M: session:set { apiOrigin, auth }
  Note right of M: main now owns the pair,<br/>schedules proactive refresh,<br/>attaches the header to every request
  R->>M: session:get-token (for the identify only)
  R->>API: WS /ws?v=1 → op 1 Identify
  API-->>R: op 15 + Ready
  R->>API: GET /roles, /presences, /vanity, /bans (as permitted)
  R->>R: reveal the connected UI
```

Registration is the same flow with `POST /auth/register` first; on a server that
requires invites, a missing or bad code comes back as `invite_required` /
`invite_invalid` and the UI asks for one.

### 3.6.2 Event-socket recovery

```mermaid
stateDiagram-v2
  [*] --> Connected
  Connected --> Dropped: close / heartbeat unacked / OS offline
  Dropped --> Backoff: classify close code
  Backoff --> Resuming: backoff + jitter (cap 30 s)
  Resuming --> Connected: op 15 resumed=true, missed events replay in order
  Resuming --> Fresh: resume refused
  Fresh --> Connected: op 15 resumed=false, Ready replaces state
  Dropped --> Reauth: 4002 AuthFailed
  Reauth --> Resuming: force-refresh the access token
  Dropped --> Stopped: 4004 / 4006 / 4007 / UpdateRequired
  Stopped --> [*]
```

While this runs, a full-window overlay says the connection is lost — but **voice
keeps playing**, because the backend holds voice membership for a grace period
after the event socket goes away. When the handshake completes, the client knows
whether it resumed or came back fresh, and only declares itself "connected" once
voice media is confirmed in the channel it was in before the drop.

Two details worth calling out:

- The reconnect log line is deliberately at `warn` level. The renderer's log
  bridge drops anything below `warn`, so without it a diagnostics export would
  show every failure and never show that the link came back.
- `pagehide` sends an explicit `op 5 { channel_id: null }`. A closed event socket
  no longer removes you from voice immediately (because of the grace period), so
  closing the window has to say so on purpose.

### 3.6.3 Voice recovery

The voice socket **can resume** (same session, same event stream, rotated
resume token) but cannot always: an expired grace period, a rotated token, or
"no longer in voice" means a full rebuild.

```mermaid
flowchart TD
  D["Voice socket closed"] --> C{"close code → action"}
  C -->|Resume| RS["Resume { session, token, last_seq }"]
  C -->|Fresh| T["op 14 → new ticket → Identify"]
  C -->|IfInVoice| Q{"still in a voice channel?"}
  C -->|Stop| X["stay disconnected"]
  Q -->|yes| T
  Q -->|no| X
  RS -->|accepted| OK["replay continues the stream"]
  RS -->|4003 refused| T
  T --> SEQ["CreateTransport ×2 + Device.load<br/>→ SetCapabilities → Channel"]
  SEQ --> RP["republish mic<br/>(screen shares are NOT auto-restored)"]
  RP --> OK
```

The cold-start sequence is worth memorising because it is the heart of the voice
plane:

```
Identify → Session → RoutingParams
        → CreateTransport(Send) ∥ CreateTransport(Receive) ∥ Device.load()
        → SetCapabilities → Channel (READY)
        → CreateSource(Microphone) → CreateSink(…) per remote source
```

The two transports and the mediasoup `Device.load()` are issued **in parallel**
(`Promise.all`) — the device loads while the node builds the transports — and the
`Device` is only published to the rest of the module once it is fully loaded, so
a reset landing mid-load cannot leave a half-initialised device behind.

A bounded media watchdog performs exactly **one** full voice reconnect if media
never arrives; after that it records why it is still waiting rather than
pretending to have recovered. Screen shares are not restored automatically
because re-capturing requires a user gesture — pretending otherwise would be a
silent permission prompt at best.

### 3.6.4 Token rotation

The refresh token is **single-use**: spending the same one twice revokes the
whole device session. That one fact dictates the whole design.

```mermaid
sequenceDiagram
  participant R as Renderer
  participant M as Main (session.js)
  participant API as Backend
  Note over M: access ~15 min,<br/>timer fires 90 s early
  M->>API: POST /auth/refresh { refresh_token }
  API-->>M: new pair (+ server_time)
  Note over M: stored as local-clock deadlines;<br/>min 30 s between refreshes
  R->>API: any request (credential attached by main)
  API-->>R: 401 { code: "token_expired" }
  R->>M: session:refresh
  Note over M: joins the in-flight promise —<br/>never a second concurrent refresh
  M-->>R: done
  R->>API: retry exactly once
```

- All refreshes funnel through **one in-flight promise**, so N concurrent 401s
  cause one rotation, not N.
- Expiries arrive as the server's clock and are converted to local deadlines once
  at receipt, so a dual-booted machine with no NTP cannot make a fresh token look
  expired.
- A minimum 30 s interval bounds the cadence if a deadline is nonsense.
- A rejected refresh fires `onExpired`, which drops the app to the disconnected
  state and demands a fresh login.
- The renderer can ask for an access token for exactly one purpose — the
  event-socket identify — and does not keep the result.

## 3.7 Close codes

One table serves both sockets *(server side: `crates/utils/src/close_code.rs`)*.
Callers switch on the **action**, never on the socket, which is why one
classifier covers both planes.

| Code | Name | Action | Meaning |
| ---- | ---- | ------ | ------- |
| 1001 | `ServerShutdown` | Resume | Server is going down |
| 4000 | `UpdateRequired` | Update | Protocol version refused |
| 4001 | `InvalidPayload` | Resume (fresh if repeated) | We sent something unparseable |
| 4002 | `AuthFailed` | Reauth | Refresh the access token, then reconnect |
| 4003 | `TicketRejected` | Fresh | Ticket or resume refused — get a new ticket |
| 4004 | `Replaced` | Stop | A newer connection took over |
| 4005 | `HeartbeatTimeout` | Resume | We went quiet |
| 4006 | `Kicked` | Stop | Removed by a moderator |
| 4007 | `Banned` | Stop | Banned |
| 4008 | `VoiceEnded` | IfInVoice | Left voice, or moved off this node |
| 4009 | `E2eeFailed` | Fresh | Encryption failed — rebuild the session |
| 4010 | `InternalError` | Resume | Server-side error |
| 4011 | `RateLimited` | Resume | Backoff and return |

## 3.8 Invites, recovery codes and deep links

Invite and recovery codes use a confusable-free alphabet —
`ABCDEFGHJKMNPQRSTUVWXYZ23456789` (no `0`, `O`, `1`, `I`, `L`) — and are
normalised exactly as the server normalises them before comparison: `-`, spaces
and tabs stripped, ASCII-only uppercasing (so `ß` never becomes `SS`). A code
that does not parse is still sent as typed, so the server gets to be the one
that rejects it.

`pylon://join?code=…` is registered as an OS protocol handler in packaged
builds. A second launch (the OS opening a link while Pylon is running) hands its
`argv` to the running instance through the single-instance lock and quits; the
running instance raises its window and takes the link over `deep-link:take`.
Each `userData` directory has its own lock, which is what lets two dev profiles
run side by side.

## 3.9 Versioning and compatibility

The contract between client and server is explicit on both sides, and *every*
mismatch is a loud, actionable failure instead of a subtle misbehaviour:

| Mismatch | Symptom | Client behaviour |
| -------- | ------- | ---------------- |
| REST version too old | `426` on any request | Stop retrying; show "update required" (also surfaced from main's own refresh) |
| Socket version unknown | close `4000` | Stop reconnecting; show "update required" |
| Room protocol version wrong | the endpoint refuses before the session opens | The client checks `protocols.activities` from `GET /server` first, so it never dials a version the server does not list |
| E2EE frame format unsupported | `UpdateRequired` on `SetCapabilities` | Non-retryable: "this version can no longer join voice on this server" |

---

Next: [Media Pipeline](04-media-pipeline.md) — from microphone to loudspeaker,
and from framebuffer to viewport.
