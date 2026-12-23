#!/usr/bin/env bash
set -euo pipefail

APP_ID="app.pylon.client.native"
SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd -- "${SCRIPT_DIR}/../../../../.." && pwd)"
DESKTOP_SRC="${SCRIPT_DIR}/${APP_ID}.desktop"
ICON_SRC="${SCRIPT_DIR}/${APP_ID}.png"

DATA_HOME="${XDG_DATA_HOME:-${HOME}/.local/share}"
APP_DIR="${DATA_HOME}/applications"
ICON_DIR="${DATA_HOME}/icons/hicolor/512x512/apps"
WRAPPER_DIR="${DATA_HOME}/pylon-client"
WRAPPER_PATH="${WRAPPER_DIR}/launch.sh"
NIXOS_MARKER="${PYLON_NIXOS_MARKER:-/etc/NIXOS}"

# GPUI 0.3 dlopens these shared libraries at runtime on Linux Wayland.
REQUIRED_GPUI_LIBS=(
  "libwayland-client.so.0"
  "libxkbcommon.so.0"
  "libvulkan.so.1"
  "libfontconfig.so.1"
  "libfreetype.so.6"
)

shell_quote() {
  local s="$1"
  local sq="'"
  local out="'"
  while [[ "${s}" == *"${sq}"* ]]; do
    out+="${s%%"${sq}"*}'\\''"
    s="${s#*"${sq}"}"
  done
  out+="${s}'"
  printf '%s' "${out}"
}

