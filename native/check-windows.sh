#!/usr/bin/env bash
# Runs the native gate on the Windows laptop from the dev box, in one command.
#
#   native/check-windows.sh [quick|full]      (default quick: skips the slow tests)
#
# Packs the native sources the laptop builds (the three workspaces, the encoded test clips the
# decode tests read among them in native/media-engine/pylon-media/testdata/video, the pylon-e2ee
# submodule, the TTS sound pack the voice playout tests read) from this working tree, uncommitted work
# included, into one archive; copies it, check.ps1 and the two list files the gate reads to the
# laptop's scratch folder; check.ps1 then replaces the laptop's old copy of those folders with
# the archive's content (so a file deleted here does not linger there; the target folder is
# kept) and runs the gate. Its summary table is printed here and its exit status is this
# script's. Prints "laptop does not answer" and exits 3 when ssh gets no answer.
#
# Build and ignore rules: files matched by a .gitignore (target, logs, staged build output)
# are left out. The laptop's source copy is C:\Users\Chris\pylon\client-native-voice.
#
# ssh and scp are called in their plain forms, one call per command; the laptop's shell is
# cmd, and PowerShell only runs through the copied script.

set -u

MODE=quick
case "${1:-}" in
  "") ;;
  quick | full) MODE=$1 ;;
  *) echo "usage: native/check-windows.sh [quick|full]" >&2; exit 2 ;;
esac

NATIVE=$(dirname "$(readlink -f "${BASH_SOURCE[0]}")")
ROOT=$(dirname "$NATIVE")
LAPTOP=chris@10.0.0.62
SCRATCH='C:/Users/Chris/pylon-scratch'
SCRATCH_WIN='C:\\Users\\Chris\\pylon-scratch'

TMP=$(mktemp -d "${TMPDIR:-/tmp}/check-windows.XXXXXX")
trap 'rm -rf "$TMP"' EXIT

fail() { echo "$1" >&2; [ -s "$TMP/err" ] && grep -v '^\*\*' "$TMP/err" >&2; exit "${2:-1}"; }

ssh $LAPTOP hostname > "$TMP/host" 2> "$TMP/err" || { echo "laptop does not answer" >&2; exit 3; }
echo "laptop: $(tr -d '\r\n' < "$TMP/host")"

# The submodules are in the working tree as plain directories; their .git entries are files
# that would confuse the laptop's copy, hence the exclusion.
tar -czf "$TMP/native-src.tgz" -C "$ROOT" --exclude=.git --exclude=target --exclude-vcs-ignores \
  native/media-engine native/voice native/audio-capture-core pylon-e2ee \
  src/renderer/src/assets/soundpacks/tts || fail "packing the sources failed"
echo "packed $(du -h "$TMP/native-src.tgz" | cut -f1) of sources"

for f in "$TMP/native-src.tgz" "$NATIVE/check.ps1" "$NATIVE/check-slow-tests.txt" "$NATIVE/check-known-warnings.txt"; do
  scp "$f" $LAPTOP:$SCRATCH/ 2> "$TMP/err" || fail "copying $(basename "$f") to the laptop failed"
done

# The laptop's shell is cmd: the backslashes below reach it as single ones.
ssh $LAPTOP "powershell -NoProfile -ExecutionPolicy Bypass -File $SCRATCH_WIN\\check.ps1 -Mode $MODE -Archive $SCRATCH_WIN\\native-src.tgz" 2> "$TMP/err"
rc=$?
echo "laptop gate exit status: $rc"
exit $rc
