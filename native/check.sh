#!/usr/bin/env bash
# One command that says whether the native code is green: format, clippy, every test suite of
# the native workspaces and the JS tests of the voice protocol, of the voice process and of the
# activities' pages.
#
#   native/check.sh [quick|full] [--base <commit>] [--plan]
#
#   quick (default)  Only what the change touches. The change is every file that differs from
#                    the base commit (committed since, staged or not) plus untracked files. The
#                    default base is HEAD, so "quick" means "what I have not committed yet";
#                    pass --base <commit> to include commits as well, e.g. --base HEAD~3. A
#                    workspace is selected when a file under it or under one of its path
#                    dependencies changed (below). Tests listed in check-slow-tests.txt are
#                    skipped. With nothing changed there is nothing to run and the exit status
#                    is 0. Edits to the gate's own files (check.sh, check.ps1, the two lists)
#                    select nothing: use full after changing them.
#   full             Everything, including the slow tests.
#   --plan           Print which steps would run and exit (no tools are run).
#
# Path dependencies, read from the Cargo.toml files:
#   native/audio-capture-core  <- native/media-engine (pylon-media, feature audio), native/voice
#   pylon-e2ee                 <- native/media-engine (pylon-media), native/voice (pylon-voice-e2ee)
#   native/media-engine        <- native/voice (pylon-voice-cli uses pylon-media; the workspace
#                                 patches str0m from native/media-engine/vendor/str0m)
#   native/voice (pylon-voice-audio, -capture, -playout) <- native/media-engine (pylon-media-host,
#                                 feature voice)
#   native/activities          <- native/voice (pylon-chat-api, pylon-chat-core), native/client
#   native/voice (pylon-voice-signal) <- native/activities (pylon-activities-api)
#   native/activities, native/voice (pylon-voice-audio) <- native/web (pylon-web-host)
#   src/renderer/src/assets/soundpacks/tts is read by the voice playout tests.
#   src/renderer/src/{activities/ui,lib/activities,styles,assets/soundpacks/default} are read by the
#                                 tests of native/activities (they compare with Electron's files).
#   resources/tray is read by a test of native/client (the tray icons are made from its pictures).
# so a change in a dependency also runs its dependents.
#
# Steps: fmt (native/voice, native/client, native/activities and native/web: the other two workspaces are
# formatted by hand), clippy and tests per workspace, js. Each is timed and ends PASS, FAIL or
# SKIP; all of them run even when one fails, then one table is printed and the exit status is 1
# if any step failed. Logs of the steps are kept in a temporary folder whose path is printed
# (removed when everything passed).
#
# The media engine is built as it is shipped: pylon-media with `audio`, `decode`, `encode` and
# `capture`, the sidecar with `capture`, `voice` and `video`. FFmpeg, libva, PipeWire and libEGL come
# from the dev shell. None of its tests that run here captures a screen or the desktop's sound or asks
# a portal; those that drive the GPU's encoder are #[ignore]. The sidecar's unit tests run a second time
# without `encode` and `capture` (test:media-engine:bare-host): the refusals such a build answers
# with exist only there, and so does hello_first_and_protocol_checked here, whose last lines open
# the GPU's VA-API driver in a build with an encoder. native/voice builds pylon-media with all four
# features too: the call core watches video and sends a share and a camera.
#
# native/activities is built as its lock says (--locked) and without its feature `live`, whose tests
# need a running server and an account.
#
# native/web needs the browser engine for its helper: 340 MB that cef-dll-sys fetches into
# native/web/cef, checked against the published sum, when the helper is built. The gate does not
# fetch them: without them, or without the rig that keeps the engine off the desktop
# (native/web/in-rig.sh), the steps clippy:web:helper and test:web:engine are SKIP and say
# "skipped:" with the reason. To have them: cargo build -p pylon-web-helper, in native/web. The
# tests that play a YouTube video are never run here: they need the network and somebody else's
# server.
#
# Re-enters the repository's nix dev shell when it is not in one, so it can be called from
# anywhere. Never runs #[ignore] tests (those of native/media-engine touch the GPU).
#
# Clippy runs with the stable toolchain, in its own target directory (<workspace>/target/clippy,
# inside the ignored target dirs) so it does not invalidate the test builds. It does not pass
# -D warnings: the gate itself fails on every warning that check-known-warnings.txt does not
# list, and on every listed warning that has gone, so the list cannot rot. Linking with lld is
# switched off for the same reason the tests do not need it: the stable toolchain's bundled
# linker setup does not work with the dev shell's compiler wrapper.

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
    *) echo "unknown argument: $1 (usage: native/check.sh [quick|full] [--base <commit>])" >&2; exit 2 ;;
  esac
  shift
