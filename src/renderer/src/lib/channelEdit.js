// Text and checks for editing and deleting a channel. Pure: the views pass in
// the channel, the roster and the server's limits.

const peopleAre = (n) => (n === 1 ? '1 person is' : `${n} people are`)

// What the delete confirmation says about `channel`. `presence` is null when
// nobody is in the channel; otherwise it names who will be dropped from voice.
export function channelDeleteText(channel, clients, selfId) {
  const inChannel = clients.filter((c) => c.channel_id === channel.id)
  const self = selfId != null && inChannel.some((c) => c.id === selfId)
  const others = inChannel.length - (self ? 1 : 0)
  const tail = 'in this channel and will be disconnected from voice.'
  let presence = null
  if (self && others === 0) presence = `You are ${tail}`
  else if (self && others === 1) presence = `You and 1 other person are ${tail}`
  else if (self) presence = `You and ${others} others are ${tail}`
  else if (others > 0) presence = `${peopleAre(others)} ${tail}`
  return {
    title: `Delete “${channel.name}”?`,
    body: 'All of its messages and files are deleted for everyone. This cannot be undone.',
    presence
  }
}

// What the server allows when it does not say.
export const DEFAULT_CHANNEL_NAME_CHARS = 100

// The server counts Unicode code points; `string.length` counts an astral
// emoji as two.
const codePoints = (text) => [...text].length

// A typed channel name, checked on save against the live `current` name and
// the server's `limit`: { error }, { unchanged: true } or { value } (trimmed,
// which is what is sent).
export function checkChannelName(text, current, limit) {
  const max = limit ?? DEFAULT_CHANNEL_NAME_CHARS
  const value = text.trim()
  if (!value) return { error: 'Channel name is required.' }
  if (codePoints(value) > max) {
    return { error: `Channel name is too long (max ${max} characters).` }
  }
  if (value === current) return { unchanged: true }
  return { value }
}

// The name editor's length counter: null until the trimmed name is within 20
// of the limit, `over` once it is past it.
export function channelNameCounter(text, limit) {
  const max = limit ?? DEFAULT_CHANNEL_NAME_CHARS
  const length = codePoints(text.trim())
  if (length < max - 20) return null
  return { text: `${length} / ${max}`, over: length > max }
}

// The most the user limit editor accepts; the server takes any 32-bit number.
export const MAX_USER_LIMIT = 999

// A typed user limit as a number: { error } or { value }.
function parseUserLimit(text) {
  const trimmed = text.trim()
  if (!trimmed) return { error: 'Enter a number. 0 means unlimited.' }
  if (!/^\d+$/.test(trimmed)) {
    return { error: 'The user limit must be a whole number, 0 or more.' }
  }
  const value = Number(trimmed)
  if (value > MAX_USER_LIMIT) {
    return { error: `The user limit can be at most ${MAX_USER_LIMIT}.` }
  }
  return { value }
}

// A typed user limit, checked on save against the `current` one (missing is
// 0, unlimited): { error }, { unchanged: true } or { value }.
export function checkUserLimit(text, current) {
  const parsed = parseUserLimit(text)
  if (parsed.error) return parsed
  if (parsed.value === (current ?? 0)) return { unchanged: true }
  return parsed
}

// The note while the typed limit is below how many are in the channel: the
// server removes nobody, it only stops further joins. Null otherwise.
export function userLimitNote(text, memberCount) {
  const { value } = parseUserLimit(text)
  if (!value || value >= memberCount) return null
  return `${peopleAre(memberCount)} in the channel now. Nobody is removed; no one else can join until it is below the limit.`
}
