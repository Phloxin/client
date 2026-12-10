// Times and dates for list rows, from reused formatters. Called with an
// options object, Date#toLocaleTimeString and toLocaleString build a new ICU
// formatter every time: 23 µs a call in Electron 45's renderer, against 0.4 µs
// for a reused Intl.DateTimeFormat. A list re-rendered with 500 rows paid
// 11 ms for its times alone. The output is the same string: those methods are
// defined as a DateTimeFormat with the same locales and options, the default
// locale does not change while the app runs, and the formatters are rebuilt
// when the system timezone changes. A move between two zones that have the
// same UTC offset right now is not seen, and keeps the old zone until restart.

let formatters
let builtAtOffset

// The offset of the current moment, not of the date being formatted: rows
// from both sides of a DST switch would otherwise rebuild on every call. The
// switch itself rebuilds once, in the same zone, so the output stays right.
// The check adds about 0.1 µs a call in Node 22.
function current() {
  const offset = new Date().getTimezoneOffset()
  if (offset !== builtAtOffset) {
    formatters = {
      clock: new Intl.DateTimeFormat([], { hour: '2-digit', minute: '2-digit' }),
      shortDateTime: new Intl.DateTimeFormat([], { dateStyle: 'short', timeStyle: 'short' }),
      hourMinute: new Intl.DateTimeFormat([], { hour: 'numeric', minute: '2-digit' }),
      longDate: new Intl.DateTimeFormat([], { month: 'long', day: 'numeric', year: 'numeric' })
    }
    builtAtOffset = offset
  }
  return formatters
}

// Like the toLocale methods: anything `new Date` takes, and "Invalid Date"
// where they would give it (format() itself throws on an invalid date).
function formatWith(name, value) {
  const date = new Date(value)
  return Number.isNaN(date.getTime()) ? 'Invalid Date' : current()[name].format(date)
}

// "09:41": toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' }).
export const formatClock = (value) => formatWith('clock', value)

// "12/10/26, 9:41 AM": toLocaleString([], { dateStyle: 'short', timeStyle: 'short' }).
export const formatShortDateTime = (value) => formatWith('shortDateTime', value)

// "9:41 AM": toLocaleTimeString([], { hour: 'numeric', minute: '2-digit' }).
export const formatHourMinute = (value) => formatWith('hourMinute', value)

// "December 10, 2026": toLocaleDateString([], { month: 'long', day: 'numeric', year: 'numeric' }).
export const formatLongDate = (value) => formatWith('longDate', value)