done

SELF=$(readlink -f "${BASH_SOURCE[0]}")
NATIVE=$(dirname "$SELF")
ROOT=$(dirname "$NATIVE")

if [ -z "${PYLON_CHECK_IN_SHELL:-}" ] && [ -z "${IN_NIX_SHELL:-}" ]; then
  export PYLON_CHECK_IN_SHELL=1
  PLAN_ARG=; [ "$PLAN" = 1 ] && PLAN_ARG=--plan
  exec nix develop "$ROOT" -c "$SELF" "$MODE" --base "$BASE" $PLAN_ARG
fi
for tool in cargo rustup node python3 git; do
  command -v "$tool" > /dev/null || { echo "$tool is not on PATH, not even in the dev shell" >&2; exit 2; }
done

cd "$ROOT" || exit 2
LOGS=$(mktemp -d "${TMPDIR:-/tmp}/native-check.XXXXXX")
KNOWN="$NATIVE/check-known-warnings.txt"
SLOW="$NATIVE/check-slow-tests.txt"
STARTED=$(date +%s.%N)

# ---- what changed ------------------------------------------------------------------------

# shellcheck source=native/check-select.sh
source "$NATIVE/check-select.sh" || exit $?

if [ "$((SEL_VOICE + SEL_ENGINE + SEL_CORE + SEL_CLIENT + SEL_ACTIVITIES + SEL_JS + SEL_FMT + SEL_FMT_CLIENT + SEL_FMT_ACTIVITIES + SEL_WEB + SEL_FMT_WEB))" -eq 0 ]; then
  echo "nothing changed against $BASE (neither committed since, nor modified, nor untracked in a checked path): nothing to run"
  rmdir "$LOGS"
  exit 0
fi

if [ "$PLAN" = 1 ]; then
  echo "would run (base $BASE, $MODE): fmt=$SEL_FMT fmt:client=$SEL_FMT_CLIENT fmt:activities=$SEL_FMT_ACTIVITIES fmt:web=$SEL_FMT_WEB clippy+test voice=$SEL_VOICE media-engine=$SEL_ENGINE audio-capture-core=$SEL_CORE client=$SEL_CLIENT activities=$SEL_ACTIVITIES (with js:activities) web=$SEL_WEB (with the engine) js=$SEL_JS"
  rmdir "$LOGS"
  exit 0
fi

# ---- step bookkeeping --------------------------------------------------------------------

ROWS=()
FAILED=0
NOTE=""
SKIPPED_LINES=""

# show_failed_tests <log>: what failed in a test step. Such a log ends with the results of the
# test binaries that ran after the failing one, so the lines are picked out instead: each failed
# test, its output up to the blank line that follows its panic message (40 lines of at most 10
# tests), and cargo's errors. Exits 1 when the log names no failed test.
show_failed_tests() {
  awk '
    { sub(/\r$/, "") }
    /^---- .* stdout ----$/ { block = blocks < 10; blocks++; lines = 0; panicked = 0; found = 1 }
    /^failures:$/ { block = 0 }
    block {
      print
      if (++lines >= 40 || (panicked && $0 == "")) block = 0
      if (/panicked at /) panicked = 1
      next
    }
    /^test .* \.\.\. FAILED$/ { print; found = 1; next }
    /^error:/ { print }
    END { exit !found }
  ' "$1"
}

