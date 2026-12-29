#!/bin/bash
# Builds the frame bridge, the addon through which a window's preload takes pictures from the
# sidecar (native/frame-bridge), and puts it where the app looks when it is not packaged and
# where electron-builder.yml takes it from: native/frame-bridge/frame-bridge.linux-x64-gnu.node.
# Linux x64 only: the frame channel exists nowhere else.
#
# Cargo and a copy, not `npm run build` in that folder: the napi CLI there rewrites the
# hand-written index.js beside the addon. Then the addon is loaded once by plain node, so a build
# that cannot be loaded fails here and not in a user's window.
#
# Needs cargo and node. Run by the workflows' build step for it; arguments: none.
set -e -o pipefail
bridge=$(cd "$(dirname "$0")/../../frame-bridge" && pwd)
[ "$(uname -s)-$(uname -m)" = Linux-x86_64 ] || { echo 'the frame bridge is built on Linux x64 only' >&2; exit 1; }
target=${CARGO_TARGET_DIR:-$bridge/target}
cargo build --release --locked --manifest-path "$bridge/Cargo.toml" --target-dir "$target"
install -m755 "$target/release/libframe_bridge.so" "$bridge/frame-bridge.linux-x64-gnu.node"
node -e 'require(process.argv[1]); console.log("frame bridge loaded")' "$bridge/frame-bridge.linux-x64-gnu.node"
ls -l "$bridge/frame-bridge.linux-x64-gnu.node"
