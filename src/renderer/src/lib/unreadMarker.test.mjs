import assert from 'node:assert/strict'
import test from 'node:test'

import { isChannelUnread } from './channelCursor.js'
import {
  caughtUpChats,
  heldChats,
  nextMarkers,
  withMarkerSeen,
  withoutMarker,
  withPanelAtBottom
} from './unreadMarker.js'

// One pass for chat 'a' (plus whatever `extra` overrides): on screen and
// focused unless said otherwise, read up to '100', newest message '105'.
function pass(markers, extra = {}) {
  const {
    visible = ['a'],
    focused = true,
    wasReading = [],
    wasCaughtUp = [],
    readStates = { a: '100' },
    lastMessageIds = { a: '105' }
  } = extra
  return nextMarkers(markers, {
    visible: new Set(visible),
    reading: new Set(focused ? visible : []),
    wasReading: new Set(wasReading),
    wasCaughtUp: new Set(wasCaughtUp),
    readStates,
    lastMessageIds
  })
}

// Main's read pass in miniature, over one or more chats: what is on screen,
// window focus, where each panel's list is, the markers, the cursors and the
// acknowledgements sent. Every event runs a pass, as Main's effect re-runs on
// each of these changes.
function session({ readStates = {}, lastMessageIds = {} } = {}) {
  const s = {
    visible: new Set(),
    focused: true,
    panels: {},
    markers: {},
    readStates: { ...readStates },
    lastMessageIds: { ...lastMessageIds },
    reading: new Set(),
    caughtUp: new Set(),
    held: new Set(),
    connected: true,
    acks: []
  }
  const run = () => {
    const reading = new Set(s.focused ? s.visible : [])
    const args = {
      visible: s.visible,
      reading,
      wasReading: s.reading,
      wasCaughtUp: s.caughtUp,
      readStates: s.readStates,
      lastMessageIds: s.lastMessageIds
    }
    s.reading = reading
    s.markers = nextMarkers(s.markers, args)
    const place = { reading, atBottom: new Set(Object.values(s.panels)), markers: s.markers }
    const caughtUp = caughtUpChats(place)
    if (s.focused) s.caughtUp = caughtUp
    const released = [...s.held].filter((id) => !s.visible.has(id))
    s.held = heldChats(place)
    if (!s.connected) return
    for (const id of s.focused ? [...caughtUp, ...released] : released) {
      const latest = s.lastMessageIds[id] ?? null
      if (latest !== (s.readStates[id] ?? null)) {
        s.readStates[id] = latest
        s.acks.push([id, latest])
      }
    }
  }
  const act = (change) => {
    change()
    run()
    return api
  }
  const api = {
    open: (id) => act(() => s.visible.add(id)),
    close: (id) =>
      act(() => {
        s.visible.delete(id)
        s.panels = withPanelAtBottom(s.panels, id, id, false)
      }),
    blur: () => act(() => (s.focused = false)),
    focus: () => act(() => (s.focused = true)),
    // The panel (one per chat here) reports its list at, or away from, the
    // bottom of a window that reaches the present.
    bottom: (id, atBottom = true) =>
      act(() => (s.panels = withPanelAtBottom(s.panels, id, id, atBottom))),
    // The panel reports the divider of the marker it shows as seen.
    seen: (id) => act(() => (s.markers = withMarkerSeen(s.markers, id, s.markers[id]?.afterId))),
    markRead: (id) => act(() => (s.markers = withoutMarker(s.markers, id))),
    // The connection drops (Main clears markers and its pass bookkeeping) and
    // comes back.
    disconnect: () =>
      act(() => {
        s.connected = false
        s.markers = {}
        s.reading = new Set()
        s.caughtUp = new Set()
        s.held = new Set()
      }),
    reconnect: () => act(() => (s.connected = true)),
    arrive: (id, messageId) => act(() => (s.lastMessageIds[id] = messageId)),
    marker: (id) => s.markers[id] ?? null,
    unread: (id) => isChannelUnread(s.lastMessageIds[id] ?? null, s.readStates[id] ?? null),
    acks: () => s.acks
  }
  return api
}

