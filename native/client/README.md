# `native/client`

Cargo workspace for the native GPUI desktop client.

## Crates

- `pylon-client` — main desktop application binary (`pylon-client`, packaged as `pylon`).
- `pylon-client-host` — platform integration: supervisor, crash logs, Electron 0.1 migration, signed auto-updater, and Windows install helpers.
- `pylon-client-state` — application state, view models, and chat/updater state.
- `pylon-ui` — shared GPUI UI kit and widgets (with `examples/` galleries).
- `pylon-video-layer` — native video presentation layer (Linux Wayland/VA-API DMA-BUF, Windows D3D11/DirectComposition).
- `pylon-emoji`, `pylon-global-keys`, `pylon-highlight`, `pylon-markdown` — focused support crates.
- `pylon-native-viewer` — standalone dev/scorecard viewer binary for testing `pylon-video-layer` and `pylon-call-core` (not shipped in releases).
- `vendor/gpui` — git submodule pinned to the Pylon GPUI fork (`pylon-native-client`).

## Checks

```sh
native/check.sh
```

Release builds are handled by `.github/workflows/native-release.yml` and `nix/package.nix`.
