#!/usr/bin/env bash
# Stages the native Linux client, LGPL FFmpeg libraries, CEF helper/runtime,
# and licence texts into a fresh directory ready for `electron-builder --prepackaged`,
# and optionally invokes electron-builder once to produce both AppImage and .deb
# together with a combined `latest-linux.yml`.
#
# Usage:
#   native/packaging/stage-linux.sh [options]
#
# Options:
#   --out-dir <dir>           Fresh staging/build directory (default: native/packaging/out/linux)
#   --ffmpeg-dir <prefix>     FFmpeg install prefix from ffmpeg-build.sh (default: $FFMPEG_DIR)
#   --cef-dir <dir>           CEF runtime directory (default: native/web/cef/<ver>/cef_linux_x86_64)
#   --client-bin <path>       Built pylon-client binary (default: native/client/target/release/pylon-client)
#   --helper-bin <path>       Built pylon-web-helper binary (default: native/web/target/release/pylon-web-helper)
#   --electron-builder <path> Path to electron-builder cli.js or binary
#   --compression <level>     Optional electron-builder compression override (store|normal|maximum)
#   --build                   Run electron-builder --linux AppImage deb after staging
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo=$(cd "$here/../.." && pwd)

out_dir="$here/out/linux"
ffmpeg_dir="${FFMPEG_DIR:-}"
cef_dir=""
client_bin="$repo/native/client/target/release/pylon-client"
helper_bin="$repo/native/web/target/release/pylon-web-helper"
eb_cli=""
compression=""
do_build=0

while [ $# -gt 0 ]; do
  case "$1" in
    --out-dir) out_dir=${2:?--out-dir requires a directory}; shift 2 ;;
    --ffmpeg-dir) ffmpeg_dir=${2:?--ffmpeg-dir requires a directory}; shift 2 ;;
    --cef-dir) cef_dir=${2:?--cef-dir requires a directory}; shift 2 ;;
    --client-bin) client_bin=${2:?--client-bin requires a file}; shift 2 ;;
    --helper-bin) helper_bin=${2:?--helper-bin requires a file}; shift 2 ;;
    --electron-builder) eb_cli=${2:?--electron-builder requires a path}; shift 2 ;;
    --compression) compression=${2:?--compression requires a value}; shift 2 ;;
    --build) do_build=1; shift ;;
    -h|--help)
      sed -n '2,18p' "${BASH_SOURCE[0]}"
      exit 0
      ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done