# step <name> <selected 0|1> <function>: the function returns 0 for PASS, 1 for FAIL, 2 for
# SKIP, and may set NOTE. Its output goes to the step's log; what failed is shown: the failed
# tests of a test step, otherwise the log's end.
step() {
  local name=$1 selected=$2 fn=$3 log status t0 t1 rc
  log="$LOGS/${name//[: ]/_}.log"
  if [ "$selected" != 1 ]; then
    ROWS+=("$(printf '%-28s %-5s %7s  %s' "$name" SKIP - "not touched by the change")")
    return
  fi
  echo ">> $name" >&2
  NOTE=""
  SKIPPED_LINES=""
  t0=$(date +%s.%N)
  "$fn" > "$log" 2>&1
  rc=$?
  t1=$(date +%s.%N)
  case $rc in
    0) status=PASS ;;
    2) status=SKIP ;;
    *) status=FAIL; FAILED=1 ;;
  esac
  if [ "$status" = FAIL ]; then
    echo "---- $name failed, log in $log" >&2
    # A test step that names no failed test (a build that failed, a test binary that died) says
    # why at its end.
    if [[ $name != test:* ]] || ! show_failed_tests "$log" >&2; then
      echo "---- $name, last lines of the log" >&2
      tail -n 25 "$log" >&2
    fi
  elif [ -n "$SKIPPED_LINES" ]; then
    echo "---- $name skipped:" >&2
    printf '%s\n' "$SKIPPED_LINES" >&2
  fi
  ROWS+=("$(printf '%-28s %-5s %6.1fs  %s' "$name" "$status" "$(awk "BEGIN{print $t1-$t0}")" "$NOTE")")
}

# ---- fmt ---------------------------------------------------------------------------------

fmt_voice() {
  # Without --all: that would also format the path dependencies (the hand-formatted workspaces and
  # the pylon-e2ee submodule), which are not formatted by rustfmt.
  (cd native/voice && cargo fmt --check)
}

fmt_client() {
  (cd native/client && cargo fmt --check)
}

fmt_activities() {
  (cd native/activities && cargo fmt --check)
}

fmt_web() {
  (cd native/web && cargo fmt --check)
}

# ---- the browser engine ------------------------------------------------------------------

# Returns 2, a step's SKIP, and says why, unless the browser engine's files are there. The version is
# the one the lock file names.
engine_files() {
  local version
  version=$(sed -n '/^name = "cef-dll-sys"$/{n;s/^version = ".*+\(.*\)"$/\1/p}' "$NATIVE/web/Cargo.lock")
  [ -f "$NATIVE/web/cef/$version/cef_linux_x86_64/libcef.so" ] && return 0
  skip "the browser engine $version is not in native/web/cef"
}

skip() {
  NOTE="skipped: $1"
  SKIPPED_LINES="  $NOTE"
  echo "$NOTE"
  return 2
}

# ---- clippy ------------------------------------------------------------------------------

