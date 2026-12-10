import assert from 'node:assert/strict'
import test from 'node:test'

import { transparencyActive } from './uiSettings.js'

test('transparency off fades nothing on any platform', () => {
  for (const platform of ['linux', 'win32', 'darwin']) {
    assert.equal(transparencyActive({ enabled: false, platform, windowTransparent: true }), false)
  }
})

test('linux keeps surfaces opaque until the window is created transparent', () => {
  // Fading the surfaces over an opaque window only reveals its solid backing color.
  assert.equal(
    transparencyActive({ enabled: true, platform: 'linux', windowTransparent: false }),
    false
  )
})

test('linux fades surfaces in a transparent window', () => {
  assert.equal(
    transparencyActive({ enabled: true, platform: 'linux', windowTransparent: true }),
    true
  )
})

test('windows fades surfaces without a transparent window', () => {
  assert.equal(
    transparencyActive({ enabled: true, platform: 'win32', windowTransparent: false }),
    true
  )
})
