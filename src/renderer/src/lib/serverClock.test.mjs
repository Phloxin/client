import { test } from 'node:test'
import assert from 'node:assert/strict'
import { clearServerTime, serverNow, setServerTime } from './serverClock.js'

test('the server clock runs at the offset seen at login', () => {
  setServerTime(10_000, 4_000)
  assert.equal(serverNow(4_000), 10_000)
  assert.equal(serverNow(5_500), 11_500)
  clearServerTime()
})

test('a clock behind the server and one ahead both come out right', () => {
  setServerTime(1_000, 61_000)
  assert.equal(serverNow(61_000), 1_000)
  clearServerTime()
  assert.equal(serverNow(61_000), 61_000)
})

test('a response without server_time leaves the local clock as it is', () => {
  setServerTime(10_000, 4_000)
  setServerTime(undefined, 4_000)
  assert.equal(serverNow(7_000), 7_000)
  setServerTime(Number.NaN, 4_000)
  assert.equal(serverNow(7_000), 7_000)
})
