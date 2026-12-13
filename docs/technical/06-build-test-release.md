# 6. Build, Test & Release

A single `npm install` has to produce an app that contains JavaScript, a WASM
cryptography module, an N-API audio addon, and a standalone Rust media sidecar
linked against a custom FFmpeg build — for three operating systems. This
document covers how that is organised, how it is verified, and how it ships.

---

## 6.1 Toolchain and prerequisites

| Requirement | Version | Needed for |
| ----------- | ------- | ---------- |
| Node.js | `>=22.12 <25` | Everything |
| npm | `>=10` | Everything |
| Rust toolchain | stable, + `wasm32-unknown-unknown` | The audio addon, the E2EE WASM, the media engine |
| `wasm-bindgen-cli` | **exactly** the version `pylon-e2ee/Cargo.lock` pins | The E2EE WASM (a mismatch produces broken glue, so CI reads the version out of the lockfile) |
| FFmpeg build deps | MSYS2/UCRT64 on Windows; nasm, libva, libdrm, libegl, libclang on Linux | The media engine's lean LGPL FFmpeg |
| CMake | 3.16 or later | The media engine's libopus, which the `opusic-sys` crate builds from the source it carries and links into the sidecar statically |
| Nix (optional) | flakes enabled | `nix develop` dev shell and a reproducible package |

A prebuilt Windows binary of the audio addon is committed, so a plain
`npm install` + `npm run dev` works on Windows without Rust. The media engine is
optional at runtime: without a staged sidecar the app simply has no native share
path and falls back to Chromium.

## 6.2 Build graph

```mermaid
flowchart TB
  NPM["npm install"] --> PI["postinstall.cjs<br/>build/link the audio addon,<br/>rebuild for Electron's ABI"]
  SUB["git submodules"] --> E2EE["pylon-e2ee<br/>(MLS + frame crypto)"]
  SUB --> STR["str0m fork<br/>(WebRTC for the sidecar)"]
  E2EE -->|"npm run build:e2ee<br/>wasm-bindgen"| PKG["lib/e2ee/pkg/<br/>pylon_e2ee.js + .wasm<br/><i>gitignored, generated</i>"]
  FF["ffmpeg-build.sh<br/>(lean LGPL build,<br/>NVENC/VAAPI patches)"] --> SC
  STR --> SC["cargo build --release<br/>pylon-media-host"]
  SC -->|"stage-sidecar.ps1 / .sh"| DIST["native/media-engine/dist/<br/>binary + libs + licences"]
  PI --> EV
  PKG --> EV["electron-vite build<br/>main · preload · renderer"]
  EV --> EB["electron-builder"]
  DIST -->|"extraResources → resources/media-engine"| EB
  EB --> OUT["NSIS · dmg · AppImage · deb · snap"]
```

### npm scripts

| Script | Does |
| ------ | ---- |
| `dev` | `electron-vite dev` — HMR renderer, reloading main |
| `build` | `electron-vite build` → `out/` |
| `build:win` / `:mac` / `:linux` | build + `electron-builder` for that platform |
| `build:unpack` | build + `electron-builder --dir` (no installer — fastest way to test a packaged layout) |
| `build:e2ee` | WASM from the `pylon-e2ee` submodule (`PYLON_E2EE_DIR` points at another checkout) |
| `build:native` | Rebuild the Rust audio addon |
| `build:media-engine` | `cargo build --release` for the sidecar |
| `build:media-engine:win` / `:linux` | Build **and stage** the sidecar with its libraries and licence texts into `native/media-engine/dist` |
| `lint` / `format` | ESLint (cached) / Prettier |
| `start` | Preview a built app |

### electron-vite configuration

Three concerns, three decisions worth knowing:

- `externalizeDepsPlugin()` on main and preload, so native modules
  (`uiohook-napi`, `audio-capture`) are **loaded at runtime from
  `node_modules`** rather than bundled by Rollup — Rollup cannot bundle a
  `.node` binary.
- A second main entry, `audioCaptureHost`, because it is forked as a separate
  utility process and therefore needs its own bundle.
- `worker: { format: 'es' }` for the renderer, because the E2EE worker imports
  its WASM glue as an ES module.

### Packaging

[`electron-builder.yml`](../../electron-builder.yml):

| Target | Artifacts |
| ------ | --------- |
| Windows | NSIS installer — not one-click, per-user by default, installation directory changeable, elevation allowed |
| macOS | dmg, with camera / microphone / audio-capture / documents / downloads usage descriptions; notarisation off |
| Linux | AppImage, deb, snap |

- `asarUnpack`: `resources/**` and `**/*.node` — native modules must live
  outside the asar to be `dlopen`-able.
- `extraResources`: `native/media-engine/dist` → `resources/media-engine`, which
  is where [`mediaEngineHost.js`](../../src/main/mediaEngineHost.js) looks in a
  packaged app. When nothing is staged, the folder holds only its placeholder and
  the app ships without a sidecar.
