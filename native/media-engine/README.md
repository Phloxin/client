# `native/media-engine`

Cargo workspace for the native media engine (WebRTC media via `str0m`, FFmpeg encode/decode/files, screen/camera/audio capture, and video presentation).

## Contents

- `pylon-media` — core media engine library (linked into `pylon-client`, `pylon-voice-cli`, and `pylon-media-host`).
- `pylon-media-host` — sidecar binary for the Electron 0.1.x native media path (`PROTOCOL.md`).
- `pylon-video-output` — backend-agnostic types and traits for presented video frames.
- `pylon-video-count` — headless `pylon-video-output` sink used for tests and CI.
- `vendor/str0m` — git submodule pinned to the Pylon `str0m` fork (`pylon-native-client`).
- `linux/`, `windows/`, `*.patch` — patched LGPL FFmpeg build scripts and staging helpers (see `windows/ffmpeg.md`).
- `shell.nix` — standalone Nix shell with patched FFmpeg and native media dependencies.

## Build & checks

Build scripts in `package.json`: `build:media-engine:linux` and `build:media-engine:win`.
Run full workspace checks via `native/check.sh`.
