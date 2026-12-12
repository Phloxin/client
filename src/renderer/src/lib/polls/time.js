// A poll's countdown and the times around it, as words. Pure: every function
// takes the times it needs.

import { formatLongDate } from '../timeFormat.js'

const SECOND = 1000
const MINUTE = 60 * SECOND
const HOUR = 60 * MINUTE
const DAY = 24 * HOUR

// Under this much time left the countdown turns into a warning.
export const ENDS_SOON_MS = 5 * MINUTE

// A countdown is never redrawn less often than this, so a machine that slept
// or a clock that jumped is caught up on within the minute.
export const MAX_TICK_MS = MINUTE

// The units a countdown shows at `seconds` left: days and hours, hours and
// minutes, minutes, then seconds. `step` is how many seconds its last unit is.
function countdownParts(seconds) {
  if (seconds >= 86_400) {
    return {
      step: 3600,
      text: pair(Math.floor(seconds / 86_400), 'd', Math.floor((seconds % 86_400) / 3600), 'h')
    }
  }
  if (seconds >= 3600) {
    return {
      step: 60,
      text: pair(Math.floor(seconds / 3600), 'h', Math.floor((seconds % 3600) / 60), 'm')
    }
  }
  if (seconds >= 60) return { step: 60, text: `${Math.floor(seconds / 60)} m` }
  return { step: 1, text: `${seconds} s` }
}

const pair = (a, aUnit, b, bUnit) => (b ? `${a} ${aUnit} ${b} ${bUnit}` : `${a} ${aUnit}`)

// Whole seconds left, rounded up: "1 s" shows until the very end.
const secondsLeft = (remainingMs) => Math.max(0, Math.ceil(remainingMs / SECOND))

// "3 d 4 h", "2 h 14 m", "2 h", "45 m", "45 s".
export function formatTimeLeft(remainingMs) {
  return countdownParts(secondsLeft(remainingMs)).text
}

// The pill over an open poll: its text and whether it is in its last minutes.
export function timeLeftLabel(remainingMs) {
  return {
    text: `Closes in ${formatTimeLeft(remainingMs)}`,
    endsSoon: remainingMs <= ENDS_SOON_MS
  }
}

// How long until the countdown at `remainingMs` reads differently or turns
// into a warning, so it is redrawn only when it changes: every second in the
// last minute, every minute below a day, every hour above. Never longer than
// MAX_TICK_MS, never shorter than a frame or two.
export function nextTickDelay(remainingMs) {
  if (remainingMs <= 0) return MAX_TICK_MS
  const seconds = secondsLeft(remainingMs)
  const { step } = countdownParts(seconds)
  // The text holds while the rounded-up seconds stay at or above the start of
  // the current step: it changes once fewer than `held` seconds are left.
  const held = Math.floor(seconds / step) * step
  const untilChange = remainingMs - (held - 1) * SECOND
  const untilSoon = remainingMs > ENDS_SOON_MS ? remainingMs - ENDS_SOON_MS : Infinity
  return Math.max(20, Math.min(untilChange, untilSoon, remainingMs, MAX_TICK_MS))
}

// How long to wait before looking again at whether a poll with `remainingMs`
// left has closed: until it closes, but never longer than MAX_TICK_MS. A timer
// does not count the time the machine spends asleep, so one long wait would
// leave an expired poll open, its buttons live, after a resume; each look
// reads the clock again.
export const closeCheckDelay = (remainingMs) => Math.min(remainingMs, MAX_TICK_MS)

// The day part of a past or future moment seen from `localNow`: "today",
// "yesterday", "tomorrow", a weekday within the coming week, else the date.
export function dayPhrase(at, localNow) {
  const day = new Date(at)
  const now = new Date(localNow)
  const startOf = (d) => new Date(d.getFullYear(), d.getMonth(), d.getDate()).getTime()
  const days = Math.round((startOf(day) - startOf(now)) / DAY)
  if (days === 0) return 'today'
  if (days === -1) return 'yesterday'
  if (days === 1) return 'tomorrow'
  if (days > 1 && days < 7) return `on ${day.toLocaleDateString([], { weekday: 'long' })}`
  return `on ${formatLongDate(day)}`
}

// "1 vote", "3 votes": a count and the word for it. Here rather than in
// text.js, which reads this file, so both share it.
export const plural = (n, one, many) => `${n} ${n === 1 ? one : many}`

// A duration as the create dialog says it: "1 hour", "24 hours", "3 days",
// "1 week", "2 weeks", or the closest round unit for anything else.
export function durationWords(ms) {
  const units = (n, unit) => plural(n, unit, `${unit}s`)
  if (ms >= 7 * DAY && ms % (7 * DAY) === 0) return units(ms / (7 * DAY), 'week')
  if (ms > DAY && ms % DAY === 0) return units(ms / DAY, 'day')
  if (ms >= HOUR && ms % HOUR === 0) return units(ms / HOUR, 'hour')
  if (ms >= MINUTE) return units(Math.round(ms / MINUTE), 'minute')
  return units(Math.max(1, Math.round(ms / SECOND)), 'second')
}

// The create dialog's line under the durations: when a poll sent now closes.
// `formatTime` is the chat's clock format.
export function closesAroundText(durationMs, localNow, formatTime) {
  const at = localNow + durationMs
  return `Voting closes ${durationWords(durationMs)} after you send it, around ${formatTime(at)} ${dayPhrase(at, localNow)}.`
}