- `files` excludes `native/**` and `pylon-e2ee/**`: the addon ships as the built
  copy under `node_modules`, and only the *generated* WASM is bundled — never the
  Rust sources.
- `protocols` registers the `pylon` scheme for invite deep links.

### Nix

[`flake.nix`](../../flake.nix) provides a package and a dev shell. Two details
are instructive:

- Flakes fetched as `github:` tarballs **do not carry git submodules**, so the
  flake pins the same `pylon-e2ee` and `str0m` commits as inputs, with a comment
  to bump them whenever the submodule moves.
- The dev shell wraps nixpkgs' Electron to add `libva` to `LD_LIBRARY_PATH`.
  Chromium `dlopen`s `libva.so.2` for VAAPI; without it the GPU process silently
  falls back to software WebRTC codecs, which **drops hardware H.264 High
  (`64001f`) from the advertised RTP capabilities** — and mediasoup then fails to
  consume High-profile producers with "No compatible media codecs". A
  twenty-line wrapper for a failure that would otherwise look like a protocol
  bug.

## 6.3 Continuous integration

[`.github/workflows/build.yml`](../../.github/workflows/build.yml) runs on every
pull request to `main` (skipping docs-only changes), on a three-OS matrix, with
a `build-status` job that gates the merge.

```mermaid
flowchart LR
  PR["Pull request"] --> M{"matrix"}
  M --> W["windows-latest<br/>60 min"]
  M --> L["ubuntu-latest<br/>45 min"]
  M --> MAC["macos-latest<br/>30 min"]
  W --> S["build-status gate"]
  L --> S
  MAC --> S
```

Each job: checkout **with submodules** → Node 22 → platform build deps → restore
Electron/electron-builder caches → Rust toolchain with the wasm target → Rust
build cache for three workspaces → read `wasm-bindgen` version from
`Cargo.lock` and install exactly that → `npm ci` → build E2EE WASM → build and
**load-check** the audio addon → build/stage the media engine → package.

The FFmpeg build is cached on the hash of its recipe **plus its patches plus the
runner's distribution** (the Linux libraries link the runner's `libva`, `libdrm`
and glibc), and saved immediately after it succeeds so a later failure in the job
does not throw away twenty minutes of work.

### Packaged-artifact smoke tests

CI does not stop at "it packaged". For every Linux artifact — the unpacked app,
the AppImage *and* the deb — it:

1. asserts the sidecar binary is present and executable,
2. runs `ldd` with `LD_LIBRARY_PATH` unset and fails on any `not found`,
3. asserts `libavcodec`, `libavfilter` and `libavutil` resolve **to the
   artifact's own directory** (`$ORIGIN`), not to the system,
4. pipes `{"hello":{"protocol":1}}` into the binary and requires a `hello` back
   that lists an audio backend (`audio_backends`, which only a build with the
   `capture` feature fills).

Windows does the same, additionally **stripping every PATH entry containing
`avcodec-*.dll`** first, to prove the DLLs are found beside the executable
rather than inherited from the build machine. These are exactly the failures that
do not reproduce on a developer's machine — and the one class of bug that only
ever appears for users.

## 6.4 Testing strategy

There is no test framework, no runner config, no fixtures and no mocking
library. There are **85 self-check files** (~20,600 lines) that run under
`node --test` and fail loudly via `node:assert`.

```bash
node --test src/renderer/src/lib/soup/protocol.test.mjs   # one file
node --test src/renderer/src/lib/**/*.test.mjs            # a subtree
```

The strategy is a direct consequence of the architecture: logic that is worth
testing was made pure so it *could* be tested without a browser.

| Area | Representative checks |
| ---- | --------------------- |
| Voice protocol | `soup/protocol.test.mjs` (1,916 lines): encoders, the request/answer matcher, channel snapshot/delta bookkeeping, close-code classification, stream request pairing, view-role → sink config |
| Shell state | `tabs.test.mjs` (1,047 lines): every pane/preview/split invariant |
| Media policy | `screenVideoProfile`, `nativeShareBitrate`, `nativeCodec`, `shareRate`, `micGraph`, `micRepublishScope`, `voiceAudio`, `streamStats`, `streamView`, `streamTiles`, `watchIntent`, `cropFrame` |
| Recovery | `mediaRecovery`, `voiceRecoveryState`, `screenShareRecovery`, `engineWaiters` |
| Protocol-adjacent | `activities/frames`, `activities/bridge`, `activities/sessionStore`, `activities/rooms`, `whiteboardNet`, `watchTogether`, `luckySevenSteps`, `codewordsSteps` |
| Main process | `session`, `desktopSession`, `captureTarget`, `screenSourceMatch`, `windowFollow`, `openRequest`, `previewRequest`, `nativeShareSource`, `mediaEngineHost`, `osNotifications`, `attention` |
| Pure utilities | `markdownParse`, `messageLength`, `permissions.check.mjs`, `invite`, `dm`, `dmCall`, `callMessages`, `menuPosition`, `mermaidSize`, `textPreview`, `attachments`, `rings`, `autoIdle`, `serialQueue`, `uiSettings`, `useWheelSlider`, `http`, `auth`, `serverConfig`, `e2ee/engineKids` |

