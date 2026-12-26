# `native/audio-capture-core`

Shared plain-Rust crate for OS audio capture (PipeWire on Linux, WASAPI process loopback on Windows) without N-API dependencies.

## Used by

- `native/audio-capture` — Electron N-API addon.
- `native/media-engine` (`pylon-media`) and `native/voice` — native client and media sidecar.

## Checks

```sh
cd native/audio-capture-core
cargo test --locked
```

Also run by `native/check.sh` (`audio-capture-core`).
