// Packaged-build renderer diagnostics. Existing warning/error calls are kept in
// the DevTools console and forwarded to main for redacted, rotated file logging.
// console.log/debug are intentionally untouched so recurring media health and
// stats messages remain development-only.
import { createRedactor } from '../../../shared/redact'

const MAX_MESSAGE_LENGTH = 32 * 1024
const { redactString, redactValue } = createRedactor(MAX_MESSAGE_LENGTH)

function format(values) {
  return values
    .map((value) => {
      if (typeof value === 'string') return redactString(value)
      try {
        return JSON.stringify(redactValue(value))
      } catch {
        return redactString(String(value))
      }
    })
    .join(' ')
    .slice(0, MAX_MESSAGE_LENGTH)
}

function forward(level, values) {
  try {
    window.api?.diagnostics?.log(level, format(values))
  } catch {
    // Diagnostics must never become a new application failure.
  }
}

const originalWarn = console.warn.bind(console)
const originalError = console.error.bind(console)

console.warn = (...values) => {
  originalWarn(...values)
  forward('warn', values)
}

console.error = (...values) => {
  originalError(...values)
  forward('error', values)
}

window.addEventListener('error', (event) => {
  forward('error', [
    '[Renderer] Unhandled error',
    event.error || {
      message: event.message,
      filename: event.filename,
      line: event.lineno,
      column: event.colno
    }
  ])
})

window.addEventListener('unhandledrejection', (event) => {
  forward('error', ['[Renderer] Unhandled promise rejection', event.reason])
})