### What the self-checks cannot cover

Two things, each with its own purpose-built harness:

**The composer DOM check** ([`scripts/composer-dom-check/`](../../scripts/composer-dom-check/)) —
sizing, scrolling, IME composition, clipboard, drag-and-drop and focus. It
builds the real `ComposerEditor` and `ChatPanel` with the app's own CSS and
drives them **through Chromium's real input pipeline** (Chrome DevTools Protocol
key, mouse, drag and IME events, and the system clipboard read by an actual
`Ctrl+V`) in headless Electron under Xvfb. No backend, no account, no sound.
Each check states the condition it holds the editor to and prints one line.

```bash
nix shell nixpkgs#xvfb-run -c xvfb-run -a -s "-screen 0 1600x1000x24" \
  nix develop -c node scripts/composer-dom-check/run.mjs [filter]
```

**The in-app test harness** — `PYLON_TEST=1` installs `window.pylonTest`
([`lib/testHooks.js`](../../src/renderer/src/lib/testHooks.js)) and switches OS
notifications into record-instead-of-show mode, so notification behaviour can be
asserted without popups appearing on a developer's desktop.

And for encrypted media, where inspection is impossible by design, the E2EE
module ships its own instrumentation: per-transform frame and drop counters, a
`static` key mode, a `passthrough` mode, and timed frame capture to a documented
binary format that the `pylon-e2ee` crate's `capture` example verifies
([§4.8](04-media-pipeline.md#debugging-encrypted-media)).

### Honest assessment

What this strategy covers well: wire formats, state machines, recovery policy,
layout maths, permission arithmetic, framing — the places where a bug is silent
and expensive.

What it does not cover: React rendering (no component tests), real
end-to-end flows against a live backend (no integration suite in CI), and
anything requiring a second real client. Those are verified by hand, which is
viable at two developers and a release every couple of weeks, and is the first
thing that would need to change if the team grew. CI builds and smoke-tests
artifacts; it does **not** run the self-checks today — they are run locally,
which is a known gap rather than a design position.

## 6.5 Release flow

[`.github/workflows/release.yml`](../../.github/workflows/release.yml) is
`workflow_dispatch` only — releases are deliberate, never a side effect of a
merge.

```mermaid
flowchart TB
  D["workflow_dispatch<br/>(description, release_tag?, replace_existing_assets?)"] --> B["Build matrix<br/>(same steps as CI)"]
  B --> V{"tag checks"}
  V -->|"tag ≠ package.json version"| F1["fail"]
  V -->|"tag exists, replace not set"| F2["fail"]
  V -->|"tag exists at another commit"| F3["fail"]
  V -->|"ok"| T["create and push the tag"]
  T --> A["download all artifacts"]
  A --> R["GitHub Release<br/>exe · msi · dmg · zip · AppImage · deb · snap<br/>+ latest*.yml + .blockmap"]
```

The guards exist because a release that disagrees with `package.json`, or that
silently re-points an existing tag, is the kind of mistake that is discovered by
users. `latest*.yml` and `.blockmap` are uploaded because `electron-updater`
needs them — the blockmap is what makes differential downloads possible.

### Auto-update

[`main/updater.js`](../../src/main/updater.js), with two deliberate policies:

- `autoDownload = false` — **nothing downloads unattended.** The flow is user
  driven from General settings: Check → Download → Restart & Install.
- `autoInstallOnAppQuit = true` — a *downloaded* update installs on quit, so
  "keep working, install when I close it" needs no extra wiring.

A launch-time check (opt-out) is **silent**: only `available` surfaces, as a
popup. The checking / not-available / error chatter is suppressed so it never
disturbs the settings UI or the user when there is nothing new. Progress and
status are broadcast to all windows, so a pop-out does not show stale state.

## 6.6 Developer environment switches

Dev-only switches are compile-time-guarded (`import.meta.env.DEV`) and therefore
**absent from packaged builds**:

| Variable | Effect |
| -------- | ------ |
| `PYLON_INSECURE=1` | Talk `http`/`ws` instead of `https`/`wss` (a TLS-less test box) |
| `PYLON_VOICE_ENDPOINT=ws://host:port` | Dial that voice node instead of the one the ticket names |
| `PREFER_SCREENSHARE_CODEC=H264\|AV1\|VP9\|VP8` | Put that codec first in the share ladder |
| `PYLON_NATIVE_SHARE=screen\|file:<path>\|pattern:WxH@fps\|off` | Force the native share source — including a file or a GPU-drawn test pattern, so the engine can be exercised with no screen at all |
| `PYLON_NATIVE_PREVIEW` | Preview size and rate for the native path |
| `PYLON_WINDOW_BUTTONS=show\|hide` | Override title-bar button detection on Linux |
| `PYLON_TEST=1` | Install `window.pylonTest`; record notifications instead of showing them |

Sidecar-side (also available in production, for support):

| Variable | Effect |
| -------- | ------ |
| `PYLON_MEDIA_LOG` | `tracing` env-filter for the sidecar's stderr. **Key bytes are never logged** |
| `PYLON_MEDIA_PRIORITY` | `off` / `cpu` / `gpu-thread` / `all` — what the sidecar asks Windows for without elevation; every refusal is logged and ignored |
| `PYLON_MEDIA_WAIT` | `sleep` / `event` / `spin` — how the send loop waits |
| `PYLON_MEDIA_MIN_UPDATE_MS` | Screen capture's least update interval (`frame`, `off`, or a number) |
| `PYLON_MEDIA_ENCODE_TIMING=1` | One `encode timing:` line per second with per-stage medians and maxima |
| `PYLON_MEDIA_ENCODER_OPTIONS` | `key=value` libavcodec options applied after the sidecar's own |

Every one of these is documented where it is read, with the measurement that
justified its default — see
[`PROTOCOL.md`](../../native/media-engine/PROTOCOL.md) for the frame-rate numbers
behind `PYLON_MEDIA_MIN_UPDATE_MS`.

## 6.7 Security posture

| Layer | Measure |
| ----- | ------- |
| Renderer | `contextIsolation` on; no Node in the page; strict CSP (`default-src 'self'`, no remote scripts, `wasm-unsafe-eval` only for RNNoise, YouTube frames only for embeds); `setWindowOpenHandler` allows exactly one child window |
| Credentials | Tokens never leave the main process or touch disk; bookmarks encrypted with the OS keychain; refresh rotation serialised so a single-use token is never spent twice; credential endpoints excluded from the header hook |
| Transport | TLS for REST and both sockets; the insecure switch is compiled out of releases; WebTransport pins the server certificate by SHA-256 hash from the ticket |
| Media | Mandatory end-to-end encryption; AEAD associated data binds format and source so the server cannot cross-wire one source into another; replay window; epoch retirement; key material confined to a Worker and the sidecar |
| Logging | Keys, tokens and refresh tokens are never logged; request logging redacts credentials; screen previews and their dimensions are never logged; production diagnostics capture warnings and errors only, not the general log stream |
| Activities | Bundles run in `sandbox="allow-scripts"` with their own `default-src 'none'` CSP — no network of their own; actions are size-capped and validated; authority is server-side |
| Supply chain | `wasm-bindgen` pinned to the exact version `pylon-e2ee/Cargo.lock` names; submodules pinned by commit in both git and the flake; `package-lock.json` committed and CI uses `npm ci`. An `allowScripts` block in `package.json` records which dependencies are expected to run install scripts (`esbuild`, `uiohook-napi`; `electron-winstaller` denied) — note that no tool currently consumes it, so it documents intent rather than enforcing it |
| Updates | Nothing downloads unattended; artifacts are built in CI from a tagged commit |

## 6.8 Where the seams are

An honest list of the things a maintainer should know, because every one of them
is a deliberate trade rather than an oversight:

| Seam | Why it is like this | What would change it |
| ---- | ------------------- | -------------------- |
| `Main.jsx` is ~5,200 lines | It is wiring between things that must stay consistent; splitting the socket from the state it feeds previously caused the bug class this design prevents | A state container that preserves single-ownership — not a file split for its own sake |
| Two screen-share paths | The native path cannot cover every platform/compositor combination, and Chromium is the fallback | Native coverage everywhere, which is not reachable today |
| Self-checks do not run in CI | CI is already a 45–60 minute three-OS build; the checks are fast locally | A separate, fast `node --test` job — the cheapest available improvement |
| No component or integration tests | Two developers, manual verification, a release every two weeks | Team growth, or a backend test fixture that can host a second client |
| Chat is not E2EE | Searchable history, moderation and server-authoritative activities need plaintext | A design that accepts losing those, which was not the product the project set out to build |
| `CSS-ARCHITECTURE.md` lists an older theme set | It predates the current catalogue | `themeUtils.js` is authoritative; the doc needs a pass |
| One voice node per server | The design target is tens of users, not thousands | Multi-node routing, which the ticket's `voice_endpoint` already leaves room for |

---

Back to the [documentation index](README.md), or to
[Project Overview](01-project-overview.md).
