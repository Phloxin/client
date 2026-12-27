#!/usr/bin/env bash
# Verifies packaged Linux artifacts (AppImage, .deb, latest-linux.yml) produced
# by stage-linux.sh + electron-builder.
#
# Usage:
#   native/packaging/verify-linux.sh --dist-dir <dir> [options]
#
# Options:
#   --dist-dir <dir>           Directory containing AppImage, .deb, latest-linux.yml
#   --stage-dir <dir>          Optional staged app directory for direct ELF checks
#   --deb-018 <path>           Optional Electron 0.1.8 .deb for upgrade-in-container check
#   --distros "<list>"         Space-separated Docker images for container checks
#                              (default: "ubuntu:22.04 ubuntu:24.04")
#   --run-container-tests      Run Docker container .deb upgrade and AppImage no-libfuse2 tests
#   --check-helper             Verify packaged pylon-web-helper answers IPC Hello (requires rig/CEF libs)
set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
repo=$(cd "$here/../.." && pwd)

dist_dir=""
stage_dir=""
deb_018=""
distros="ubuntu:22.04 ubuntu:24.04"
run_containers=0
check_helper=0

while [ $# -gt 0 ]; do
  case "$1" in
    --dist-dir) dist_dir=${2:?--dist-dir requires a directory}; shift 2 ;;
    --stage-dir) stage_dir=${2:?--stage-dir requires a directory}; shift 2 ;;
    --deb-018) deb_018=${2:?--deb-018 requires a file}; shift 2 ;;
    --distros) distros=${2:?--distros requires a value}; shift 2 ;;
    --run-container-tests) run_containers=1; shift ;;
    --check-helper) check_helper=1; shift ;;
    -h|--help)
      sed -n '2,17p' "${BASH_SOURCE[0]}"
      exit 0
      ;;
    *) echo "unknown argument: $1" >&2; exit 2 ;;
  esac
done

[ -n "$dist_dir" ] || { echo "--dist-dir is required" >&2; exit 2; }
dist_dir=$(cd "$dist_dir" && pwd)