# clippy_ws <workspace dir name> <cargo clippy arguments>
clippy_ws() {
  local ws=$1; shift
  local dir="$NATIVE/$ws" json="$LOGS/clippy-$ws.json"
  (
    cd "$dir" || exit 1
    export RUSTFLAGS="-Clinker-features=-lld -Clink-self-contained=-linker"
    export RUSTC
    RUSTC=$(rustup which --toolchain stable rustc) || exit 1
    export CARGO_TARGET_DIR="$dir/target/clippy"
    rustup run stable cargo clippy "$@" --all-targets --no-deps --message-format=json > "$json"
  )
  local cargo_rc=$?
  # Reads cargo's JSON messages; a warning is identified by file and lint (line numbers drift),
  # counted once per source position because a library and its test build report the same one.
  python3 - "$ws" "$json" "$KNOWN" "$cargo_rc" << 'PY'
import json, sys, collections
ws, jpath, known_path, cargo_rc = sys.argv[1], sys.argv[2], sys.argv[3], int(sys.argv[4])
seen = {}
for line in open(jpath, errors="replace"):
    try:
        m = json.loads(line)
    except ValueError:
        continue
    if m.get("reason") != "compiler-message":
        continue
    msg = m["message"]
    if msg.get("level") not in ("warning", "error"):
        continue
    spans = [s for s in msg.get("spans", []) if s.get("is_primary")]
    if not spans:
        continue
    s = spans[0]
    lint = (msg.get("code") or {}).get("code") or ("error" if msg["level"] == "error" else "rustc")
    key = (s["file_name"], lint)
    seen[(s["file_name"], s["line_start"], s["column_start"], lint)] = msg.get("rendered", "")
have = collections.Counter((f, l) for (f, _, _, l) in seen)
want = {}
for line in open(known_path):
    line = line.split("#", 1)[0].split()
    if len(line) == 5 and line[0] == "linux" and line[1] == ws:
        want[(line[2], line[3])] = int(line[4])
bad = False
for key, n in sorted(have.items()):
    if n > want.get(key, 0):
        bad = True
        print(f"NEW   {key[0]} {key[1]}: {n} found, {want.get(key, 0)} listed")
        for pos, text in seen.items():
            if (pos[0], pos[3]) == key:
                print(text)
for key, n in sorted(want.items()):
    if have.get(key, 0) < n:
        bad = True
        print(f"GONE  {key[0]} {key[1]}: {have.get(key, 0)} found, {n} listed: update check-known-warnings.txt")
if cargo_rc != 0 and not any(l == "error" for (_, l) in have):
    bad = True
    print("cargo clippy failed without a diagnostic of its own")
known_n = sum(min(have.get(k, 0), n) for k, n in want.items())
print(f"{sum(have.values())} diagnostics, {known_n} of them known")
sys.exit(1 if bad else 0)
PY
  local rc=$?
  NOTE=$(tail -n 1 "$log" 2> /dev/null)
  return $rc
}

clippy_voice() { clippy_ws voice --workspace; }
ENGINE_ARGS=(-p pylon-media --features audio,decode,encode,capture,files
  -p pylon-media-host --features pylon-media-host/capture,pylon-media-host/voice,pylon-media-host/video
  -p pylon-video-output -p pylon-video-count)

clippy_engine() { clippy_ws media-engine "${ENGINE_ARGS[@]}"; }
clippy_core() { clippy_ws audio-capture-core; }
clippy_client() { clippy_ws client --workspace; }
clippy_activities() { clippy_ws activities --workspace --locked; }
clippy_web() { clippy_ws web -p pylon-web-ipc -p pylon-web-host --locked; }
clippy_web_helper() {
  engine_files || return
  clippy_ws web -p pylon-web-helper --locked
}

# ---- tests -------------------------------------------------------------------------------

SKIPS=()
# More arguments for the test programs of one step.
HARNESS=()
# What cargo is run with in one step.
RUNNER=()
if [ "$MODE" = quick ] && [ -f "$SLOW" ]; then
  while IFS= read -r name; do
    [ -n "$name" ] && SKIPS+=(--skip "$name")
  done < <(sed -e 's/#.*//' -e 's/[[:space:]]*$//' -e 's/^[[:space:]]*//' "$SLOW")
fi

# tests_ws <workspace dir name> <cargo test arguments>: sums the "test result" lines of every
# test binary, doc tests included.
tests_ws() {
  local ws=$1; shift
  local log="$LOGS/test_$ws.raw"
  # Without --no-fail-fast cargo stops at the first failing test binary: the ones after it do
  # not run, and the sums below miss them.
  (cd "$NATIVE/$ws" && "${RUNNER[@]}" cargo test --no-fail-fast "$@" -- "${SKIPS[@]}" "${HARNESS[@]}") > "$log" 2>&1
  local rc=$?
  cat "$log"
  local sums skipped_n
  sums=$(awk '/^test result:/ {
      for (i = 1; i <= NF; i++) {
        if ($i == "passed;") p += $(i-1)
        if ($i == "failed;") f += $(i-1)
        if ($i == "ignored;") g += $(i-1)
        if ($i == "out;") o += $(i-2)
      }
    } END { printf "%d passed, %d failed, %d ignored, %d filtered out", p, f, g, o }' "$log")
  skipped_n=$(awk '/^skipped:/ { n++ } END { print n + 0 }' "$log")
  if [ "$skipped_n" -gt 0 ]; then
    sums="$sums, $skipped_n skipped"
    SKIPPED_LINES=$(awk '/^skipped:/ { sub(/\r$/, ""); if (!seen[$0]++) print "  " $0 }' "$log")
  fi
  NOTE="$sums"
  return $rc
}

