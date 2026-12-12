# 0. The Short Version

Everything that matters about Pylon, in one readable document: why it exists,
what the pieces are, and how they talk to each other. Plain language, simple
diagrams, no subsystem detail. The numbered documents beside this one go deep;
this one is the map you can read in ten minutes.

---

## What it is

Pylon is a desktop app for voice, video, screen sharing and text chat — the shape
of Discord or TeamSpeak, but **self-hosted**: you run your own server, and the
client can connect to any server you have an account on.

It's built with Electron and React, talks to a Rust backend, and sends media
through a WebRTC media server. Voice and video are **end-to-end encrypted**, so
the server relays them without being able to listen.

## Why it exists — the problems

Four complaints, each of which turned into a design decision:

**1. Quality is the paywall.**
Screen sharing above 720p30 — roughly the point where text becomes readable — is
a paid feature on the big hosted products. The hardware encoder that could do
better is already sitting in your computer. Pylon does 1080p60 with hardware
AV1/H.264 and lets you choose whether sharpness or smoothness gives way first
when the connection can't carry both.

**2. You don't own the room.**
Your server, roster, history and moderation decisions live in someone else's
account system. A policy change or a ban takes the community with it. In Pylon
the server is yours; the client just keeps a bookmark list of servers to connect
to.

**3. The server can listen.**
In a normal setup, media is decrypted at the server to be forwarded. The operator
is technically able to listen in, and "trust us" is the only guarantee. Pylon
encrypts every audio and video frame with a key the server never has. It can
route the packets; it can't read them.

**4. Heavy clients that still get the basics wrong.**
Hundreds of megabytes idle, and the browser engine throttles its own timers when
the window is hidden — which quietly breaks voice-activity detection and
push-to-talk, the two things a voice app must get right. Pylon disables that
throttling and moves the expensive media work out of the browser engine into
native code.

## The shape of the system

```mermaid
flowchart LR
  subgraph Yours["Your computer"]
    C["Pylon client<br/>(Electron + React)"]
  end
  subgraph Server["A Pylon server (self-hosted)"]
    B["Backend<br/>accounts, channels,<br/>messages, permissions"]
    V["Voice node<br/>forwards audio/video packets"]
  end
  O["Other people's clients"]
  C <-->|"HTTPS + WebSocket"| B
  C <-->|"WebSocket + encrypted media"| V
  O <--> B
  O <--> V
```

Three pieces, and that's the whole system:

- **The client** — this repository. The desktop app: all the UI, audio capture
  and playback, encryption, and the code that speaks the server's protocols.
- **The backend** — a Rust service. The authority on everything: who you are,
  what channels exist, who may do what, chat history, and who is allowed to
  publish or watch a stream.
- **The voice node** — the media server (an SFU, below). Receives each person's
  audio and video once and forwards it to everyone who wants it.

**SFU** is worth knowing as a term: *Selective Forwarding Unit*. Each person
uploads their stream **once**, and the server copies it out to the others. The
alternative — everyone sending directly to everyone — means uploading your
1080p60 screen share six times in a seven-person call, which no home connection
survives. And because the SFU only *forwards* packets instead of decoding and
re-mixing them, the payload can be encrypted end to end. A server that mixed
audio would have to decrypt it first.

## The three connections, and what each is for

The client holds **two WebSockets** open plus ordinary HTTPS requests. They are
split by **how long each one lives**, not by what feature it serves.

```mermaid
flowchart TB
  C["Client"]
  C -->|"1. HTTPS requests<br/><i>lives: one call</i>"| R["Backend REST API"]
  C -->|"2. Event WebSocket /ws<br/><i>lives: your login</i>"| E["Backend"]
  C -->|"3. Voice WebSocket /voice<br/><i>lives: the call</i>"| V["Voice node"]
```

| | Connection | What it carries | Why it's separate |
| - | ---------- | --------------- | ----------------- |
| 1 | **HTTPS** (REST) | Log in, load older messages, send a message, upload a file, change a role, ban someone | Request/response. You ask, you get an answer, it's over. No reason to keep a connection for it. |
| 2 | **Event WebSocket** (`/ws`) | Everything that happens *to* you while you're logged in: new messages, people joining and leaving, mute states, presence, typing, channel changes | The server needs to **push**, not wait to be asked. One socket, open for the whole session, carrying a numbered stream of events. |
| 3 | **Voice WebSocket** (`/voice`) | Setting up and tearing down media: "here's my microphone", "send me that person's screen share", "give me the low-quality version of that one" | It talks to a **different machine** (the voice node), and its lifetime is the *call*, not the login. Keeping it separate means a voice failure never drops your chat, and a chat reconnect never interrupts your screen share. |

The actual audio and video don't go over any of these. They go over **WebRTC**
(UDP, encrypted) directly between the client and the voice node. The voice
WebSocket is only the negotiation — the conversation about what to send, not the
sending.

A fourth connection exists for the in-app activities (shared whiteboard, games,
watch-together): a **WebTransport** session to the server that holds the
authoritative state for the room.

## How two people end up talking

Plain sequence, from double-clicking a channel to hearing someone:

```mermaid
sequenceDiagram
  participant A as You
  participant B as Backend
  participant V as Voice node
  participant F as Your friend
  A->>B: "I want to join channel #general" (event socket)
  B-->>A: here's a one-time ticket, and the voice node's address
  A->>V: open the voice socket, present the ticket
  V-->>A: here's how to reach me (network details)
  A->>V: here's my microphone
  V-->>F: "this person just started sending audio"
  F->>V: "send it to me"
  V-->>F: forwards your encrypted audio
  Note over A,F: the node relays the packets<br/>but cannot decrypt them
```