test('opening an unread chat marks where the unread part starts: the old cursor', () => {
  assert.deepEqual(pass({}), { a: { afterId: '100' } })
})

test('opening a chat with nothing unread leaves it without a marker', () => {
  assert.deepEqual(pass({}, { readStates: { a: '105' } }), {})
})

test('staying in the chat while messages arrive and are acked keeps the marker', () => {
  const opened = pass({})
  // The ack moved the cursor to 105, then 106 and 107 arrived and were acked.
  const later = pass(opened, {
    wasReading: ['a'],
    readStates: { a: '107' },
    lastMessageIds: { a: '107' }
  })
  assert.equal(later, opened)
  // An ack from another session moves the cursor past the marker: still kept.
  const acked = pass(opened, { wasReading: ['a'], readStates: { a: '120' } })
  assert.equal(acked, opened)
})

test('losing window focus keeps the marker', () => {
  const opened = pass({})
  const blurred = pass(opened, { focused: false, wasReading: ['a'], readStates: { a: '105' } })
  assert.equal(blurred, opened)
})

test('regaining focus after being caught up, with new messages, moves the marker to the cursor', () => {
  const opened = pass({})
  // Read up to 105 before the window lost focus; 106..109 came in meanwhile.
  const back = pass(opened, {
    wasCaughtUp: ['a'],
    readStates: { a: '105' },
    lastMessageIds: { a: '109' }
  })
  assert.deepEqual(back, { a: { afterId: '105' } })
})

test('regaining focus after being caught up, with nothing new, removes the marker', () => {
  const opened = pass({})
  const back = pass(opened, {
    wasCaughtUp: ['a'],
    readStates: { a: '105' },
    lastMessageIds: { a: '105' }
  })
  assert.deepEqual(back, {})
})

test('regaining focus without having been caught up keeps the marker, whatever came in', () => {
  const opened = pass({})
  assert.equal(pass(opened, { lastMessageIds: { a: '109' } }), opened)
  // Another session acked everything meanwhile: still kept.
  assert.equal(pass(opened, { readStates: { a: '109' }, lastMessageIds: { a: '109' } }), opened)
  // A seen divider stays seen.
  const seen = { a: { afterId: '100', seen: true } }
  assert.equal(pass(seen, { lastMessageIds: { a: '109' } }), seen)
})

test('regaining focus without having been caught up and without a marker marks the cursor if unread', () => {
  assert.deepEqual(pass({}, { lastMessageIds: { a: '109' } }), { a: { afterId: '100' } })
  assert.deepEqual(pass({}, { readStates: { a: '109' }, lastMessageIds: { a: '109' } }), {})
})

test('a message arriving while the window is in the background marks the cursor at once', () => {
  const caughtUp = pass({}, { focused: false, lastMessageIds: { a: '100' } })
  assert.deepEqual(caughtUp, {})
  const arrived = pass(caughtUp, { focused: false })
  assert.deepEqual(arrived, { a: { afterId: '100' } })
  // Coming back to the window keeps that divider where it is.
  const seen = withMarkerSeen(arrived, 'a', '100')
  assert.equal(pass(seen, { wasCaughtUp: ['a'] }), seen)
})

test('a chat that leaves the screen loses its marker, focused or not', () => {
  const opened = pass({})
  assert.deepEqual(pass(opened, { visible: [], wasReading: ['a'] }), {})
  assert.deepEqual(pass(opened, { visible: [], focused: false }), {})
})

test('other chats keep their markers', () => {
  const markers = { b: { afterId: '7' } }
  const next = pass(markers, { visible: ['a', 'b'], wasReading: ['b'] })
  assert.deepEqual(next, { a: { afterId: '100' }, b: { afterId: '7' } })
})

test('a channel never read gets no marker', () => {
  assert.deepEqual(pass({}, { readStates: { a: null } }), {})
  assert.deepEqual(pass({}, { readStates: {} }), {})
})

test('an empty channel is not unread', () => {
  assert.deepEqual(pass({}, { lastMessageIds: { a: null } }), {})
})