version=$(awk '
  /^\[package\]/ { in_pkg = 1; next }
  /^\[/ { in_pkg = 0 }
  in_pkg && /^[[:space:]]*version[[:space:]]*=/ {
    gsub(/.*=[[:space:]]*"|".*/, "")
    print
    exit
  }
' "$repo/native/client/pylon-client/Cargo.toml")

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

appimage="$dist_dir/pylon-${version}.AppImage"
deb="$dist_dir/pylon_${version}_amd64.deb"
yml="$dist_dir/latest-linux.yml"

for f in "$appimage" "$deb" "$yml"; do
  [ -f "$f" ] || { echo "FAIL: missing expected artifact: $f" >&2; exit 1; }
done

echo "== 1. Verify latest-linux.yml entries and SHA-512 hashes =="
python3 - "$yml" "$dist_dir" "$(basename "$appimage")" "$(basename "$deb")" "$version" <<'PY'
import base64, hashlib, os, re, sys

yml_path, dist_dir, want_appimage, want_deb, want_ver = sys.argv[1:6]
text = open(yml_path, encoding="utf-8").read()

m_ver = re.search(r"^version:\s*['\"]?([^'\"\n]+)['\"]?", text, re.M)
if not m_ver or m_ver.group(1).strip() != want_ver:
    sys.exit(f"FAIL: latest-linux.yml version mismatch (want {want_ver}, got {m_ver.group(1) if m_ver else None})")

# Parse `files:` list entries (url, sha512, size).
entries = {}
cur = None
for raw in text.splitlines():
    m_url = re.match(r"^\s*-\s+url:\s*(\S+)", raw)
    if m_url:
        cur = m_url.group(1).strip("'\"")
        entries[cur] = {}
        continue
    if cur is not None:
        m_kv = re.match(r"^\s+(sha512|size):\s*(\S+)", raw)
        if m_kv:
            entries[cur][m_kv.group(1)] = m_kv.group(2).strip("'\"")
        elif re.match(r"^\S", raw):
            cur = None

for name in (want_appimage, want_deb):
    if name not in entries:
        sys.exit(f"FAIL: {name} missing from latest-linux.yml (found: {list(entries)})")
    info = entries[name]
    full = os.path.join(dist_dir, name)
    actual_size = os.path.getsize(full)
    if int(info.get("size", -1)) != actual_size:
        sys.exit(f"FAIL: size mismatch for {name}: yml={info.get('size')} actual={actual_size}")
    h = hashlib.sha512()
    with open(full, "rb") as fp:
        for chunk in iter(lambda: fp.read(1024 * 1024), b""):
            h.update(chunk)
    actual_sha = base64.b64encode(h.digest()).decode("ascii")
    if info.get("sha512") != actual_sha:
        sys.exit(f"FAIL: sha512 mismatch for {name}")
    print(f"  OK {name} ({actual_size} bytes, sha512 verified)")
PY

tmp=$(mktemp -d "${TMPDIR:-/tmp}/pylon-verify-linux.XXXXXX")
trap 'rm -rf "$tmp"' EXIT

echo "== 2. Inspect .deb package contents, metadata, desktop entry, and AppArmor profile =="
deb_root="$tmp/deb-root"
deb_ctrl="$tmp/deb-ctrl"
mkdir -p "$deb_root" "$deb_ctrl"
if command -v dpkg-deb >/dev/null 2>&1; then
  dpkg-deb -x "$deb" "$deb_root"
  dpkg-deb -e "$deb" "$deb_ctrl"
else
  ar_dir="$tmp/deb-ar"
  mkdir -p "$ar_dir"
  (cd "$ar_dir" && ar x "$deb")
  tar -xf "$ar_dir"/data.tar.* -C "$deb_root"
  tar -xf "$ar_dir"/control.tar.* -C "$deb_ctrl"
fi

grep -q '^Package: pylon$' "$deb_ctrl/control" || { echo "FAIL: .deb Package name is not pylon" >&2; exit 1; }
grep -q "^Version: ${version}$" "$deb_ctrl/control" || { echo "FAIL: .deb Version is not ${version}" >&2; exit 1; }
depends_line=$(grep '^Depends:' "$deb_ctrl/control" || true)
for forbidden in libgtk-3-0 libsecret-1-0; do
  if grep -qw "$forbidden" <<<"$depends_line"; then
    echo "FAIL: .deb Depends still contains Electron-only package $forbidden" >&2
    exit 1
  fi
done
for required_alt in "libpipewire-0.3-0t64 | libpipewire-0.3-0" "libasound2t64 | libasound2"; do
  grep -Fq "$required_alt" <<<"$depends_line" || {
    echo "FAIL: .deb Depends missing t64 alternative: $required_alt" >&2
    exit 1
  }
done

for rel in \
  "opt/Pylon/pylon" \
  "opt/Pylon/cef/${cef_version}/pylon-web-helper" \
  "opt/Pylon/cef/${cef_version}/libcef.so" \
  "opt/Pylon/cef/${cef_version}/CREDITS.html" \
  "opt/Pylon/cef/${cef_version}/locales/en-US.pak" \
  "opt/Pylon/THIRD-PARTY-NOTICES.txt" \
  "opt/Pylon/FFMPEG-NOTICE.txt" \
  "opt/Pylon/licenses/COPYING.LGPLv2.1" \
  "opt/Pylon/licenses/libopus-COPYING" \
  "opt/Pylon/resources/apparmor-profile" \
  "usr/share/applications/app.pylon.client.desktop"
do
  [ -e "$deb_root/$rel" ] || { echo "FAIL: missing /$rel in .deb" >&2; exit 1; }
done

if find "$deb_root" -name 'chrome-sandbox' | grep -q .; then
  echo "FAIL: chrome-sandbox found in .deb" >&2
  exit 1
fi

locale_count=$(find "$deb_root/opt/Pylon/cef/${cef_version}/locales" -type f | wc -l)
[ "$locale_count" -eq 1 ] || { echo "FAIL: expected only en-US.pak in locales, found $locale_count files" >&2; exit 1; }

aa_file="$deb_root/opt/Pylon/resources/apparmor-profile"
if grep -q '\${' "$aa_file"; then
  echo "FAIL: unexpanded template macro left in AppArmor profile" >&2
  cat "$aa_file" >&2
  exit 1
fi
grep -Fq '"/opt/Pylon/{pylon,cef/*/pylon-web-helper}"' "$aa_file" || {
  echo "FAIL: AppArmor profile missing helper glob" >&2
  cat "$aa_file" >&2
  exit 1
}
grep -Eq '^\s*userns,' "$aa_file" || { echo "FAIL: AppArmor profile missing userns rule" >&2; exit 1; }

desktop_file="$deb_root/usr/share/applications/app.pylon.client.desktop"
grep -q '^StartupWMClass=app\.pylon\.client$' "$desktop_file" || {
  echo "FAIL: .desktop missing StartupWMClass=app.pylon.client" >&2
  exit 1
}
grep -q 'x-scheme-handler/pylon;' "$desktop_file" || {
  echo "FAIL: .desktop missing x-scheme-handler/pylon" >&2
  exit 1
}
if command -v desktop-file-validate >/dev/null 2>&1; then
  desktop-file-validate "$desktop_file"
  echo "  OK desktop-file-validate passed"
else
  echo "  SKIP desktop-file-validate (not installed on host)"
fi

echo "== 3. Check ELF RPATH/RUNPATH and NEEDED libraries =="
is_fhs_host() {
  [ ! -e /etc/NIXOS ] || return 1
  [ -e /lib64/ld-linux-x86-64.so.2 ] || return 1
  local ld_target
  ld_target=$(readlink -f /lib64/ld-linux-x86-64.so.2 2>/dev/null || true)
  case "$ld_target" in
    *stub-ld*) return 1 ;;
  esac
  return 0
}

check_elf_tree() {
  local root="$1"
  local bin="$root/pylon"
  local helper="$root/cef/${cef_version}/pylon-web-helper"

  for f in "$bin" "$root"/lib*.so.* "$helper"; do
    [ -f "$f" ] || continue
    rpath=$(readelf -d "$f" | sed -n 's/.*(\(RPATH\|RUNPATH\)).*\[\(.*\)\]/\2/p')
    if [ "$rpath" != '$ORIGIN' ]; then
      echo "FAIL: $f has RUNPATH/RPATH='$rpath' (expected '\$ORIGIN')" >&2
      exit 1
    fi
  done

  if readelf -d "$bin" "$root"/lib*.so.* | grep -q 'libopus'; then
    echo "FAIL: pylon or bundled FFmpeg links a shared libopus" >&2
    exit 1
  fi

  if is_fhs_host && command -v ldd >/dev/null 2>&1; then
    local ldd_out
    ldd_out=$(env -u LD_LIBRARY_PATH ldd "$bin")
    if grep -q 'not found' <<<"$ldd_out"; then
      echo "FAIL: ldd found missing libraries for $bin:" >&2
      echo "$ldd_out" >&2
      exit 1
    fi
    for ff in libavcodec libavfilter libavutil libavformat libswresample; do
      grep -Eq "^\s*${ff}\.so\.[0-9]+ => ${root}/" <<<"$ldd_out" || {
        echo "FAIL: $ff did not resolve from $root" >&2
        echo "$ldd_out" >&2
        exit 1
      }
    done
    local h_ldd
    h_ldd=$(env -u LD_LIBRARY_PATH ldd "$helper")
    if grep -q 'not found' <<<"$h_ldd"; then
      echo "FAIL: ldd found missing libraries for $helper:" >&2
      echo "$h_ldd" >&2
      exit 1
    fi
    grep -Eq "^\s*libcef\.so => ${root}/cef/${cef_version}/libcef\.so" <<<"$h_ldd" || {
      echo "FAIL: libcef.so did not resolve from ${root}/cef/${cef_version}" >&2
      exit 1
    }
    echo "  OK ldd resolved all libraries cleanly"
  else
    echo "  OK readelf RPATH/NEEDED verified (host is non-FHS; ldd deferred to container test)"
  fi
}

check_elf_tree "$deb_root/opt/Pylon"
if [ -n "$stage_dir" ] && [ -d "$stage_dir" ]; then
  check_elf_tree "$stage_dir"
fi

echo "== 4. Inspect AppImage contents =="
ai_extract="$tmp/appimage-extract"
mkdir -p "$ai_extract"
if [ -x "$appimage" ] && is_fhs_host; then
  (cd "$ai_extract" && "$appimage" --appimage-extract >/dev/null)
  ai_root="$ai_extract/squashfs-root"
  for rel in \
    "pylon" \
    "cef/${cef_version}/pylon-web-helper" \
    "cef/${cef_version}/CREDITS.html" \
    "cef/${cef_version}/locales/en-US.pak" \
    "THIRD-PARTY-NOTICES.txt" \
    "FFMPEG-NOTICE.txt" \
    "licenses/COPYING.LGPLv2.1" \
    "app.pylon.client.desktop"
  do
    [ -e "$ai_root/$rel" ] || { echo "FAIL: missing $rel inside AppImage" >&2; exit 1; }
  done
  if find "$ai_root" -name 'chrome-sandbox' | grep -q .; then
    echo "FAIL: chrome-sandbox found inside AppImage" >&2
    exit 1
  fi
  if grep -q -- '--no-sandbox' "$ai_root/app.pylon.client.desktop"; then
    echo "FAIL: AppImage desktop entry passes --no-sandbox" >&2
    exit 1
  fi
  if command -v desktop-file-validate >/dev/null 2>&1; then
    desktop-file-validate "$ai_root/app.pylon.client.desktop"
  fi
  echo "  OK AppImage extracted and verified"
else
  echo "  SKIP direct AppImage extraction on non-FHS host (verified in container test)"
fi

if [ "$check_helper" -eq 1 ]; then
  echo "== 5. Check packaged pylon-web-helper IPC handshake =="
  helper_bin="$deb_root/opt/Pylon/cef/${cef_version}/pylon-web-helper"
  if [ -x "$repo/native/web/in-rig.sh" ] && "$repo/native/web/in-rig.sh" --check 2>/dev/null; then
    "$repo/native/web/in-rig.sh" env PYLON_WEB_HELPER="$helper_bin" \
      cargo test --manifest-path "$repo/native/web/Cargo.toml" -p pylon-web-host --test '*' -- --nocapture
  else
    echo "  SKIP helper IPC handshake (rig not available)"
  fi
fi

if [ "$run_containers" -eq 1 ]; then
  echo "== 6. Container .deb upgrade and AppImage no-libfuse2 checks =="
  command -v docker >/dev/null 2>&1 || { echo "FAIL: docker is required for --run-container-tests" >&2; exit 1; }
  for img in $distros; do
    echo "--- Testing in container: $img ---"
    mounts=(-v "$dist_dir:/dist:ro")
    old_deb_arg=""
    if [ -n "$deb_018" ]; then
      mounts+=(-v "$(cd "$(dirname "$deb_018")" && pwd)/$(basename "$deb_018"):/old.deb:ro")
      old_deb_arg="/old.deb"
    fi
    docker run --rm "${mounts[@]}" "$img" bash -euo pipefail -c '
      export DEBIAN_FRONTEND=noninteractive
      apt-get update -qq
      apt-get install -y -qq desktop-file-utils >/dev/null

      if [ -n "'"$old_deb_arg"'" ]; then
        dpkg -i --force-depends /old.deb || true
      fi

      # Simulate Electron 0.1.8 updater sequence: dpkg -i followed by apt-get install -f -y.
      dpkg -i "/dist/'"$(basename "$deb")"'" || apt-get install -f -y -qq

      status=$(dpkg-query -W -f="\${Status}\n" pylon 2>/dev/null || true)
      [ "$status" = "install ok installed" ] || { echo "FAIL: pylon not installed after upgrade: $status" >&2; exit 1; }
      [ "$(readlink -f /usr/bin/pylon)" = "/opt/Pylon/pylon" ] || { echo "FAIL: /usr/bin/pylon symlink wrong" >&2; exit 1; }
      [ ! -e /opt/Pylon/resources/app.asar ] || { echo "FAIL: leftover Electron app.asar" >&2; exit 1; }
      [ ! -e /opt/Pylon/chrome-sandbox ] || { echo "FAIL: chrome-sandbox present" >&2; exit 1; }

      desktop-file-validate /usr/share/applications/app.pylon.client.desktop

      for target in /opt/Pylon/pylon "/opt/Pylon/cef/'"$cef_version"'/pylon-web-helper"; do
        out=$(env -u LD_LIBRARY_PATH ldd "$target")
        if grep -q "not found" <<<"$out"; then
          echo "FAIL: missing libs for $target:" >&2
          echo "$out" >&2
          exit 1
        fi
      done

      # Verify AppArmor profile syntax if apparmor 4+ is available in this distro.
      if apt-cache show apparmor >/dev/null 2>&1; then
        apt-get install -y -qq apparmor >/dev/null
        if apparmor_parser --version 2>&1 | grep -Eq "version [4-9]\."; then
          apparmor_parser --skip-kernel-load --debug /opt/Pylon/resources/apparmor-profile >/dev/null
          echo "  OK apparmor_parser validated profile"
        fi
      fi

      # Verify AppImage extracts/runs without libfuse2 installed.
      if dpkg-query -W libfuse2 2>/dev/null || dpkg-query -W libfuse2t64 2>/dev/null; then
        echo "FAIL: libfuse2 unexpectedly installed in test container" >&2
        exit 1
      fi
      cp "/dist/'"$(basename "$appimage")"'" /tmp/pylon.AppImage
      chmod +x /tmp/pylon.AppImage
      mkdir -p /tmp/ai-check && cd /tmp/ai-check
      /tmp/pylon.AppImage --appimage-extract >/dev/null
      [ -x squashfs-root/pylon ] || { echo "FAIL: AppImage missing pylon" >&2; exit 1; }
      [ ! -e squashfs-root/chrome-sandbox ] || { echo "FAIL: AppImage has chrome-sandbox" >&2; exit 1; }
      desktop-file-validate squashfs-root/app.pylon.client.desktop
      if grep -q -- "--no-sandbox" squashfs-root/app.pylon.client.desktop; then
        echo "FAIL: AppImage .desktop passes --no-sandbox" >&2
        exit 1
      fi
      /tmp/pylon.AppImage --appimage-extract-and-run --help >/dev/null
      echo "  OK container verification passed"
    '
  done
fi

echo "ALL LINUX PACKAGING CHECKS PASSED"
