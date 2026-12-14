#!/usr/bin/env bash
# Runs the whole spike: fetches speech if missing, builds, runs every suite,
# runs the Electron client's RNNoise WASM over the noise-suppression inputs,
# and measures build time and binary size per candidate. Results land in out/.
#   ./run.sh            everything
#   ./run.sh quick      suites only (no size builds)
# PYLON_CLIENT: a client checkout with node_modules installed (for the RNNoise WASM
# reference); defaults to ../../../../client.
# The candidates are the pure Rust crates and the chain that ships. A comparison against WebRTC's
# C++ library and SpeexDSP was made once; its numbers are in the spike's report.
set -euo pipefail
cd "$(dirname "$0")"
ROOT="$(cd ../../.. && pwd)"
CLIENT="${PYLON_CLIENT:-$(cd "$ROOT/../client" && pwd)}"
DEV=(nix develop "$ROOT" -c)
TOOLS=(nix shell nixpkgs#ffmpeg nixpkgs#bc -c)
[ -f data/speech/far_moreau.wav ] || "${TOOLS[@]}" ./tools/fetch-speech.sh
"${TOOLS[@]}" "${DEV[@]}" cargo build --release
B=./target/release/mic-spike
$B probe calib aec export-ns
"${DEV[@]}" node tools/rnnoise-wasm.mjs "$CLIENT" out/ns_inputs out/external/rnnoise-wasm
"${DEV[@]}" node tools/rnnoise-wasm.mjs "$CLIENT" out/ns_inputs out/external-direct/rnnoise-wasm --direct
$B ns rnncheck agc bandlag tones transfer
$B cost --threads 1 --reps 5
"${DEV[@]}" python3 -I tools/summarize.py out > /dev/null
[ "${1:-}" = quick ] || "${TOOLS[@]}" "${DEV[@]}" ./tools/size-build.sh
ls out
