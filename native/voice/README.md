# `native/voice`

Cargo workspace for voice, call orchestration, chat, E2EE, and audio pipelines. Kept separate from `native/media-engine` so MLS, TLS, and async runtime dependencies never leak into the Electron sidecar build.

## Crates

- `pylon-call-api` / `pylon-call-core` — typed call API and headless voice/video call orchestration.
- `pylon-chat-api` / `pylon-chat-core` — typed chat API and core messaging/session logic.
- `pylon-voice-signal` — voice WebSocket wire protocol and lifecycle state machine.
- `pylon-voice-e2ee` — MLS group membership and frame encryption integration (`pylon-e2ee`).
- `pylon-voice-capture` — microphone capture processing (AEC, NS, AGC).
- `pylon-voice-playout` — receive-side jitter buffer, decoding, and playout.
- `pylon-voice-audio` — audio devices, processing thread, and speaker output (also hosted by `pylon-media-host`).
- `pylon-voice-cli` — headless CLI wrapper around `pylon-call-core` (used by `e2e/` scripts and CI; includes `examples/relay.rs` TCP/UDP fault-injection relay).

## Checks

```sh
native/check.sh
```
