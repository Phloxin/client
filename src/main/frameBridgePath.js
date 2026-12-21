// Where a window's preload loads the frame bridge from: the native addon that is the host's end of
// the media engine's frame channel (native/frame-bridge). Kept apart from mediaEngine.js, which
// imports Electron, so it can be tested.
//
//   1. PYLON_FRAME_BRIDGE, if set: that path and no other, whether or not the file exists.
//   2. Otherwise: packaged, <resources>/frame-bridge/<name>; not packaged, <app path>/native/
//      frame-bridge/<name> (where its build puts it).
// The frame channel exists on Linux x64 only: elsewhere there is none (null). <name> is
// frame-bridge.linux-x64-gnu.node.
import { join as nativeJoin } from 'node:path'

export const FRAME_BRIDGE_NAME = 'frame-bridge.linux-x64-gnu.node'

//   env           the value of PYLON_FRAME_BRIDGE (undefined when unset)
//   platform      process.platform
//   arch          process.arch
//   isPackaged    app.isPackaged
//   resourcesPath process.resourcesPath
//   appPath       app.getAppPath()
//   join          the path join to use (node:path's by default)
export function frameBridgePath({
  env,
  platform,
  arch,
  isPackaged,
  resourcesPath,
  appPath,
  join = nativeJoin
}) {
  if (platform !== 'linux' || arch !== 'x64') return null
  const override = typeof env === 'string' ? env.trim() : ''
  if (override) return override
  return isPackaged
    ? join(resourcesPath, 'frame-bridge', FRAME_BRIDGE_NAME)
    : join(appPath, 'native', 'frame-bridge', FRAME_BRIDGE_NAME)
}
