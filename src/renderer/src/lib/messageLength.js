// The server's limit on a message's text, and the checks against it.

import { getServerLimits } from './attachments.js'

const SURROGATE_PAIR = /[\uD800-\uDBFF][\uDC00-\uDFFF]/g

// Length in Unicode code points, which is how the server counts a message.
// `string.length` counts an astral emoji as two.
export function codePointLength(text) {
  return text.length - (text.match(SURROGATE_PAIR)?.length ?? 0)
}

// Most characters a message's text may have, or null when the server has not
// said (not connected, or a server that does not advertise it).
export function messageCharLimit() {
  return getServerLimits()?.message_content_chars ?? null
}

// Whether pasting `pasted` into a box holding `wire` would go past `limit`.
// A selection the paste replaces still counts, so this can be a little high.
export function pasteTooLong(wire, pasted, limit) {
  if (limit == null) return false
  return codePointLength(wire.trim()) + codePointLength(pasted) > limit
}

// The error for a message text over `limit`, or null when it fits.
export function messageTooLong(text, limit) {
  if (limit == null) return null
  const length = codePointLength(text)
  if (length <= limit) return null
  const format = (n) => n.toLocaleString('en-US')
  return `Message is ${format(length)} characters; the limit is ${format(limit)}.`
}
