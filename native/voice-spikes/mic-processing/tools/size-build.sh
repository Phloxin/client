#!/usr/bin/env bash
# Cold release build of the harness with one candidate at a time, stripped, no
# debug info: build time and binary size per candidate against a no-candidate
# baseline. Run inside the nix dev shell (see run.sh).
set -euo pipefail
cd "$(dirname "$0")/.."
out=out/sizes.md
echo "| features | cold build (s) | stripped binary (bytes) | added over baseline (KiB) |" > "$out"
echo "|---|---:|---:|---:|" >> "$out"
base=0
for f in none sonora aec3 nnnoiseless; do
  dir=target/size-$f
  rm -rf "$dir"
  feat=(--no-default-features)
  [ "$f" != none ] && feat+=(--features "$f")
  start=$(date +%s.%N)
  CARGO_PROFILE_RELEASE_DEBUG=0 CARGO_PROFILE_RELEASE_STRIP=symbols CARGO_TARGET_DIR="$dir" \
    cargo build --release --quiet "${feat[@]}" 2>/dev/null
  end=$(date +%s.%N)
  size=$(stat -c %s "$dir/release/mic-spike")
  [ "$f" = none ] && base=$size
  printf "| %s | %.0f | %d | %.0f |\n" "$f" "$(echo "$end - $start" | bc)" "$size" "$(echo "($size - $base)/1024" | bc -l)" >> "$out"
done
cat "$out"