# Every target: an example of the workspace (the relay that live checks put between a client and
# the node) has tests of its own, and plain `cargo test` builds examples without running them.
tests_voice() { tests_ws voice --all-targets; }
tests_engine() {
  # In a build with an encoder this test ends by asking the GPU's driver what it encodes.
  local HARNESS=(--skip tests::hello_first_and_protocol_checked)
  tests_ws media-engine "${ENGINE_ARGS[@]}"
}
# The sidecar without `encode` and `capture`: what such a build refuses, and the test skipped above.
tests_engine_bare_host() { tests_ws media-engine -p pylon-media-host --features pylon-media-host/video --bins; }
tests_core() { tests_ws audio-capture-core; }
tests_client() { tests_ws client --workspace; }
tests_activities() { tests_ws activities --workspace --locked; }
# Without the engine: its tests are the next step's.
tests_web() {
  tests_ws web -p pylon-web-ipc -p pylon-web-host --locked --lib --bins --examples --test lifetime
}

# The helper as it is, and once more with its own check of who a page is left out, for the tests
# that the client's side refuses such a page by itself. One test at a time: they measure time.
tests_web_engine() {
  engine_files || return
  "$NATIVE/web/in-rig.sh" --check || { skip "no rig (e2e/rig) to keep the browser engine off the desktop"; return; }
  (
    cd "$NATIVE/web" || exit 1
    cargo build --locked -p pylon-web-helper --bin pylon-web-helper \
      && cargo build --locked -p pylon-web-helper --bin pylon-web-helper --features bridge-everywhere \
        --target-dir target/bridge-everywhere
  ) || return 1
  local HARNESS=(--test-threads=1) RUNNER=("$NATIVE/web/in-rig.sh" env
    PYLON_WEB_HELPER="$NATIVE/web/target/debug/pylon-web-helper"
    PYLON_WEB_HELPER_OPEN="$NATIVE/web/target/bridge-everywhere/debug/pylon-web-helper")
  tests_ws web -p pylon-web-helper -p pylon-web-host --locked --lib --test engine --test activities --test bridge \
    --test sound --test input --test ending
}

# ---- js ----------------------------------------------------------------------------------

