#!/usr/bin/env bash
# Runs a command where the browser engine may run on a developer's machine: with a sound server and
# a headless Wayland compositor of its own, made for this run and stopped after it, so that nothing
# is heard, recorded or shown on the desktop.
#
#   native/web/in-rig.sh <command> [arguments]      inside the dev shell
#
# The rig's scripts are e2e/rig, which git does not hold: found in this checkout, in the main one, or
# where PYLON_RIG_SCRIPTS says. Exits 96 when there are none, 97 when something of the run was
# connected to the desktop's sound, and otherwise with what the command exits with. --check only
# says whether they are there.
set -u
HERE=$(dirname "$(readlink -f "${BASH_SOURCE[0]}")")
main=$(git -C "$HERE" worktree list --porcelain 2> /dev/null | sed -n '1s/^worktree //p')
SCRIPTS=
for folder in "${PYLON_RIG_SCRIPTS:-}" "$HERE/../../e2e/rig" "$main/e2e/rig"; do
  [ -x "$folder/in-private.sh" ] && { SCRIPTS=$(readlink -f "$folder"); break; }
done
[ -n "$SCRIPTS" ] || { echo "no rig (e2e/rig) in this checkout or the main one" >&2; exit 96; }
[ "${1:-}" != --check ] || exit 0

RIG=$(mktemp -d "${TMPDIR:-/tmp}/pylon-web-rig.XXXXXX")
desktop() { "$SCRIPTS/desktop-check.sh" 2>&1; }
defaults=$(desktop | grep '^defaults')
stop() {
  "$SCRIPTS/headless-wayland.sh" "$RIG" stop
  "$SCRIPTS/pw-stop.sh" "$RIG"
} > /dev/null 2>&1
trap 'stop; rm -rf "$RIG"' EXIT
"$SCRIPTS/pw-start.sh" "$RIG" > "$RIG/start.log" 2>&1 \
  && "$SCRIPTS/headless-wayland.sh" "$RIG" start >> "$RIG/start.log" 2>&1 \
  || { echo "the rig did not start:" >&2; cat "$RIG/start.log" >&2; exit 1; }
display=$("$SCRIPTS/headless-wayland.sh" "$RIG" env | sed -n 's/^WAYLAND_DISPLAY=//p')
[ -n "$display" ] || { echo "the rig's compositor names no display" >&2; exit 1; }

env -u DISPLAY LD_LIBRARY_PATH="${CEF_RUNTIME_LIBS:-}" \
  "$SCRIPTS/in-private.sh" "$RIG" env WAYLAND_DISPLAY="$display" "$@"
rc=$?
leak=$(desktop) || { printf 'the desktop is not left alone:\n%s\n' "$leak" >&2; exit 97; }
# Whoever uses the desktop may have done that.
[ "$defaults" = "$(printf '%s\n' "$leak" | grep '^defaults')" ] || echo "note: the desktop's default devices have changed since the start" >&2
exit $rc