test('the markers passed in are never changed', () => {
  const markers = Object.freeze({ a: Object.freeze({ afterId: '90' }), z: { afterId: '1' } })
  const next = pass(markers, { visible: ['a'], wasCaughtUp: ['a'] })
  assert.deepEqual(next, { a: { afterId: '100' } })
  assert.deepEqual(markers, { a: { afterId: '90' }, z: { afterId: '1' } })
})

test('nothing to change returns the same object', () => {
  const markers = { a: { afterId: '100' } }
  assert.equal(pass(markers, { wasReading: ['a'] }), markers)
  assert.equal(pass(markers), markers)
})

test('withoutMarker drops one chat and leaves an absent one alone', () => {
  const markers = { a: { afterId: '1' }, b: { afterId: '2' } }
  assert.deepEqual(withoutMarker(markers, 'a'), { b: { afterId: '2' } })
  assert.deepEqual(markers, { a: { afterId: '1' }, b: { afterId: '2' } })
  assert.equal(withoutMarker(markers, 'c'), markers)
})

test('withMarkerSeen marks the marker it was measured for and no other', () => {
  const markers = { a: { afterId: '100' } }
  const seen = withMarkerSeen(markers, 'a', '100')
  assert.deepEqual(seen, { a: { afterId: '100', seen: true } })
  assert.deepEqual(markers, { a: { afterId: '100' } })
  assert.equal(withMarkerSeen(seen, 'a', '100'), seen)
  // A report for a marker since replaced, or for a chat without one.
  assert.equal(withMarkerSeen(markers, 'a', '90'), markers)
  assert.equal(withMarkerSeen(markers, 'b', '100'), markers)
})

test('withPanelAtBottom changes only on a change, and a panel can move to another chat', () => {
  const none = {}
  const one = withPanelAtBottom(none, 'tab1', 'a', true)
  assert.deepEqual(one, { tab1: 'a' })
  assert.equal(withPanelAtBottom(one, 'tab1', 'a', true), one)
  assert.equal(withPanelAtBottom(none, 'tab1', 'a', false), none)
  assert.deepEqual(withPanelAtBottom(one, 'tab1', 'b', true), { tab1: 'b' })
  assert.deepEqual(withPanelAtBottom(one, 'tab1', 'a', false), {})
  assert.deepEqual(one, { tab1: 'a' })
})

test('caughtUpChats needs focus, the bottom of the present and no divider left to see', () => {
  const reading = new Set(['a', 'b', 'c', 'd'])
  const atBottom = new Set(['a', 'b', 'c'])
  const markers = {
    b: { afterId: '1' },
    c: { afterId: '2', seen: true },
    d: { afterId: '3', seen: true }
  }
  assert.deepEqual([...caughtUpChats({ reading, atBottom, markers })], ['a', 'c'])
  assert.deepEqual([...caughtUpChats({ reading: new Set(), atBottom, markers })], [])
})

test('an unread chat opened with the divider above the fold is acked once the divider is seen and the bottom reached', () => {
  const s = session({ readStates: { a: '100' }, lastMessageIds: { a: '150' } })
  s.open('a')
  assert.deepEqual(s.marker('a'), { afterId: '100' })
  assert.deepEqual(s.acks(), [], 'the panel has not reported yet')
  s.bottom('a')
  assert.deepEqual(s.acks(), [], 'at the bottom with the bar still up')
  s.bottom('a', false).seen('a')
  assert.deepEqual(s.acks(), [], 'the divider seen while scrolled up')
  s.bottom('a')
  assert.deepEqual(s.acks(), [['a', '150']])
  assert.equal(s.unread('a'), false)
  // The divider stays where it was while reading on.
  assert.deepEqual(s.marker('a'), { afterId: '100', seen: true })
})

test('a divider in view at open is seen at once and the chat acked', () => {
  const s = session({ readStates: { a: '100' }, lastMessageIds: { a: '103' } })
  s.open('a').bottom('a').seen('a')
  assert.deepEqual(s.acks(), [['a', '103']])
})

