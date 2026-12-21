// Loads the frame bridge built for this platform (`npm run build` in this folder, or cargo build
// --release and a copy of target/release/libframe_bridge.so to frame-bridge.linux-x64-gnu.node).
// Linux only: elsewhere it throws, and the caller treats the frame channel as unavailable.
if (process.platform !== 'linux' || process.arch !== 'x64') {
  throw new Error(`frame-bridge: no build for ${process.platform}-${process.arch}`)
}
module.exports = require('./frame-bridge.linux-x64-gnu.node')
