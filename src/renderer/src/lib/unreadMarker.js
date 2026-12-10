// Where each chat's "new messages" divider sits: `{ [channelId]: { afterId,
// seen } }`, the read cursor the channel had when you started reading it, and
// whether its divider has been in view (then the unread bar never comes back
// for it, even in a panel mounted later). A chat is acknowledged as read only
// once caught up, so the marker keeps the cursor from before: the divider stays
// put while you read and while new messages arrive, and moves only when you
// come back to the chat or the window.

import { isChannelUnread } from './channelCursor.js'

// The markers after one pass of the read acknowledgement, computed before it
// acks anything (`readStates` still holds the cursors from before).
//  - visible: chats on screen; a chat that left the screen loses its marker.
//  - reading: chats on screen while the window has focus.
//  - wasReading: `reading` on the previous pass. A chat that starts being read
//    gets a marker at its cursor when it has something unread and no marker
//    yet; one that was already being read keeps what it has.
//  - wasCaughtUp: the chats caught up on the last pass while the window had
//    focus. One of them that starts being read again (the window regained
//    focus) has its marker replaced from the cursor, or removed when nothing
//    is unread: what it showed had been read. Any other keeps its marker.
//    A chat on screen that is not being read gets a marker at its cursor as
//    soon as it has something unread.
//  - readStates: { [channelId]: acknowledged id or null }.
//  - lastMessageIds: { [channelId]: newest message id or null }.
// A channel never read (null cursor) gets no marker. Returns `markers` itself
// when nothing changed.
export function nextMarkers(
  markers,
  { visible, reading, wasReading, wasCaughtUp = new Set(), readStates, lastMessageIds }
) {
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
    const unread = cursor != null && isChannelUnread(lastMessageIds[id] ?? null, cursor)
    if (!wasCaughtUp.has(id)) {
      if (unread && !(id in next)) edit()[id] = { afterId: cursor }
    } else if (unread) {
      if (next[id]?.afterId !== cursor) edit()[id] = { afterId: cursor }
    } else if (id in next) {
      delete edit()[id]
    }
  }
  // A chat on screen that nobody is reading (the window is in the background)
  // shows where the unread part starts as soon as something comes in, so the
  // divider is there to be seen on another monitor without focusing the window.
  for (const id of visible) {
    if (reading.has(id) || id in next) continue
    const cursor = readStates[id] ?? null
    if (cursor != null && isChannelUnread(lastMessageIds[id] ?? null, cursor)) {
      edit()[id] = { afterId: cursor }
    }
  }
  return next
}

// The chats caught up, which are the ones acknowledged as read: being read
// (`reading`), at the bottom of a window that reaches the present (`atBottom`,
// as their panels report it), and with no divider still to be seen.
export function caughtUpChats({ reading, atBottom, markers }) {
  const caughtUp = new Set()
  for (const id of reading) {
    const marker = markers[id]
    if (atBottom.has(id) && (!marker || marker.seen)) caughtUp.add(id)
  }
  return caughtUp
}

// The chats whose acknowledgement is held: being read and at the bottom of the
// present, with the bar still up for a divider not seen yet. Seeing the
// divider or "Mark as read" sends it; so does leaving the chat from there,
// since its newest messages were in view. Leaving the bottom first drops it.
export function heldChats({ reading, atBottom, markers }) {
  const held = new Set()
  for (const id of reading) {
    const marker = markers[id]
    if (atBottom.has(id) && marker && !marker.seen) held.add(id)
  }
  return held
}

// The markers with `channelId`'s divider seen, if its marker is still the one
// after `afterId`.
export function withMarkerSeen(markers, channelId, afterId) {
  const marker = markers[channelId]
  if (!marker || marker.seen || marker.afterId !== afterId) return markers
  return { ...markers, [channelId]: { ...marker, seen: true } }
}

// The markers without `channelId`'s: you sent a message there, or put it away.
export function withoutMarker(markers, channelId) {
  if (!(channelId in markers)) return markers
  const next = { ...markers }
  delete next[channelId]
  return next
}

// Which chat panels sit at the bottom of a window that reaches the present:
// `{ [panelId]: channelId }`, with `panelId`'s entry set or dropped.
export function withPanelAtBottom(panels, panelId, channelId, atBottom) {
  if (atBottom ? panels[panelId] === channelId : !(panelId in panels)) return panels
  const next = { ...panels }
  if (atBottom) next[panelId] = channelId
  else delete next[panelId]
  return next
}
