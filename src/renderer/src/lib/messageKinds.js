// Every message `kind` this client knows how to draw. A server newer than the
// client can write kinds it has never heard of (activity cards reached 0.1.5
// clients this way, as empty lines); those draw as a placeholder instead. Pure.

import { CALL_MESSAGE_KINDS } from './callMessages.js'
import { ACTIVITY_MESSAGE_KINDS } from './activities/cards.js'
import { POLL_MESSAGE_KIND, isPollMessage } from './polls/model.js'

export const KNOWN_MESSAGE_KINDS = new Set([
  'default',
  'poke',
  ...CALL_MESSAGE_KINDS,
  ...ACTIVITY_MESSAGE_KINDS,
  POLL_MESSAGE_KIND
])

// A missing kind is a plain message (messageFromApi defaults it to 'default').
// An interactable is known only as a poll: one of another type is as unknown
// as a new kind (a feed row already carries a kind of its own for it).
export function isUnknownMessage(entry) {
  if (entry?.kind == null) return false
  if (entry.kind === POLL_MESSAGE_KIND) return !isPollMessage(entry)
  return !KNOWN_MESSAGE_KINDS.has(entry.kind)
}

export const UNKNOWN_MESSAGE_TEXT = 'Unable to display this message type'