test('a message arriving while scrolled up stays unread until the bottom is reached', () => {
  const s = session({ readStates: { a: '100' }, lastMessageIds: { a: '100' } })
  s.open('a').bottom('a')
  assert.equal(s.marker('a'), null)
  s.arrive('a', '101')
  assert.deepEqual(s.acks(), [['a', '101']], 'at the bottom: acked as it arrives')
  s.bottom('a', false).arrive('a', '102').arrive('a', '103')
  assert.equal(s.unread('a'), true)
  assert.deepEqual(s.acks(), [['a', '101']])
  s.bottom('a')
  assert.deepEqual(s.acks(), [
    ['a', '101'],
    ['a', '103']
  ])
})

test('nothing is acked while the window has no focus, even at the bottom', () => {
  const s = session({ readStates: { a: '100' }, lastMessageIds: { a: '100' } })
  s.open('a').bottom('a').blur().arrive('a', '101')
  assert.deepEqual(s.acks(), [])
  s.focus()
  // Caught up when the window lost focus: the new message gets a divider,
  // which has to be seen before the ack.
  assert.deepEqual(s.marker('a'), { afterId: '100' })
  assert.deepEqual(s.acks(), [])
  s.seen('a')
  assert.deepEqual(s.acks(), [['a', '101']])
})

test('coming back to the window after being caught up with nothing new removes the divider', () => {
  const s = session({ readStates: { a: '100' }, lastMessageIds: { a: '103' } })
  s.open('a').bottom('a').seen('a')
  s.blur().focus()
  assert.equal(s.marker('a'), null)
})

test('coming back to the window while scrolled up keeps the divider, new messages or not', () => {
  const s = session({ readStates: { a: '100' }, lastMessageIds: { a: '150' } })
  s.open('a').bottom('a').seen('a').bottom('a', false)
  s.blur().focus()
  assert.deepEqual(s.marker('a'), { afterId: '100', seen: true })
  s.blur().arrive('a', '160').focus()
  assert.deepEqual(s.marker('a'), { afterId: '100', seen: true })
  assert.deepEqual(s.acks(), [['a', '150']])
  s.bottom('a')
  assert.deepEqual(s.acks(), [
    ['a', '150'],
    ['a', '160']
  ])
})

test('coming back to the window before the divider was seen keeps it unseen', () => {
  const s = session({ readStates: { a: '100' }, lastMessageIds: { a: '150' } })
  s.open('a').bottom('a').blur().arrive('a', '151').focus()
  assert.deepEqual(s.marker('a'), { afterId: '100' })
  assert.deepEqual(s.acks(), [])
})

test('Mark as read at the bottom acks at once; in a detached window, once back at the bottom', () => {
  const atBottom = session({ readStates: { a: '100' }, lastMessageIds: { a: '150' } })
  atBottom.open('a').bottom('a').markRead('a')
  assert.equal(atBottom.marker('a'), null)
  assert.deepEqual(atBottom.acks(), [['a', '150']])

  const detached = session({ readStates: { a: '100' }, lastMessageIds: { a: '150' } })
  // The bar's jump left the window short of the present: its panel is not at
  // the bottom of the present.
  detached.open('a').markRead('a')
  assert.equal(detached.marker('a'), null)
  assert.deepEqual(detached.acks(), [])
  detached.bottom('a')
  assert.deepEqual(detached.acks(), [['a', '150']])
})

test('after Mark as read while scrolled up, coming back to the window marks the cursor again', () => {
  const s = session({ readStates: { a: '100' }, lastMessageIds: { a: '150' } })
  s.open('a').markRead('a').blur().focus()
  assert.deepEqual(s.marker('a'), { afterId: '100' })
})

test('a chat left unread shows its divider at the old cursor when opened again', () => {
  const s = session({ readStates: { a: '100' }, lastMessageIds: { a: '150' } })
  s.open('a').bottom('a', false).seen('a')
  s.close('a')
  assert.equal(s.marker('a'), null)
  assert.deepEqual(s.acks(), [])
  s.arrive('a', '170').open('a')
  assert.deepEqual(s.marker('a'), { afterId: '100' })
})

