import assert from 'node:assert/strict'
import test from 'node:test'

import { formatClock, formatHourMinute, formatLongDate, formatShortDateTime } from './timeFormat.js'

// A spread of instants: both halves of the day, midnight and noon, month and
// year edges, and the hours around the usual DST switches.
const base = Date.UTC(2026, 0, 1)
const instants = [
  0,
  base,
  Date.UTC(2026, 2, 8, 9, 59),
  Date.UTC(2026, 2, 29, 0, 30),
  Date.UTC(2026, 9, 25, 1, 15),
  Date.UTC(2026, 10, 1, 6, 0),
  Date.UTC(2026, 11, 31, 23, 59, 59),
  ...Array.from({ length: 200 }, (_, i) => base + i * 7_919_000)
]

test('formatClock gives what toLocaleTimeString gives with the same options', () => {
  for (const ts of instants) {
    const expected = new Date(ts).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })
    assert.equal(formatClock(ts), expected, `at ${new Date(ts).toISOString()}`)
  }
})

test('formatShortDateTime gives what toLocaleString gives with the same options', () => {
  for (const ts of instants) {
    const expected = new Date(ts).toLocaleString([], { dateStyle: 'short', timeStyle: 'short' })
    assert.equal(formatShortDateTime(ts), expected, `at ${new Date(ts).toISOString()}`)
  }
})

test('formatHourMinute gives what toLocaleTimeString gives with the same options', () => {
  for (const ts of instants) {
    const expected = new Date(ts).toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' })
    assert.equal(formatHourMinute(ts), expected, `at ${new Date(ts).toISOString()}`)
  }
})

test('formatLongDate gives what toLocaleDateString gives with the same options', () => {
  for (const ts of instants) {
    const expected = new Date(ts).toLocaleDateString([], {
      month: 'long',
      day: 'numeric',
      year: 'numeric'
    })
    assert.equal(formatLongDate(ts), expected, `at ${new Date(ts).toISOString()}`)
  }
})

test('all four take what new Date takes: a Date and an ISO string read the same as the number', () => {
  const ts = Date.UTC(2026, 5, 15, 13, 5)
  for (const value of [new Date(ts), new Date(ts).toISOString()]) {
    assert.equal(formatClock(value), formatClock(ts))
    assert.equal(formatShortDateTime(value), formatShortDateTime(ts))
    assert.equal(formatHourMinute(value), formatHourMinute(ts))
    assert.equal(formatLongDate(value), formatLongDate(ts))
  }
})

// Setting process.env.TZ moves the zone for later Date and Intl calls in
// Node. Each test file runs in its own process, and the zone is put back
// afterwards so the other tests here keep the system zone.
function inZone(tz, fn) {
  const saved = process.env.TZ
  process.env.TZ = tz
  try {
    return fn()
  } finally {
    if (saved === undefined) delete process.env.TZ
    else process.env.TZ = saved
  }
}

const uncachedClock = (ts) =>
  new Date(ts).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })
const uncachedShortDateTime = (ts) =>
  new Date(ts).toLocaleString([], { dateStyle: 'short', timeStyle: 'short' })
const uncachedHourMinute = (ts) =>
  new Date(ts).toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' })
const uncachedLongDate = (ts) =>
  new Date(ts).toLocaleDateString([], { month: 'long', day: 'numeric', year: 'numeric' })

test('after the system timezone changes, all four give what the uncached calls give in the new zone', () => {
  const berlin = inZone('Europe/Berlin', () => {
    for (const ts of instants) {
      assert.equal(formatClock(ts), uncachedClock(ts))
      assert.equal(formatShortDateTime(ts), uncachedShortDateTime(ts))
      assert.equal(formatHourMinute(ts), uncachedHourMinute(ts))
      assert.equal(formatLongDate(ts), uncachedLongDate(ts))
    }
    return instants.map(formatClock)
  })
  const tokyo = inZone('Asia/Tokyo', () => {
    for (const ts of instants) {
      assert.equal(formatClock(ts), uncachedClock(ts), `at ${new Date(ts).toISOString()}`)
      assert.equal(formatShortDateTime(ts), uncachedShortDateTime(ts))
      assert.equal(formatHourMinute(ts), uncachedHourMinute(ts))
      assert.equal(formatLongDate(ts), uncachedLongDate(ts))
    }
    return instants.map(formatClock)
  })
  assert.notDeepEqual(
    tokyo,
    berlin,
    'the two zones must print differently for this to test anything'
  )
})

test('the formatters are built once per zone, with rows from both sides of DST, and again when the zone moves', async (t) => {
  // Count constructions on a fresh copy of the module, so earlier tests do
  // not decide when it builds.
  const Original = Intl.DateTimeFormat
  let built = 0
  Intl.DateTimeFormat = new Proxy(Original, {
    construct(target, args, newTarget) {
      built++
      return Reflect.construct(target, args, newTarget)
    }
  })
  t.after(() => {
    Intl.DateTimeFormat = Original
  })
  const fresh = await import('./timeFormat.js?construction-count')

  // Rows alternating between Berlin winter (UTC+1) and summer (UTC+2) times.
  const winter = Date.UTC(2026, 0, 15, 12)
  const summer = Date.UTC(2026, 6, 15, 12)
  inZone('Europe/Berlin', () => {
    for (let i = 0; i < 10; i++) {
      for (const ts of [winter, summer, ...instants]) {
        fresh.formatClock(ts)
        fresh.formatShortDateTime(ts)
        fresh.formatHourMinute(ts)
        fresh.formatLongDate(ts)
      }
    }
    fresh.formatClock(NaN)
  })
  // One of each of the four formatters.
  assert.equal(built, 4)

  inZone('Asia/Tokyo', () => {
    for (const ts of instants) fresh.formatClock(ts)
  })
  assert.equal(built, 8)
})

test('an invalid date reads "Invalid Date", as the toLocale methods do, instead of throwing', () => {
  for (const value of [undefined, NaN, 'not a date']) {
    assert.equal(
      formatClock(value),
      new Date(value).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })
    )
    assert.equal(
      formatShortDateTime(value),
      new Date(value).toLocaleString([], { dateStyle: 'short', timeStyle: 'short' })
    )
    assert.equal(formatHourMinute(value), uncachedHourMinute(value))
    assert.equal(formatLongDate(value), uncachedLongDate(value))
  }
})