js_checks() {
  local rc=0 f n=0
  node --test src/renderer/src/lib/soup/protocol.test.mjs src/renderer/src/lib/soup/nativeVoice.test.mjs \
    src/renderer/src/lib/soup/nativeVoiceCall.test.mjs src/renderer/src/lib/soup/auxTransport.test.mjs \
    src/main/voiceHost.test.mjs src/main/nativeVoiceSetting.test.mjs \
    src/renderer/src/lib/e2ee/engineKids.test.mjs src/renderer/src/lib/e2ee/receiveKeys.test.mjs \
    src/renderer/src/lib/e2ee/receiveKeys.worker.test.mjs \
    src/renderer/src/components/nativeVoiceAudio.test.mjs \
    src/renderer/src/lib/soup/nativePlayout.test.mjs src/renderer/src/lib/soup/nativeVoiceStats.test.mjs \
    src/main/frameBridgePath.test.mjs src/main/nativeMediaSetting.test.mjs \
    src/main/fakeVoiceSidecar.test.mjs src/renderer/src/lib/soup/nativeVoiceVideo.test.mjs \
    src/preload/nativeVideo.test.mjs src/renderer/src/lib/soup/nativeVideo.test.mjs \
    src/renderer/src/lib/soup/nativeStreams.test.mjs src/renderer/src/lib/soup/nativeStreamRows.test.mjs \
    src/renderer/src/lib/soup/nativeFrames.test.mjs \
    src/renderer/src/lib/streamDebugInfo.test.mjs src/renderer/src/lib/streamTiles.test.mjs \
    src/renderer/src/lib/soup/senderCodecDowngrade.test.mjs || rc=1
  for f in src/renderer/src/lib/e2ee/*.js src/renderer/src/lib/soup/*.js src/renderer/src/lib/soup/*.mjs src/renderer/src/lib/e2ee/*.mjs \
    src/main/*.js src/main/*.mjs src/preload/*.js; do
    [ -f "$f" ] || continue
    n=$((n + 1))
    node --check "$f" || { echo "syntax error in $f"; rc=1; }
  done
  NOTE="protocol, voice process and encryption worker tests, syntax of $n files"
  return $rc
}

# The quotes keep the pattern for node, which exits 0 when it matches no file: no test is a failure.
js_activities() {
  local log="$LOGS/js_activities.raw" rc
  node --test --test-reporter=tap "native/activities/pylon-activities-bundles/js-tests/*.test.mjs" > "$log" 2>&1
  rc=$?
  cat "$log"
  NOTE=$(awk '$1 == "#" && $2 == "pass" { p = $3 } $1 == "#" && $2 == "fail" { f = $3 }
    $1 == "#" && $2 == "skipped" { s = $3 } END { printf "%d passed, %d failed, %d skipped", p, f, s }' "$log")
  [[ $NOTE != "0 passed"* ]] || rc=1
  return $rc
}

# ---- run ---------------------------------------------------------------------------------

step "fmt:voice" $SEL_FMT fmt_voice
step "fmt:client" $SEL_FMT_CLIENT fmt_client
step "fmt:activities" $SEL_FMT_ACTIVITIES fmt_activities
step "fmt:web" $SEL_FMT_WEB fmt_web
step "clippy:voice" $SEL_VOICE clippy_voice
step "clippy:media-engine" $SEL_ENGINE clippy_engine
step "clippy:audio-capture-core" $SEL_CORE clippy_core
step "clippy:client" $SEL_CLIENT clippy_client
step "clippy:activities" $SEL_ACTIVITIES clippy_activities
step "clippy:web" $SEL_WEB clippy_web
step "clippy:web:helper" $SEL_WEB clippy_web_helper
step "test:voice" $SEL_VOICE tests_voice
step "test:media-engine" $SEL_ENGINE tests_engine
step "test:media-engine:bare-host" $SEL_ENGINE tests_engine_bare_host
step "test:audio-capture-core" $SEL_CORE tests_core
step "test:client" $SEL_CLIENT tests_client
step "test:activities" $SEL_ACTIVITIES tests_activities
step "test:web" $SEL_WEB tests_web
step "test:web:engine" $SEL_WEB tests_web_engine
step "js" $SEL_JS js_checks
step "js:activities" $SEL_ACTIVITIES js_activities

WALL=$(awk "BEGIN{print $(date +%s.%N)-$STARTED}")
echo
echo "native check: $MODE, base $BASE"
printf '%-28s %-5s %7s  %s\n' STEP RESULT TIME DETAIL
printf '%s\n' "${ROWS[@]}"
printf 'wall time %.0f s' "$WALL"
if [ "$MODE" = quick ] && [ "${#SKIPS[@]}" -gt 0 ]; then
  printf ', slow tests skipped: %d (check-slow-tests.txt; run full for them)' "$((${#SKIPS[@]} / 2))"
fi
echo
if [ "$FAILED" = 1 ]; then
  echo "RESULT: FAIL (logs in $LOGS)"
  exit 1
fi
echo "RESULT: PASS"
rm -rf "$LOGS"
exit 0