test('a channel never read gets no divider and is acked at the bottom', () => {
  const s = session({ readStates: {}, lastMessageIds: { a: '150' } })
  s.open('a')
  assert.equal(s.marker('a'), null)
  assert.deepEqual(s.acks(), [])
  s.bottom('a')
  assert.deepEqual(s.acks(), [['a', '150']])
})

test('each chat is judged on its own', () => {
  const s = session({ readStates: { a: '100', b: '200' }, lastMessageIds: { a: '100', b: '200' } })
  s.open('a').open('b').bottom('a')
  s.arrive('a', '101').arrive('b', '201')
  assert.deepEqual(s.acks(), [['a', '101']])
  assert.equal(s.unread('b'), true)
})

test('heldChats: at the bottom with the bar still up for a divider not seen', () => {
  const reading = new Set(['a', 'b', 'c', 'd'])
  const atBottom = new Set(['a', 'b', 'c'])
  const markers = { a: { afterId: '1' }, b: { afterId: '2', seen: true }, d: { afterId: '3' } }
  assert.deepEqual([...heldChats({ reading, atBottom, markers })], ['a'])
  assert.deepEqual([...heldChats({ reading: new Set(), atBottom, markers })], [])
})

// An unread chat opened at its newest messages, with the divider above the
// view: its acknowledgement is held.
const heldAtBottom = () =>
  session({ readStates: { a: '100' }, lastMessageIds: { a: '150' } })
    .open('a')
    .bottom('a')

test('a held acknowledgement is sent when the divider is seen at the bottom', () => {
  const s = heldAtBottom()
  assert.deepEqual(s.acks(), [])
  s.seen('a')
  assert.deepEqual(s.acks(), [['a', '150']])
})

test('a held acknowledgement is sent on Mark as read', () => {
  const s = heldAtBottom().markRead('a')
  assert.deepEqual(s.acks(), [['a', '150']])
})

test('a held acknowledgement is sent when the chat leaves the screen from the bottom', () => {
  const s = heldAtBottom()
  s.arrive('a', '151').close('a')
  assert.deepEqual(s.acks(), [['a', '151']])
  assert.equal(s.unread('a'), false)
})

test('leaving the bottom drops a held acknowledgement: leaving the chat then keeps it unread', () => {
  const scrolled = heldAtBottom()
  scrolled.bottom('a', false).close('a')
  assert.deepEqual(scrolled.acks(), [])
  assert.equal(scrolled.unread('a'), true)
  // The bar's jump: the list leaves the bottom and the divider is seen there.
  const jumped = heldAtBottom()
  jumped.bottom('a', false).seen('a').close('a')
  assert.deepEqual(jumped.acks(), [])
  assert.equal(jumped.unread('a'), true)
})

test('coming back to the bottom holds the acknowledgement again, and leaving from there sends it', () => {
  const s = heldAtBottom()
  s.bottom('a', false).bottom('a')
  assert.deepEqual(s.acks(), [])
  s.close('a')
  assert.deepEqual(s.acks(), [['a', '150']])
})

test('losing window focus while held sends nothing; regaining it holds again', () => {
  const s = heldAtBottom()
  s.blur()
  assert.deepEqual(s.acks(), [])
  // Leaving the chat while the window has no focus: nothing either.
  const away = heldAtBottom().blur().close('a')
  assert.deepEqual(away.acks(), [])
  assert.equal(away.unread('a'), true)
  // Back with focus, the divider is kept unseen and the hold resumes.
  s.focus()
  assert.deepEqual(s.marker('a'), { afterId: '100' })
  assert.deepEqual(s.acks(), [])
  s.close('a')
  assert.deepEqual(s.acks(), [['a', '150']])
})

test('a disconnect while held sends nothing', () => {
  const s = heldAtBottom().disconnect().close('a').reconnect()
  assert.deepEqual(s.acks(), [])
  assert.equal(s.unread('a'), true)
})