Two details in there are the interesting ones:

- **The backend authorises; the voice node carries.** The backend mints a
  single-use, 30-second ticket; the node only has to check tickets. The two
  components don't need to share a database, and the node stays a small, fast
  packet forwarder. The same pattern applies to screen shares: the backend issues
  a "you may publish" or "you may watch" permit, and the node refuses media that
  has no permit.
- **Nothing is sent until someone asks for it.** A screen share nobody is
  watching costs **zero bandwidth** — the server keeps it paused. When you do
  watch, how much you get depends on how you're looking at it: a full-size
  stream gets full quality, a small tile in a grid gets a cheaper version, a
  thumbnail gets the lowest frame rate, and anything scrolled off screen is
  paused again. That's the difference between a nine-person call being usable and
  being a slideshow.

## How it stays connected

Networks drop. Laptops sleep. Servers restart. The design assumes all three.

```mermaid
flowchart LR
  OK["Connected"] -->|"connection lost"| D["Detected"]
  D -->|"wait a moment,<br/>then a bit longer"| RC["Reconnect"]
  RC -->|"I was at event #412"| RS["Server replays<br/>#413 onward"]
  RS --> OK
  RC -->|"gone too long"| FR["Fresh start:<br/>server resends<br/>a full snapshot"]
  FR --> OK
```

The three mechanisms, in plain terms:

**Heartbeat.** The client pings every few seconds and reports the number of the
last event it processed. If a ping goes unanswered, the client treats the
connection as dead and starts reconnecting — rather than sitting there looking
fine. It works the other way too: if the server stops hearing from you, it
removes you from the channel, which is why someone whose app crashes doesn't
linger in the room as a ghost.

**Resume.** Every event the server sends is numbered. On reconnect the client
says "I got as far as #412", and the server replays what it missed. You don't
lose messages, and the app doesn't have to rebuild its entire state. If you were
gone too long, the server says so and sends a fresh snapshot instead.

**Voice is rebuilt, not resumed (usually).** Media setup is stateful enough that
the cheap path is often to start over: get a new ticket, reconnect, re-publish
your microphone. The important part is that this happens *underneath* the UI —
chat keeps working, and you stay in the channel while it sorts itself out. Screen
shares are the one thing not auto-restored, because re-capturing your screen
legitimately requires you to click something.

Related: the login itself refreshes in the background. Access tokens are
short-lived and rotate; that happens in the Electron main process on a timer, so
the renderer never holds a credential and you stay logged in across restarts
without storing a long-lived token on disk.

## Common questions

**Why not just use Discord?**
Ownership, and quality that is paywalled rather than technically hard. Plus
privacy: a design goal was that the server operator should be unable to listen to
a call, which rules out the architecture every hosted product uses.

**Why two WebSockets?**
Different lifetimes. The event socket lives as long as the login and is
resumable. The voice socket lives as long as the call, talks to a different
machine, and is rebuilt when it breaks. Combining them would mean a voice problem
taking out chat.

**How does the end-to-end encryption work, roughly?**
Each voice channel is an MLS group — the IETF standard for group key agreement
(RFC 9420). Members agree on a key the server never holds, and each audio or
video frame is encrypted individually before it leaves the machine. The codec
headers the server needs in order to route a packet stay readable; the payload
does not. When someone joins or leaves, the group moves to a new key generation,
and there are rules about when a member may start sending under a new key so that
nobody receives a frame they cannot yet decrypt.

**Where does the complexity actually live?**
Reconnection. Getting media flowing is the easy half; surviving a sleeping
laptop, a Wi-Fi handover and a server restart — without dropping chat, double-
joining a channel, or ending up with two disagreeing ideas of whether you are
muted — is where most of the design effort went. The rule that makes it tractable
is **one owner per piece of state**, with the server always the authority.

**Why is screen-share encoding done outside the browser engine?**
Because the browser's capture-and-encode path offers no control over encoder
presets, frame pacing or thread priority, and adapts by dropping resolution
first — which is exactly wrong for text. A native Rust process captures, encodes
on the GPU and sends WebRTC itself, which is what makes a readable 1080p60 share
possible and allows a codec change mid-share without the viewer seeing a dropout.
If it fails, the share falls back to the browser path and keeps going.

**How is it tested?**
The logic most likely to break — protocol encoding, reconnection policy,
permission arithmetic, layout maths — is written as pure functions with no
browser dependency, so 85 self-check files run under plain `node --test` with no
framework. Media quality and UI are verified by hand. CI builds and smoke-tests
the packaged app on all three platforms, including checking that the native media
component starts from inside the installer's output.

**What are the known gaps?**
The self-checks are not run in CI yet (only locally), there are no integration
tests against a live backend, and the largest file in the client is ~5,000 lines
because it is the wiring between things that must stay consistent. Those and
other deliberate trade-offs are listed in
[6.8 Where the seams are](06-build-test-release.md#68-where-the-seams-are).

## Going deeper

| Want | Read |
| ---- | ---- |
| The goals, the history, what it accomplishes | [1. Project Overview](01-project-overview.md) |
| Topology, processes, trust boundaries, end-to-end walkthroughs | [2. System Architecture](02-system-architecture.md) |
| Every wire format, opcode and recovery sequence | [3. Protocols & API](03-protocols-and-api.md) |
| Microphone to speaker, both screen-share paths, the encryption in detail | [4. Media Pipeline](04-media-pipeline.md) |
| How the app itself is put together | [5. Client Internals](05-client-internals.md) |
| Build, packaging, CI, testing, security | [6. Build, Test & Release](06-build-test-release.md) |
