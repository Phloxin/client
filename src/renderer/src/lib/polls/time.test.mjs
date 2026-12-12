import { test } from 'node:test'
import assert from 'node:assert/strict'
import {
  ENDS_SOON_MS,
  MAX_TICK_MS,
  closeCheckDelay,
  closesAroundText,
  dayPhrase,
  durationWords,
  formatTimeLeft,
  nextTickDelay,
  timeLeftLabel
} from './time.js'

const s = 1000
const m = 60 * s
const h = 60 * m
const d = 24 * h

test('the countdown reads in its two largest units', () => {
  assert.equal(formatTimeLeft(3 * d + 4 * h + 20 * m), '3 d 4 h')
  assert.equal(formatTimeLeft(3 * d + 20 * m), '3 d')
  assert.equal(formatTimeLeft(2 * h + 14 * m + 30 * s), '2 h 14 m')
  assert.equal(formatTimeLeft(2 * h), '2 h')
  assert.equal(formatTimeLeft(45 * m + 59 * s), '45 m')
  assert.equal(formatTimeLeft(3 * m), '3 m')
  assert.equal(formatTimeLeft(45 * s), '45 s')
})

test('seconds round up, so the last one shows until the end', () => {
  assert.equal(formatTimeLeft(400), '1 s')
  assert.equal(formatTimeLeft(59_200), '1 m')
  assert.equal(formatTimeLeft(59_000), '59 s')
  assert.equal(formatTimeLeft(-5), '0 s')
})

test('the pill warns in the last five minutes', () => {
  assert.deepEqual(timeLeftLabel(2 * h + 14 * m), { text: 'Closes in 2 h 14 m', endsSoon: false })
  assert.deepEqual(timeLeftLabel(3 * m), { text: 'Closes in 3 m', endsSoon: true })
  assert.equal(timeLeftLabel(ENDS_SOON_MS).endsSoon, true)
  assert.equal(timeLeftLabel(ENDS_SOON_MS + 1).endsSoon, false)
})

// The countdown text `delay` ms from now differs from now's, and one ms sooner it does not.
function changesExactlyAfter(remaining) {
  const delay = nextTickDelay(remaining)
  const before = timeLeftLabel(remaining)
  const after = timeLeftLabel(remaining - delay)
  const justBefore = timeLeftLabel(remaining - delay + 1)
  return (
    (after.text !== before.text || after.endsSoon !== before.endsSoon) &&
    justBefore.text === before.text &&
    justBefore.endsSoon === before.endsSoon
  )
}

test('the countdown redraws exactly when its text changes', () => {
  for (const remaining of [
    45_300,
    59_200,
    61_000,
    2 * m + 14 * s,
    5 * m + 30 * s,
    50 * m + 1,
    h + 5
  ]) {
    assert.ok(changesExactlyAfter(remaining), `at ${remaining} ms`)
  }
})

test('far from the end it still redraws at least every minute', () => {
  assert.equal(nextTickDelay(3 * d + 4 * h + 20 * m), MAX_TICK_MS)
  assert.equal(nextTickDelay(2 * h + 14 * m + 30 * s), 30 * s + s)
  assert.ok(nextTickDelay(12 * s + 300) <= s)
})

test('it redraws at the expiry and stays coarse after it', () => {
  assert.equal(nextTickDelay(400), 400)
  assert.equal(nextTickDelay(0), MAX_TICK_MS)
  assert.equal(nextTickDelay(-100), MAX_TICK_MS)
  assert.ok(nextTickDelay(1) >= 20)
})

test('it redraws when the warning starts', () => {
  assert.equal(nextTickDelay(ENDS_SOON_MS + 10 * s), 10 * s)
})

test('the close check waits until the expiry, but never more than a minute at a time', () => {
  assert.equal(MAX_TICK_MS, m)
  assert.equal(closeCheckDelay(5 * s), 5 * s)
  assert.equal(closeCheckDelay(m), m)
  assert.equal(closeCheckDelay(m + 1), m)
  // A 30-day poll, past what one setTimeout can wait, and a machine that may
  // sleep through it: still a look every minute.
  assert.equal(closeCheckDelay(30 * d), m)
})

test('a day phrase names today, yesterday, tomorrow, a weekday or a date', () => {
  const now = new Date(2026, 11, 12, 16, 0).getTime()
  assert.equal(dayPhrase(new Date(2026, 11, 12, 23, 59).getTime(), now), 'today')
  assert.equal(dayPhrase(new Date(2026, 11, 11, 9, 0).getTime(), now), 'yesterday')
  assert.equal(dayPhrase(new Date(2026, 11, 13, 1, 0).getTime(), now), 'tomorrow')
  assert.match(dayPhrase(new Date(2026, 11, 15, 1, 0).getTime(), now), /^on \w+day$/)
  assert.match(dayPhrase(new Date(2026, 11, 26, 1, 0).getTime(), now), /^on .*26/)
})

test('durations read as the dialog says them', () => {
  assert.equal(durationWords(h), '1 hour')
  assert.equal(durationWords(24 * h), '24 hours')
  assert.equal(durationWords(3 * d), '3 days')
  assert.equal(durationWords(7 * d), '1 week')
  assert.equal(durationWords(14 * d), '2 weeks')
  assert.equal(durationWords(30 * d), '30 days')
  assert.equal(durationWords(m), '1 minute')
  assert.equal(durationWords(90 * m), '90 minutes')
})

test('the help line says when a poll sent now closes', () => {
  const now = new Date(2026, 11, 12, 16, 12).getTime()
  const at = (t) => (t === now + 24 * h ? '4:12 PM' : '?')
  assert.equal(
    closesAroundText(24 * h, now, at),
    'Voting closes 24 hours after you send it, around 4:12 PM tomorrow.'
  )
})
