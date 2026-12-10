// A channel's newest message id (`last_message_id`), which unread state is
// derived from. Channel events are batched for 150 ms before they reach the
// channel list and message events are not, so a message event has to reach a
// channel wherever it currently is: in the list, in the batch, or both.

// Whether id `b` is newer than id `a`. Ids are decimal strings that only grow,
// so a longer one is newer.
export function isNewerId(b, a) {
  const x = String(a)
  const y = String(b)
  return y.length > x.length || (y.length === x.length && y > x)
}

// The newer of two message ids. Either may be null (no messages).
export function newerMessageId(a, b) {
  if (a == null) return b ?? null
  if (b == null) return a
  return isNewerId(b, a) ? b : a
}

// Whether a channel holds a message newer than the one we last acknowledged.
export function isChannelUnread(lastMessageId, ackedId) {
  if (lastMessageId == null) return false
  if (ackedId == null) return true
  return isNewerId(lastMessageId, ackedId)
}

// MessageCreated: a new message can only move the newest id forward, whatever
// order two sends arrive in.
export const createdFold = (messageId) => (current) => newerMessageId(current, messageId)

// MessageDeleted: the event carries the channel's newest id as the server
// holds it, which may be older or null.
export const deletedFold = (lastMessageId) => () => lastMessageId ?? null

// Apply `fold` to one channel's newest id, in the channel list.
export function foldChannels(channels, channelId, fold) {
  return channels.map((c) =>
    c.id === channelId ? { ...c, last_message_id: fold(c.last_message_id ?? null) } : c
  )
}

// Apply `fold` to a channel still waiting in the batch (a Map of id -> channel
// object). Without this the flush would put an older id back over a newer one,
// or add a new channel without the message that came right behind it.
export function foldPending(pending, channelId, fold) {
  const queued = pending.get(channelId)
  if (queued) {
    pending.set(channelId, { ...queued, last_message_id: fold(queued.last_message_id ?? null) })
  }
}

// Merge a batch of channel objects into the list: known channels are updated
// in place, new ones go on the end.
export function mergeChannelUpserts(channels, pending) {
  const merged = channels.map((ch) => (pending.has(ch.id) ? { ...ch, ...pending.get(ch.id) } : ch))
  const existing = new Set(channels.map((ch) => ch.id))
  const added = [...pending.values()].filter((ch) => !existing.has(ch.id))
  return added.length ? [...merged, ...added] : merged
}
