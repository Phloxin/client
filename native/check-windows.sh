#!/usr/bin/env bash
# Runs the native gate on the Windows laptop from the dev box, in one command.
#
#   native/check-windows.sh [quick|full] [--base <commit>] [--plan]
#
#   quick (default)  Only what the change touches (same git-diff + path-dependency rules as
#                    native/check.sh via check-select.sh), skipping check-slow-tests.txt.
#                    The full native source tree is still synced incrementally so the laptop
#                    copy never drifts; only the selected steps run.
#   full             Everything, including the slow tests.
#   --base <commit>  Compare against <commit> instead of HEAD (quick mode).
#   --plan           Print which steps would run on Windows and exit without touching ssh.
#
# Prints "laptop does not answer" and exits 3 when ssh gets no answer.
#
# Environment variables:
#   PYLON_WIN_HOST     SSH target (e.g. user@host). Required unless --plan is used.
#   PYLON_WIN_SCRATCH  Remote staging directory (default C:/pylon-scratch).
#   PYLON_WIN_ROOT     Optional remote source copy passed as -Root to check.ps1
#                      (default in check.ps1: C:\pylon\client-native-voice).
#
# Build and ignore rules: files matched by a .gitignore (target, logs, staged build output)
# are left out.
#
# ssh and scp are called in their plain forms, one call per command; the laptop's shell is
# cmd, and PowerShell only runs through the copied script.

set -u

MODE=quick
BASE=HEAD
PLAN=0
while [ $# -gt 0 ]; do
  case "$1" in
    quick | full) MODE=$1 ;;
    --base) shift; BASE=${1:?--base needs a commit} ;;
    --base=*) BASE=${1#--base=} ;;
    --plan) PLAN=1 ;;
    -h | --help) sed -n '2,/^$/p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
    *) echo "usage: native/check-windows.sh [quick|full] [--base <commit>] [--plan]" >&2; exit 2 ;;
  esac
  shift
done

NATIVE=$(dirname "$(readlink -f "${BASH_SOURCE[0]}")")
ROOT=$(dirname "$NATIVE")
LAPTOP="${PYLON_WIN_HOST:-}"
SCRATCH="${PYLON_WIN_SCRATCH:-C:/pylon-scratch}"
SCRATCH_WIN="${PYLON_WIN_SCRATCH_WIN:-${SCRATCH//\//\\\\}}"

cd "$ROOT" || exit 2

# shellcheck source=native/check-select.sh
source "$NATIVE/check-select.sh" || exit $?

if [ "$((SEL_VOICE + SEL_ENGINE + SEL_CORE + SEL_CLIENT + SEL_ACTIVITIES + SEL_FMT + SEL_FMT_CLIENT + SEL_FMT_ACTIVITIES + SEL_WEB + SEL_FMT_WEB))" -eq 0 ]; then
  echo "nothing changed against $BASE in native paths: nothing to run on Windows"
  exit 0
fi

if [ "$PLAN" = 1 ]; then
  echo "would run on Windows (base $BASE, $MODE): fmt=$SEL_FMT fmt:client=$SEL_FMT_CLIENT fmt:activities=$SEL_FMT_ACTIVITIES fmt:web=$SEL_FMT_WEB clippy+test voice=$SEL_VOICE media-engine=$SEL_ENGINE audio-capture-core=$SEL_CORE client=$SEL_CLIENT activities=$SEL_ACTIVITIES (with js:activities) web=$SEL_WEB (with the engine)"
  exit 0
fi

if [ "$MODE" = full ]; then
  SELECT_ARG=all
else
  TOKENS=()
  [ "$SEL_FMT" = 1 ] && TOKENS+=(fmt:voice)
  [ "$SEL_FMT_CLIENT" = 1 ] && TOKENS+=(fmt:client)
  [ "$SEL_FMT_ACTIVITIES" = 1 ] && TOKENS+=(fmt:activities)
  [ "$SEL_FMT_WEB" = 1 ] && TOKENS+=(fmt:web)
  [ "$SEL_VOICE" = 1 ] && TOKENS+=(voice)
  [ "$SEL_ENGINE" = 1 ] && TOKENS+=(media-engine)
  [ "$SEL_CORE" = 1 ] && TOKENS+=(audio-capture-core)
  [ "$SEL_CLIENT" = 1 ] && TOKENS+=(client)
  [ "$SEL_ACTIVITIES" = 1 ] && TOKENS+=(activities)
  [ "$SEL_WEB" = 1 ] && TOKENS+=(web)
  SELECT_ARG=$(IFS=,; echo "${TOKENS[*]}")
fi

if [ -z "$LAPTOP" ]; then
  echo "error: set PYLON_WIN_HOST=user@host before running native/check-windows.sh" >&2
  exit 2
fi

TMP=$(mktemp -d "${TMPDIR:-/tmp}/check-windows.XXXXXX")
trap 'rm -rf "$TMP"' EXIT

fail() { echo "$1" >&2; [ -s "$TMP/err" ] && grep -v '^\*\*' "$TMP/err" >&2; exit "${2:-1}"; }

ssh $LAPTOP hostname > "$TMP/host" 2> "$TMP/err" || { echo "laptop does not answer" >&2; exit 3; }
echo "laptop: $(tr -d '\r\n' < "$TMP/host")"

# The submodules are in the working tree as plain directories; their .git entries are files
# that would confuse the laptop's copy, hence the exclusion. Dereference (-h) turns in-tree
# file symlinks (e.g. gpui's README.md / LICENSE-APACHE) into regular files on Windows while
# skipping editor/agent metadata (.claude).
tar -czhf "$TMP/native-src.tgz" -C "$ROOT" --exclude=.git --exclude=.claude --exclude=target --exclude=native/web/cef --exclude-vcs-ignores \
  native/media-engine native/voice native/audio-capture-core native/client native/activities native/web pylon-e2ee \
  src/renderer/src/assets/soundpacks/tts src/renderer/src/assets/soundpacks/default \
  src/renderer/src/activities/ui src/renderer/src/lib/activities src/renderer/src/styles \
  resources/tray build || fail "packing the sources failed"
echo "packed $(du -h "$TMP/native-src.tgz" | cut -f1) of sources"

for f in "$TMP/native-src.tgz" "$NATIVE/check.ps1" "$NATIVE/check-slow-tests.txt" "$NATIVE/check-known-warnings.txt"; do
  scp "$f" $LAPTOP:$SCRATCH/ 2> "$TMP/err" || fail "copying $(basename "$f") to the laptop failed"
done

# The laptop's shell is cmd: the backslashes below reach it as single ones.
ROOT_ARG=""
[ -n "${PYLON_WIN_ROOT:-}" ] && ROOT_ARG=" -Root ${PYLON_WIN_ROOT}"
ssh $LAPTOP "powershell -NoProfile -ExecutionPolicy Bypass -File $SCRATCH_WIN\\check.ps1 -Mode $MODE$ROOT_ARG -Archive $SCRATCH_WIN\\native-src.tgz -Select $SELECT_ARG" 2> "$TMP/err"
rc=$?
if [ -s "$TMP/err" ]; then
  grep -v '^\*\*' "$TMP/err" >&2 || true
fi
echo "laptop gate exit status: $rc"
exit $rc
