# `native/audio-capture`

N-API Node addon wrapping [`../audio-capture-core`](../audio-capture-core) for the **Electron** client's screen-share audio (WASAPI process loopback on Windows, PipeWire on Linux).

## Status

- Used and packaged by the Electron 0.1.x build (`electron-builder.yml`, `.github/workflows/build.yml`, `release.yml`).
- Not shipped directly by the native client (`pylon-client`), which uses `audio-capture-core` via `native/media-engine` and `native/voice`.

## Build

```sh
npm run build:native
```
