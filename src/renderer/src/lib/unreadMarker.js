// Where each chat's "new messages" divider sits: `{ [channelId]: { afterId } }`,
// the read cursor the channel had when you started reading it. The automatic
// read acknowledgement moves the cursor as soon as a chat is read, so the
// marker keeps the old one: the divider stays put while you read and while new
// messages arrive, and moves only when you come back to the chat or the window.

import { isChannelUnread } from './channelCursor.js'

// The markers after one pass of the read acknowledgement, computed before it
// acks anything (`readStates` still holds the cursors from before).
//  - visible: chats on screen; a chat that left the screen loses its marker.
//  - reading: chats on screen while the window has focus.
//  - wasReading: `reading` on the previous pass. A chat that starts being read
//    gets a marker at its cursor when it has something unread, else none; one
//    that was already being read keeps what it has.
//  - readStates: { [channelId]: acknowledged id or null }.
//  - lastMessageIds: { [channelId]: newest message id or null }.
// A channel never read (null cursor) gets no marker. Returns `markers` itself
// when nothing changed.
export function nextMarkers(markers, { visible, reading, wasReading, readStates, lastMessageIds }) {
  let next = markers
  const edit = () => {
    if (next === markers) next = { ...markers }
    return next
  }
  for (const id of Object.keys(markers)) {
    if (!visible.has(id)) delete edit()[id]
  }
  for (const id of reading) {
    if (wasReading.has(id)) continue
    const cursor = readStates[id] ?? null
    if (cursor != null && isChannelUnread(lastMessageIds[id] ?? null, cursor)) {
      if (next[id]?.afterId !== cursor) edit()[id] = { afterId: cursor }
    } else if (id in next) {
      delete edit()[id]
    }
  }
  return next
}

// The markers without `channelId`'s: you sent a message there, or put it away.
export function withoutMarker(markers, channelId) {
  if (!(channelId in markers)) return markers
  const next = { ...markers }
  delete next[channelId]
  return next
}
