// Where the frame bridge is loaded from (frameBridgePath.js).
//   node --test src/main/frameBridgePath.test.mjs
import assert from 'node:assert/strict'
import { posix } from 'node:path'
import test from 'node:test'

import { FRAME_BRIDGE_NAME, frameBridgePath } from './frameBridgePath.js'

const base = {
  platform: 'linux',
  arch: 'x64',
  isPackaged: false,
  resourcesPath: '/opt/pylon/resources',
  appPath: '/src/client',
  join: posix.join
}

test('the build in the source tree when not packaged, the resources when packaged', () => {
  assert.equal(frameBridgePath(base), `/src/client/native/frame-bridge/${FRAME_BRIDGE_NAME}`)
  assert.equal(
    frameBridgePath({ ...base, isPackaged: true }),
    `/opt/pylon/resources/frame-bridge/${FRAME_BRIDGE_NAME}`
  )
})

test('PYLON_FRAME_BRIDGE wins, and a blank one is no override', () => {
  assert.equal(frameBridgePath({ ...base, env: ' /tmp/fb.node ' }), '/tmp/fb.node')
  assert.equal(
    frameBridgePath({ ...base, env: '  ' }),
    `/src/client/native/frame-bridge/${FRAME_BRIDGE_NAME}`
  )
})

test('there is none but on Linux x64, override or not', () => {
  for (const [platform, arch] of [
    ['win32', 'x64'],
    ['darwin', 'arm64'],
    ['linux', 'arm64']
  ]) {
    assert.equal(frameBridgePath({ ...base, platform, arch, env: '/tmp/fb.node' }), null)
  }
})
