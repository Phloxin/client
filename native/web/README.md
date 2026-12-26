# `native/web`

Cargo workspace for sandboxed off-screen CEF rendering used by activities bundles and YouTube playback in the native client.

## Crates

- `pylon-web-ipc` — IPC protocol, shared memory frames, input, and audio types.
- `pylon-web-host` — library used by `pylon-client` to manage the helper process (`fake-helper` supports tests without CEF).
- `pylon-web-helper` — separate helper process hosting CEF (downloads ~180–340 MB into gitignored `cef/` on first build).

## Scripts & checks

- `in-rig.sh` — runs real-CEF engine tests inside an isolated display rig (`e2e/rig`).
- `cargo test -p pylon-web-ipc -p pylon-web-host` runs tests without needing CEF.
- Full checks (including real-engine tests when `e2e/rig` is present) run via `native/check.sh`.
