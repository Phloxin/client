#!/bin/bash
# Builds the Linux sidecar against our FFmpeg (ffmpeg-build.sh beside this script) and stages what
# the AppImage and deb ship with it into native/media-engine/dist: pylon-media-host, FFmpeg's
# libraries beside it (each under its soname, as a plain file), and the licence texts
# (FFmpeg's, dav1d's, which is linked into libavcodec, and those of libopus, sonora and nnnoiseless,
# which are linked into the sidecar statically).
# electron-builder.yml copies that folder to <resources>/media-engine, where a packaged app looks
# for the sidecar (src/main/mediaEngineHost.js). The Linux twin of windows/stage-sidecar.ps1. Run
# by `npm run build:media-engine:linux`; arguments after `--` reach this script:
#
#   npm run build:media-engine:linux -- [--ffmpeg-dir <prefix>] [--target-dir <dir>] [--no-build]
#
#   --ffmpeg-dir  the FFmpeg install prefix of ffmpeg-build.sh; default $FFMPEG_DIR
#   --target-dir  cargo's target directory; default $CARGO_TARGET_DIR, else native/media-engine/target
#   --no-build    stage the sidecar already in <target dir>/release, do not run cargo
#
# The sidecar and the libraries get the run path $ORIGIN (patchelf), so they find each other in
# that folder and nothing else of ours. libva, libdrm, PipeWire, libEGL, glibc and the VA-API
# driver are the user's system's. The folder is emptied first, except its tracked .gitkeep. After
# staging, `ldd` must find every FFmpeg library in that folder, nothing missing and no shared
# libopus, and the sidecar must answer `hello` with LD_LIBRARY_PATH unset, an audio backend
# listed, the `voice` object a sidecar built with the `voice` feature has, and the `video` object
# of one built with `video` (check-hello-video.cjs), or the script fails.
#
# Needs, besides ffmpeg-build.sh's: cargo, clang's libclang (the bindings), cmake (the libopus
# that the opusic-sys crate carries is built with it), PipeWire's and libEGL's development files,
# patchelf, node (reads `cargo metadata`) (on Ubuntu: libclang-dev cmake libpipewire-0.3-dev
# libegl-dev patchelf).
set -e -o pipefail
here=$(cd "$(dirname "$0")" && pwd)
engine=$(dirname "$here")
dist=$engine/dist
ffmpeg=${FFMPEG_DIR:-}
target=${CARGO_TARGET_DIR:-}
build=1
while [ $# -gt 0 ]; do
  case $1 in
    --ffmpeg-dir) ffmpeg=${2:?--ffmpeg-dir needs a directory}; shift 2 ;;
    --target-dir) target=${2:?--target-dir needs a directory}; shift 2 ;;
    --no-build) build=0; shift ;;
    *) echo "unknown argument $1" >&2; exit 2 ;;
  esac
done
[ -n "$ffmpeg" ] || { echo 'no FFmpeg: pass --ffmpeg-dir <prefix> or set FFMPEG_DIR (linux/ffmpeg-build.sh)' >&2; exit 1; }
ffmpeg=$(cd "$ffmpeg" && pwd)
[ -n "$target" ] || target=$engine/target
compgen -G "$ffmpeg/lib/libavcodec.so.*" >/dev/null || { echo "no FFmpeg libraries in $ffmpeg/lib" >&2; exit 1; }
[ -f "$ffmpeg/share/licenses/COPYING.LGPLv2.1" ] || {
  echo "no $ffmpeg/share/licenses/COPYING.LGPLv2.1 (a prefix from the current ffmpeg-build.sh has it)" >&2; exit 1; }

if [ "$build" = 1 ]; then
  # ffmpeg-sys-next takes the headers and libraries from FFMPEG_DIR; the features are the Nix
  # package's (nix/media-engine.nix): `voice` is the call's microphone and playout, `video` the
  # received pictures decoded and handed out on the frame channel.
  (cd "$engine" && FFMPEG_DIR=$ffmpeg CARGO_TARGET_DIR=$target \
    PKG_CONFIG_PATH=$ffmpeg/lib/pkgconfig${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH} \
    cargo build --release --locked --features pylon-media-host/capture,pylon-media-host/voice,pylon-media-host/video)
