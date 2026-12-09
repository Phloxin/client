import assert from 'node:assert/strict'
import test from 'node:test'

import { RESET_STATE, sliderValueOf, stateForSlider } from './clientVolume.js'

test('a stored gain shows as whole percent', () => {
  assert.equal(sliderValueOf({ volume: 1, muted: false }), 100)
  assert.equal(sliderValueOf({ volume: 0, muted: true }), 0)
  assert.equal(sliderValueOf({ volume: 2, muted: false }), 200)
  assert.equal(sliderValueOf({ volume: 0.35, muted: false }), 35)
})

test('a gain that is not a whole percent rounds to the nearest', () => {
  assert.equal(sliderValueOf({ volume: 0.29 }), 29)
  assert.equal(sliderValueOf({ volume: 1.005 }), 100)
  assert.equal(sliderValueOf({ volume: 0.576 }), 58)
})

test('the slider position stays the stored volume while muted', () => {
  assert.equal(sliderValueOf({ volume: 1.5, muted: true }), 150)
})

test('a slider position becomes that gain, unmuted', () => {
  assert.deepEqual(stateForSlider(100), { volume: 1, muted: false })
  assert.deepEqual(stateForSlider(35), { volume: 0.35, muted: false })
  assert.deepEqual(stateForSlider(200), { volume: 2, muted: false })
})

test('dragging the slider to zero mutes', () => {
  assert.deepEqual(stateForSlider(0), { volume: 0, muted: true })
})

test('every slider position survives the trip through the store', () => {
  for (let value = 0; value <= 200; value++) {
    assert.equal(sliderValueOf(stateForSlider(value)), value)
  }
})

test('a reset is 100% and unmuted', () => {
  assert.deepEqual(RESET_STATE, { volume: 1, muted: false })
  assert.equal(sliderValueOf(RESET_STATE), 100)
})