# Read package version strictly from native/client/pylon-client/Cargo.toml.
version=$(awk '
  /^\[package\]/ { in_pkg = 1; next }
  /^\[/ { in_pkg = 0 }
  in_pkg && /^[[:space:]]*version[[:space:]]*=/ {
    gsub(/.*=[[:space:]]*"|".*/, "")
    print
    exit
  }
' "$repo/native/client/pylon-client/Cargo.toml")
[ -n "$version" ] || { echo "failed to read version from native/client/pylon-client/Cargo.toml" >&2; exit 1; }

# Read pinned CEF version from native/web/Cargo.lock (`cef-dll-sys` version after `+`).
cef_version=$(awk '
  /^\[\[package\]\]/ { in_pkg = 1; is_cef = 0; next }
  in_pkg && /^name = "cef-dll-sys"$/ { is_cef = 1; next }
  is_cef && /^version = / {
    gsub(/^version = "|".*$/, "")
    sub(/^[^+]*\+/, "")
    print
    exit
  }
' "$repo/native/web/Cargo.lock")
[ -n "$cef_version" ] || { echo "failed to read cef-dll-sys version from native/web/Cargo.lock" >&2; exit 1; }

[ -n "$ffmpeg_dir" ] || { echo "missing FFmpeg prefix: pass --ffmpeg-dir <prefix> or set FFMPEG_DIR" >&2; exit 1; }
ffmpeg_dir=$(cd "$ffmpeg_dir" && pwd)

if [ -z "$cef_dir" ]; then
  if [ -d "$repo/native/web/cef/$cef_version/cef_linux_x86_64" ]; then
    cef_dir="$repo/native/web/cef/$cef_version/cef_linux_x86_64"
  else
    cef_dir="$repo/native/web/target/release"
  fi
fi
cef_dir=$(cd "$cef_dir" && pwd)

[ -x "$client_bin" ] || { echo "missing client binary: $client_bin" >&2; exit 1; }
[ -x "$helper_bin" ] || { echo "missing helper binary: $helper_bin" >&2; exit 1; }
command -v patchelf >/dev/null 2>&1 || { echo "patchelf is required on PATH" >&2; exit 1; }
[ -f "$ffmpeg_dir/share/licenses/COPYING.LGPLv2.1" ] || {
  echo "missing $ffmpeg_dir/share/licenses/COPYING.LGPLv2.1" >&2
  exit 1
}

# Locate licence texts for static Rust crates bundled into pylon-client.
find_crate_licences() {
  local host_triple
  host_triple=$(rustc -vV | sed -n 's/^host: //p')
  cargo metadata --manifest-path "$repo/native/client/Cargo.toml" \
    --format-version 1 --locked --filter-platform "$host_triple" |
    python3 -c '
import json, os, sys
pkgs = json.load(sys.stdin)["packages"]
want = [
    ("opusic-sys", "opus/COPYING", "libopus-COPYING"),
    ("sonora", "LICENSE", "sonora-LICENSE"),
    ("nnnoiseless", "COPYING", "nnnoiseless-COPYING"),
]
for crate, rel, dest in want:
    found = [p for p in pkgs if p["name"] == crate]
    if len(found) != 1:
        sys.exit(f"expected 1 {crate} crate in metadata, found {len(found)}")
    src = os.path.join(os.path.dirname(found[0]["manifest_path"]), rel)
    if not os.path.isfile(src):
        sys.exit(f"missing crate licence file: {src}")
    print(f"{dest}\t{src}")
'
}

# Start from a completely fresh staging directory.
mkdir -p "$(dirname "$out_dir")"
rm -rf "$out_dir"
app_dir="$out_dir/app"
cef_stage="$app_dir/cef/$cef_version"
mkdir -p "$cef_stage/locales" "$app_dir/resources" "$app_dir/licenses" "$out_dir/build"

# 1. Main executable (must be named `pylon` for /usr/bin/pylon and shortcuts).
install -m755 "$client_bin" "$app_dir/pylon"
if command -v strip >/dev/null 2>&1; then
  strip "$app_dir/pylon" || true
fi
# shellcheck disable=SC2016
patchelf --set-rpath '$ORIGIN' "$app_dir/pylon"

# 2. Bundled LGPL FFmpeg shared libraries (installed under SONAME with $ORIGIN rpath).
staged_ffmpeg_libs=0
for f in "$ffmpeg_dir"/lib/lib*.so.*; do
  [ -e "$f" ] || continue
  [ -L "$f" ] && continue
  soname=$(readelf -d "$f" | sed -n 's/.*(SONAME).*Library soname: \[\(.*\)\]/\1/p')
  [ -n "$soname" ] || { echo "missing SONAME in $f" >&2; exit 1; }
  install -m755 "$f" "$app_dir/$soname"
  # shellcheck disable=SC2016
  patchelf --set-rpath '$ORIGIN' "$app_dir/$soname"
  staged_ffmpeg_libs=$((staged_ffmpeg_libs + 1))
done
[ "$staged_ffmpeg_libs" -gt 0 ] || { echo "no FFmpeg shared libraries found in $ffmpeg_dir/lib" >&2; exit 1; }
for req_lib in libavcodec libavfilter libavutil libavformat libswresample; do
  found_lib=0
  for candidate in "$app_dir/$req_lib".so.*; do
    if [ -e "$candidate" ]; then
      found_lib=1
      break
    fi
  done
  if [ "$found_lib" -ne 1 ]; then
    echo "missing required FFmpeg library $req_lib in $app_dir" >&2
    exit 1
  fi
done

# 3. CEF helper and runtime files (excluding chrome-sandbox; en-US.pak locale only).
install -m755 "$helper_bin" "$cef_stage/pylon-web-helper"
if command -v strip >/dev/null 2>&1; then
  strip "$cef_stage/pylon-web-helper" || true
fi
# shellcheck disable=SC2016
patchelf --set-rpath '$ORIGIN' "$cef_stage/pylon-web-helper"

cef_runtime_files=(
  libcef.so
  libvk_swiftshader.so
  libvulkan.so.1
  vk_swiftshader_icd.json
  icudtl.dat
  resources.pak
  chrome_100_percent.pak
  chrome_200_percent.pak
  v8_context_snapshot.bin
  CREDITS.html
)
for item in "${cef_runtime_files[@]}"; do
  [ -f "$cef_dir/$item" ] || { echo "missing CEF runtime file: $cef_dir/$item" >&2; exit 1; }
  if [ -x "$cef_dir/$item" ]; then
    install -m755 "$cef_dir/$item" "$cef_stage/$item"
  else
    install -m644 "$cef_dir/$item" "$cef_stage/$item"
  fi
done
# Spotify's minimal Linux CEF tarball ships unstripped ~1.5 GB shared libraries; strip debug symbols.
if command -v strip >/dev/null 2>&1; then
  for so in libcef.so libvk_swiftshader.so libvulkan.so.1; do
    strip --strip-unneeded "$cef_stage/$so" || true
  done
fi
[ -f "$cef_dir/locales/en-US.pak" ] || { echo "missing CEF locale: $cef_dir/locales/en-US.pak" >&2; exit 1; }
install -m644 "$cef_dir/locales/en-US.pak" "$cef_stage/locales/en-US.pak"

# Double-check chrome-sandbox was never copied into the staged tree.
if find "$app_dir" -name 'chrome-sandbox' | grep -q .; then
  echo "refusing to stage chrome-sandbox" >&2
  exit 1
fi

# 4. Licences and third-party notices.
install -m644 "$repo/THIRD-PARTY-NOTICES.txt" "$app_dir/THIRD-PARTY-NOTICES.txt"
install -m644 "$repo/native/client/THIRD-PARTY-NOTICES.txt" "$app_dir/licenses/NATIVE-CLIENT-NOTICES.txt"
install -m644 "$repo/native/media-engine/linux/FFMPEG-NOTICE.txt" "$app_dir/FFMPEG-NOTICE.txt"
install -m644 "$ffmpeg_dir"/share/licenses/* "$app_dir/licenses/"
while IFS=$'\t' read -r dest src; do
  [ -n "$dest" ] || continue
  install -m644 "$src" "$app_dir/licenses/$dest"
done < <(find_crate_licences)

# 5. Minimal electron-builder project metadata and packaging resources.
cat >"$out_dir/package.json" <<EOF
{
  "name": "pylon",
  "desktopName": "app.pylon.client.desktop",
  "version": "${version}",
  "description": "A desktop client for voice, video/screen-share, and text chat.",
  "main": "index.js",
  "author": "Phloxin",
  "homepage": "https://github.com/Phloxin/client"
}
EOF
: >"$out_dir/index.js"
install -m644 "$repo/build/icon.png" "$out_dir/build/icon.png"
install -m644 "$repo/build/icon.ico" "$out_dir/build/icon.ico"
install -d "$out_dir/build/icons"
install -m644 "$repo/build/icons/"*.png "$out_dir/build/icons/"
install -m644 "$here/apparmor-profile" "$out_dir/apparmor-profile"
install -m644 "$here/nsis-hooks.nsh" "$out_dir/nsis-hooks.nsh"
install -m644 "$here/electron-builder-native.yml" "$out_dir/electron-builder-native.yml"

echo "staged Linux native app v${version} (CEF ${cef_version}) into ${out_dir}"

if [ "$do_build" -eq 1 ]; then
  eb_cmd=()
  if [ -n "$eb_cli" ]; then
    if [[ "$eb_cli" == *.js ]]; then
      eb_cmd=(node "$eb_cli")
    else
      eb_cmd=("$eb_cli")
    fi
  elif [ -f "$repo/node_modules/electron-builder/cli.js" ]; then
    eb_cmd=(node "$repo/node_modules/electron-builder/cli.js")
  elif command -v electron-builder >/dev/null 2>&1; then
    eb_cmd=(electron-builder)
  else
    echo "electron-builder not found: pass --electron-builder <path>" >&2
    exit 1
  fi

  extra_args=()
  if [ -n "$compression" ]; then
    extra_args+=(-c.compression="$compression")
  fi

  # Single electron-builder invocation so latest-linux.yml lists both AppImage and deb.
  "${eb_cmd[@]}" \
    --linux AppImage deb \
    --x64 \
    --prepackaged "$app_dir" \
    --projectDir "$out_dir" \
    --config "$out_dir/electron-builder-native.yml" \
    --publish never \
    "${extra_args[@]}"

  ls -lh "$out_dir/dist"
fi
