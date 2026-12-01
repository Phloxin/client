import { EVERYONE_ID } from './wire.js'

// `@` at the start of the text or after whitespace, then everything up to the
// next whitespace, so a name with a hyphen or a dot can be narrowed all the
// way. Punctuation after a name ends the popup anyway: nothing matches it.
const QUERY = /(?:^|\s)@([^\s@]*)$/u

// The mention query ending at the caret, in the shape Suggestion expects, or
// null. Suggestion calls it through its `findSuggestionMatch` option; only
// `$position` is read. A mention node counts as a character that is not
// whitespace, so a query cannot start directly after one.
export function findMentionMatch({ $position }) {
  const { parent } = $position
  // The stock Mention `allow` check, kept here so a box cannot drop it.
  if (!parent.type.contentMatch.matchType(parent.type.schema.nodes.mention)) return null
  const before = $position.nodeBefore
  if (!before?.isText) return null
  const m = QUERY.exec(before.text)
  if (!m) return null
  // A match at the start of a text node that does not start the line sits
  // right after an inline node.
  const atLineStart = $position.pos - before.text.length === $position.start()
  if (m.index === 0 && m[0][0] === '@' && !atLineStart) return null
  const query = m[1]
  return {
    range: { from: $position.pos - query.length - 1, to: $position.pos },
    query,
    text: `@${query}`
  }
}

// Suggestion options shared by both boxes.
export const MENTION_SUGGESTION = { char: '@', findSuggestionMatch: findMentionMatch }

export const MAX_MENTION_MATCHES = 8

// @everyone is not a roster entry; it is offered first, as today.
export const EVERYONE_MATCH = Object.freeze({ id: EVERYONE_ID, name: 'everyone', everyone: true })

// The popup's list for a query: case-insensitive substring of the name, in
// roster order. Names are compared as strings, never compiled into a pattern.
export function mentionMatches(query, roster) {
  const q = query.toLowerCase()
  return [
    ...(EVERYONE_MATCH.name.includes(q) ? [EVERYONE_MATCH] : []),
    ...(roster || []).filter((c) => c.name?.toLowerCase().includes(q))
  ].slice(0, MAX_MENTION_MATCHES)
}

// The name a mention node shows. The id is the truth; a user missing from the
// roster keeps the id and reads as "unknown", as in sent messages.
export function mentionName(id, resolveName) {
  if (id === EVERYONE_ID) return EVERYONE_MATCH.name
  return resolveName(id) || 'unknown'
}
