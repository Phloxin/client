# `native/frame-bridge`

Linux-only N-API addon for the **Electron** client's end of the `pylon-media-host` frame channel (Unix socket pair passing decoded video frames and DMA-BUF descriptors).

## Status

- Used and packaged by the Electron 0.1.x Linux build (`electron-builder.yml`, `src/main/frameBridgePath.js`, `.github/workflows/build.yml`, `release.yml`).
- Not used by the native client (`pylon-client`).

## Build

```sh
bash native/media-engine/linux/build-frame-bridge.sh
```

Produces `native/frame-bridge/frame-bridge.linux-x64-gnu.node`.
