# `native/packaging`

Staging, packaging, and verification assets for native client (`pylon-client` + `pylon-web-helper`) releases.

## Files

- `stage-linux.sh` / `stage-windows.ps1` — stage built binaries, CEF runtime, FFmpeg libs, and license notices.
- `verify-linux.sh` / `verify-windows.ps1` — verify packaged artifacts, layout, versions, and helper IPC handshake.
- `electron-builder-native.yml` — Linux/Windows package config used for native installers.
- `apparmor-profile` — Linux AppArmor profile for `pylon` and `pylon-web-helper`.
- `nsis-hooks.nsh` — Windows NSIS installer hooks.

Used by `.github/workflows/native-release.yml`.