# Desktop Entry Exec quoting: escape literal '%' as '%%' and, when reserved
# characters are present, double-quote with desktop-entry backslash escaping.
desktop_exec_quote() {
  local s="$1"
  local escaped=""
  local i ch
  local needs_quotes=0

  if [[ "${s}" =~ [[:space:]\"\'\\\>\<\~\|\&\;\$\*\?\#\(\)\`] ]]; then
    needs_quotes=1
  fi

  for (( i = 0; i < ${#s}; i++ )); do
    ch="${s:i:1}"
    case "${ch}" in
      '%') escaped+='%%' ;;
      '\')
        if [[ "${needs_quotes}" -eq 1 ]]; then
          escaped+='\\\\'
        else
          escaped+='\\'
        fi
        ;;
      '"'|'$'|'`')
        if [[ "${needs_quotes}" -eq 1 ]]; then
          escaped+="\\\\${ch}"
        else
          escaped+="${ch}"
        fi
        ;;
      *) escaped+="${ch}" ;;
    esac
  done

  if [[ "${needs_quotes}" -eq 1 ]]; then
    printf '"%s"' "${escaped}"
  else
    printf '%s' "${escaped}"
  fi
}

needs_nix_wrapper() {
  local bin="$1"
  if [[ -e "${NIXOS_MARKER}" ]]; then
    return 0
  fi
  if command -v readelf >/dev/null 2>&1; then
    if readelf -l -- "${bin}" 2>/dev/null | grep -Fq 'interpreter: /nix/store/'; then
      return 0
    fi
    if readelf -d -- "${bin}" 2>/dev/null | grep -Eq '\((RPATH|RUNPATH)\).*/nix/store/'; then
      return 0
    fi
  elif command -v patchelf >/dev/null 2>&1; then
    if [[ "$(patchelf --print-interpreter "${bin}" 2>/dev/null || true)" == /nix/store/* ]]; then
      return 0
    fi
    if [[ "$(patchelf --print-rpath "${bin}" 2>/dev/null || true)" == */nix/store/* ]]; then
      return 0
    fi
  fi
  return 1
}

# Collect existing /nix/store/* directories from a colon-separated library path, deduplicated.
extract_nix_ld_dirs() {
  local raw="$1"
  local -a raw_parts=()
  local -a seen=()
  local dir existing dup

  IFS=':' read -r -a raw_parts <<< "${raw}"
  for dir in ${raw_parts[@]+"${raw_parts[@]}"}; do
    [[ "${dir}" == /nix/store/* && -d "${dir}" ]] || continue
    dup=0
    for existing in ${seen[@]+"${seen[@]}"}; do
      if [[ "${existing}" == "${dir}" ]]; then
        dup=1
        break
      fi
    done
    if [[ "${dup}" -eq 0 ]]; then
      seen+=("${dir}")
      printf '%s\n' "${dir}"
    fi
  done
}

has_gpui_runtime_libs() {
  local lib dir found
  for lib in "${REQUIRED_GPUI_LIBS[@]}"; do
    found=0
    for dir in "$@"; do
      if [[ -e "${dir}/${lib}" ]]; then
        found=1
        break
      fi
    done
    if [[ "${found}" -eq 0 ]]; then
      return 1
    fi
  done
  return 0
}

resolve_nix_ld_dirs() {
  local -a candidate=()
  local line nix_out flake_ld_raw

  # Prefer /nix/store entries already present in LD_LIBRARY_PATH (e.g. inside `nix develop`).
  if [[ -n "${LD_LIBRARY_PATH:-}" ]]; then
    while IFS= read -r line; do
      [[ -n "${line}" ]] && candidate+=("${line}")
    done < <(extract_nix_ld_dirs "${LD_LIBRARY_PATH}")
    if [[ ${#candidate[@]} -gt 0 ]] && has_gpui_runtime_libs "${candidate[@]}"; then
      printf '%s\n' "${candidate[@]}"
      return 0
    fi
  fi

  # Otherwise resolve the dev-shell LD_LIBRARY_PATH once at install time from flake.nix.
  if [[ -f "${REPO_ROOT}/flake.nix" ]] && command -v nix >/dev/null 2>&1; then
    if nix_out="$(env -u LD_LIBRARY_PATH nix develop "${REPO_ROOT}" -c sh -c 'printf "\n__PYLON_LD_LIBRARY_PATH__=%s\n" "${LD_LIBRARY_PATH:-}"')"; then
      flake_ld_raw=""
      while IFS= read -r line; do
        if [[ "${line}" == __PYLON_LD_LIBRARY_PATH__=* ]]; then
          flake_ld_raw="${line#__PYLON_LD_LIBRARY_PATH__=}"
        fi
      done <<< "${nix_out}"
      candidate=()
      while IFS= read -r line; do
        [[ -n "${line}" ]] && candidate+=("${line}")
      done < <(extract_nix_ld_dirs "${flake_ld_raw}")
      if [[ ${#candidate[@]} -gt 0 ]] && has_gpui_runtime_libs "${candidate[@]}"; then
        printf '%s\n' "${candidate[@]}"
        return 0
      fi
    fi
  fi

  return 1
}

write_nix_wrapper() {
  local dest="$1"
  local bin="$2"
  local flake_dir="$3"
  shift 3
  local -a dirs=("$@")

  local baked_ld=""
  local dir
  for dir in "${dirs[@]}"; do
    baked_ld="${baked_ld:+${baked_ld}:}${dir}"
  done

  {
    printf '#!/bin/sh\n'
    printf '# Generated by pylon-client/assets/linux/install.sh for NixOS desktop launches.\n'
    printf '# Supplies the runtime shared libraries that GPUI dlopens outside `nix develop`.\n'
    printf 'set -eu\n\n'
    printf 'BIN=%s\n' "$(shell_quote "${bin}")"
    printf 'FLAKE_DIR=%s\n' "$(shell_quote "${flake_dir}")"
    printf 'BAKED_LD=%s\n\n' "$(shell_quote "${baked_ld}")"
    printf 'if [ -d %s ]' "$(shell_quote "${dirs[0]}")"
    local i
    for (( i = 1; i < ${#dirs[@]}; i++ )); do
      printf ' \\\n  && [ -d %s ]' "$(shell_quote "${dirs[i]}")"
    done
    printf '; then\n'
    printf '  export LD_LIBRARY_PATH="${BAKED_LD}${LD_LIBRARY_PATH:+:${LD_LIBRARY_PATH}}"\n'
    printf '  exec "${BIN}" "$@"\n'
    printf 'fi\n\n'
    printf 'if [ -n "${FLAKE_DIR}" ] && [ -f "${FLAKE_DIR}/flake.nix" ] && command -v nix >/dev/null 2>&1; then\n'
    printf '  exec nix develop "${FLAKE_DIR}" -c "${BIN}" "$@"\n'
    printf 'fi\n\n'
    printf 'exec "${BIN}" "$@"\n'
  } > "${dest}"
}

if [[ $# -ge 1 ]]; then
  BIN_PATH="$1"
else
  if [[ -x "${REPO_ROOT}/native/client/target/release/pylon-client" ]]; then
    BIN_PATH="${REPO_ROOT}/native/client/target/release/pylon-client"
  elif [[ -x "${REPO_ROOT}/native/client/target/debug/pylon-client" ]]; then
    BIN_PATH="${REPO_ROOT}/native/client/target/debug/pylon-client"
  else
    echo "error: built pylon-client binary not found; pass its path as the first argument" >&2
    exit 1
  fi
fi

if [[ ! -x "${BIN_PATH}" ]]; then
  echo "error: '${BIN_PATH}' does not exist or is not executable" >&2
  exit 1
fi

ABS_BIN="$(cd -- "$(dirname -- "${BIN_PATH}")" && pwd)/$(basename -- "${BIN_PATH}")"

TMP_DESKTOP=""
TMP_WRAPPER=""
cleanup() {
  rm -f "${TMP_DESKTOP}" "${TMP_WRAPPER}"
}
trap cleanup EXIT

USE_NIX_WRAPPER=0
EXEC_TARGET="${ABS_BIN}"
NIX_LD_DIRS=()

if needs_nix_wrapper "${ABS_BIN}"; then
  USE_NIX_WRAPPER=1
  while IFS= read -r line; do
    [[ -n "${line}" ]] && NIX_LD_DIRS+=("${line}")
  done < <(resolve_nix_ld_dirs)
  if [[ ${#NIX_LD_DIRS[@]} -eq 0 ]]; then
    echo "error: NixOS runtime libraries not found; run inside 'nix develop' or ensure 'nix' is in PATH with ${REPO_ROOT}/flake.nix" >&2
    exit 1
  fi
  EXEC_TARGET="${WRAPPER_PATH}"
fi

EXEC_VALUE="$(desktop_exec_quote "${EXEC_TARGET}")"

mkdir -p "${APP_DIR}" "${ICON_DIR}"
install -m 0644 "${ICON_SRC}" "${ICON_DIR}/${APP_ID}.png"

if [[ "${USE_NIX_WRAPPER}" -eq 1 ]]; then
  mkdir -p "${WRAPPER_DIR}"
  FLAKE_DIR=""
  if [[ -f "${REPO_ROOT}/flake.nix" ]]; then
    FLAKE_DIR="${REPO_ROOT}"
  fi
  TMP_WRAPPER="$(mktemp "${WRAPPER_DIR}/.launch.sh.XXXXXX")"
  write_nix_wrapper "${TMP_WRAPPER}" "${ABS_BIN}" "${FLAKE_DIR}" "${NIX_LD_DIRS[@]}"
  chmod 0755 "${TMP_WRAPPER}"
  mv -f "${TMP_WRAPPER}" "${WRAPPER_PATH}"
  TMP_WRAPPER=""
fi

TMP_DESKTOP="$(mktemp "${APP_DIR}/.${APP_ID}.desktop.XXXXXX")"
while IFS= read -r line; do
  if [[ "${line}" == Exec=* ]]; then
    printf 'Exec=%s\n' "${EXEC_VALUE}"
  else
    printf '%s\n' "${line}"
  fi
done < "${DESKTOP_SRC}" > "${TMP_DESKTOP}"
chmod 0644 "${TMP_DESKTOP}"
mv -f "${TMP_DESKTOP}" "${APP_DIR}/${APP_ID}.desktop"
TMP_DESKTOP=""
trap - EXIT

if command -v update-desktop-database >/dev/null 2>&1; then
  update-desktop-database -q "${APP_DIR}" || true
fi
if command -v gtk-update-icon-cache >/dev/null 2>&1; then
  gtk-update-icon-cache -q -t -f "${DATA_HOME}/icons/hicolor" || true
fi

if [[ "${USE_NIX_WRAPPER}" -eq 1 ]]; then
  echo "Installed ${APP_DIR}/${APP_ID}.desktop (Exec=${EXEC_VALUE}), ${WRAPPER_PATH} (-> ${ABS_BIN}), and ${ICON_DIR}/${APP_ID}.png"
else
  echo "Installed ${APP_DIR}/${APP_ID}.desktop (Exec=${EXEC_VALUE}) and ${ICON_DIR}/${APP_ID}.png"
fi
