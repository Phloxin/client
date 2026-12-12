# Pylon — Technical Documentation

This directory is the long-form engineering documentation for the Pylon desktop
client: what the project set out to do, how it is built, the protocols it speaks,
and how a frame of audio or a line of chat actually gets from one person's
machine to another's.

The root [`README.md`](../../README.md) is the short tour (features, tech stack,
how to run it). These documents are the deep version — the ones to read before a
design discussion, or before changing a subsystem you haven't touched in two
months.

## Reading order

| # | Document | What it covers |
| - | -------- | -------------- |
| 0 | [**The Short Version**](00-the-short-version.md) | **Start here.** The whole project in one readable document: the problems that motivated it, the three pieces of the system, what each connection is for, how two people end up talking, how it stays connected, and the questions the design invites. No subsystem detail. |
| 1 | [Project Overview](01-project-overview.md) | The problem, the goals and non-goals, the design principles, the development timeline release by release, and what the finished system accomplishes. |
| 2 | [System Architecture](02-system-architecture.md) | The deployment topology (client, backend, voice node, TURN, activity rooms), the four communication planes, the process model inside the client, and the trust boundaries. |
| 3 | [Protocols & API](03-protocols-and-api.md) | The REST API, the event socket (`/ws`), the voice signalling socket (`/voice`), the activity room protocol over WebTransport, close codes, versioning, and the full connect/reconnect lifecycles. |
| 4 | [Media Pipeline](04-media-pipeline.md) | Microphone capture through to playback, the SFU model, both screen-share paths (Chromium and the native Rust engine), codec and bandwidth strategy, per-app audio capture, and end-to-end encryption with MLS. |
| 5 | [Client Internals](05-client-internals.md) | Electron main process, the preload bridge, the IPC surface, the renderer's state ownership, the tab/pane shell, theming, settings persistence, OS integration, and the activities sandbox. |
| 6 | [Build, Test & Release](06-build-test-release.md) | The multi-language build graph, packaging for three platforms, CI, the release and auto-update flow, the testing strategy, and the security posture. |

A glossary of recurring terms is at the end of
[System Architecture](02-system-architecture.md#glossary).

## Scope note: this repository is the client

Pylon is two codebases:

- **`Phloxin/client`** (this repository) — the Electron/React desktop
  application, the native Rust modules it ships, and the E2EE library bindings.
- **the backend** — a separate Rust workspace that serves the REST API, the
  event socket, the voice nodes (SFU), the file store, and the activity room
  server. Its crates are referenced by name throughout these documents
  (`pylon-voice`, `pylon-sfu`, `crates/utils`, …) because the client's protocol
  modules cite them as the source of truth.

Everything written here about the server describes **the contract the client
depends on** — the wire formats, the handshakes, the state machines, the
guarantees — which the client enforces, parses and tests against. Where a
statement is about server-side implementation rather than the observable
contract, it is marked *(server side)*. The authoritative server-side documents
(`docs/API.md`, the protocol plans) live in the backend repository.

## Conventions used in these documents

- Diagrams are [Mermaid](https://mermaid.js.org) fenced blocks. GitHub, VS Code
  and most Markdown previewers render them inline; no image files to keep in sync.
- File references are repository-relative links, e.g.
  [`src/renderer/src/lib/soup/protocol.js`](../../src/renderer/src/lib/soup/protocol.js).
- "Client" means the desktop app; "backend" means the API/event server;
  "node" means a voice node (one SFU process); "peer" or "client record" means
  another user as the roster sees them.
- Code excerpts are illustrative. The cited file is always the source of truth —
  if the two disagree, the file is right and the document is stale.

## Keeping this current

These documents describe `0.1.8` (December 2026). They are written to be edited:
each subsystem has its own section, and each section names the files it
describes, so a change to a file has an obvious documentation home. The fastest
way to check whether a section has drifted is to read the header comment of the
file it names — this project keeps its design rationale in those headers, and
they are kept honest by the self-checks beside them.