fi
exe=$target/release/pylon-media-host
[ -x "$exe" ] || { echo "no sidecar at $exe" >&2; exit 1; }
# The licence texts of what is linked into the sidecar statically besides FFmpeg's own: libopus
# (the opusic-sys crate), and the microphone's echo canceller and noise suppressor (the sonora
# crates, which carry one identical text, and nnnoiseless). Each comes from the crate the sidecar
# was built with: cargo says where that crate's source is. The ${...} below is JavaScript's.
# shellcheck disable=SC2016
licences=$(cd "$engine" && cargo metadata --format-version 1 --locked \
  --features pylon-media-host/capture,pylon-media-host/voice,pylon-media-host/video \
  --filter-platform "$(rustc -vV | sed -n 's/^host: //p')" |
  node -e '
    const path = require("path");
    const packages = JSON.parse(require("fs").readFileSync(0, "utf8")).packages;
    for (const [crate, file] of [["opusic-sys", "opus/COPYING"], ["sonora", "LICENSE"], ["nnnoiseless", "COPYING"]]) {
      const found = packages.filter((p) => p.name === crate);
      if (found.length !== 1) throw new Error(`${found.length} ${crate} crates in the build`);
      console.log(path.join(path.dirname(found[0].manifest_path), file));
    }
  ')
{ read -r opus_licence; read -r sonora_licence; read -r nnnoiseless_licence; } <<<"$licences"
for f in "$opus_licence" "$sonora_licence" "$nnnoiseless_licence"; do
  [ -f "$f" ] || { echo "no licence text at $f" >&2; exit 1; }
done

install -d -m755 "$dist"
find "$dist" -mindepth 1 -maxdepth 1 ! -name .gitkeep -exec rm -rf {} +
install -m755 "$exe" "$dist/pylon-media-host"
strip "$dist/pylon-media-host"
# The libraries from the FFmpeg prefix (what the sidecar was linked against), one file each, named
# by its soname: the name the sidecar asks for.
for f in "$ffmpeg"/lib/lib*.so.*; do
  [ -L "$f" ] && continue
  soname=$(objdump -p "$f" | awk '$1 == "SONAME" { print $2 }')
  [ -n "$soname" ] || { echo "no soname in $f" >&2; exit 1; }
  install -m755 "$f" "$dist/$soname"
done
for f in "$dist"/pylon-media-host "$dist"/lib*.so.*; do
  # The literal $ORIGIN, which the dynamic loader expands to the file's own folder.
  # shellcheck disable=SC2016
  patchelf --set-rpath '$ORIGIN' "$f"
done
install -d -m755 "$dist/licenses"
install -m644 "$ffmpeg"/share/licenses/* "$dist/licenses/"
install -m644 "$opus_licence" "$dist/licenses/libopus-COPYING"
install -m644 "$sonora_licence" "$dist/licenses/sonora-LICENSE"
install -m644 "$nnnoiseless_licence" "$dist/licenses/nnnoiseless-COPYING"
install -m644 "$here/FFMPEG-NOTICE.txt" "$dist/"

# The checks, with nothing of ours on the library path.
staged=$dist/pylon-media-host
links=$(env -u LD_LIBRARY_PATH ldd "$staged")
echo "ldd $staged:"
echo "$links"
if grep -q 'not found' <<<"$links"; then echo 'the staged sidecar is missing a library' >&2; exit 1; fi
for lib in libavcodec libavfilter libavutil; do
  grep -q -E "^\s*$lib\.so\.[0-9]+ => $dist/" <<<"$links" || {
    echo "$lib is not taken from $dist" >&2; exit 1; }
done
# libopus is in the sidecar itself, and our FFmpeg has no Opus: neither may ask for the system's.
if grep -q 'libopus' <<<"$links"; then echo 'the staged sidecar loads a shared libopus' >&2; exit 1; fi
hello=$(printf '{"hello":{"protocol":1}}\n' | env -u LD_LIBRARY_PATH "$staged" 2>/dev/null | grep -m1 '^{"hello"' || true)
[ -n "$hello" ] || { echo 'the staged sidecar did not answer hello' >&2; exit 1; }
# A sidecar built with `capture` names the OS audio capture it has.
grep -q -E '"audio_backends": *\[ *"' <<<"$hello" || {
  echo "the staged sidecar lists no audio backend: $hello" >&2; exit 1; }
# A sidecar built with `voice` carries a `voice` object (the app uses native voice only then).
grep -q -E '"voice": *\{' <<<"$hello" || {
  echo "the staged sidecar has no voice (built without the voice feature?): $hello" >&2; exit 1; }
# A sidecar built with `video` says which codecs it decodes in software.
node "$here/check-hello-video.cjs" <<<"$hello" || { echo "the staged sidecar's hello: $hello" >&2; exit 1; }

echo "staged in $dist:"
(cd "$dist" && find . -type f ! -name .gitkeep -printf '  %P  %s\n' | sort)
echo "hello: $hello"
