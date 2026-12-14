// The "Native voice" setting and PYLON_NATIVE_VOICE (nativeVoiceSetting.js).
//   node --test src/main/nativeVoiceSetting.test.mjs
import assert from 'node:assert/strict'
import test from 'node:test'

import {
  nativeVoiceEnabled,
  nativeVoiceOverride,
  nativeVoiceSettingApplies
} from './nativeVoiceSetting.js'

test('unset, the stored setting decides, and only true turns it on', () => {
  assert.equal(nativeVoiceEnabled({ env: undefined, setting: true }), true)
  assert.equal(nativeVoiceEnabled({ env: undefined, setting: false }), false)
  assert.equal(nativeVoiceEnabled({ env: undefined, setting: undefined }), false)
  assert.equal(nativeVoiceEnabled({ env: undefined, setting: 'true' }), false)
  assert.equal(nativeVoiceEnabled({ env: '  ', setting: true }), true)
})

test('PYLON_NATIVE_VOICE on and off win over the setting', () => {
  assert.equal(nativeVoiceEnabled({ env: 'on', setting: false }), true)
  assert.equal(nativeVoiceEnabled({ env: ' on ', setting: undefined }), true)
  assert.equal(nativeVoiceEnabled({ env: 'off', setting: true }), false)
})

test('any other PYLON_NATIVE_VOICE value is off, whatever the setting says', () => {
  for (const env of ['1', 'yes', 'ON', 'true']) {
    assert.equal(nativeVoiceEnabled({ env, setting: true }), false, env)
    assert.equal(nativeVoiceOverride(env), 'invalid')
  }
  assert.equal(nativeVoiceOverride(undefined), null)
  assert.equal(nativeVoiceOverride(''), null)
  assert.equal(nativeVoiceOverride('on'), 'on')
  assert.equal(nativeVoiceOverride('off'), 'off')
})

test('the setting applies on Windows and Linux only', () => {
  assert.equal(nativeVoiceSettingApplies({ platform: 'win32' }), true)
  assert.equal(nativeVoiceSettingApplies({ platform: 'linux' }), true)
  assert.equal(nativeVoiceSettingApplies({ platform: 'darwin' }), false)
})
