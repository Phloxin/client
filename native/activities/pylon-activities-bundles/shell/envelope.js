// How the page posts to the native side. `from` is set here and says who speaks: 'shell' for the
// page itself, 'bundle' for what a bundle posted, which the native side checks before it believes
// any of it.

// JSON.stringify escapes half of a surrogate pair and nothing else of that range, and an escape has
// an even number of backslashes before it. The native side's JSON has no form for half a character.
const HALF_CHARACTER = /(?<!\\)(?:\\\\)*\\ud[89a-f][0-9a-f]{2}/

// Hands the message over, unless it has no JSON form or takes more than `most` bytes, the JSON and
// `bytes` together. Returns null, or why it did not: 'invalid' or 'too_large'.
export function postToHost(host, from, message, bytes, most = Infinity) {
  let json
  try {
    json = JSON.stringify({ from, message })
  } catch (err) {
    console.warn('[Shell] Dropped a message that is not a JSON value', err)
    return 'invalid'
  }
  const size = (bytes?.length ?? 0) + (most < Infinity ? new TextEncoder().encode(json).length : 0)
  if (size > most) {
    console.warn(`[Shell] Dropped a message of ${size} bytes, over the ${most} taken`)
    return 'too_large'
  }
  if (HALF_CHARACTER.test(json)) {
    console.warn('[Shell] Dropped a message with half a character in its text')
    return 'invalid'
  }
  host.post(json, bytes)
  return null
}
