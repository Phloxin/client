import assert from 'node:assert/strict'
import test from 'node:test'

import {
  appendLive,
  applyAroundPage,
  applyLatestPage,
  applyNewerPage,
  applyOlderPage,
  compareIds,
  DEFAULT_WINDOW,
  dropWindow,
  EMPTY_CHAT_FEED,
  failLoad,
  firstUnreadId,
  isFullPage,
  MAX_CHANNEL_ROWS,
  newestIdIn,
  oldestIdIn,
  PAGE_SIZE,
  startLoad,
  unreadStartsAbove,
  windowOf
} from './messageWindow.js'

const row = (channelId, id) => ({ id: String(id), type: 'message', channelId, text: `m${id}` })
// Rows `from`..`to` of a channel, oldest first.
const rows = (channelId, from, to) =>
  Array.from({ length: to - from + 1 }, (_, i) => row(channelId, from + i))
// A page as the server sends it: newest first.
const page = (channelId, from, to) => rows(channelId, from, to).reverse()

const idsOf = (state, channelId) =>
  state.feed.filter((e) => e.channelId === channelId).map((e) => e.id)
const range = (from, to) => Array.from({ length: to - from + 1 }, (_, i) => String(from + i))
const others = (state, channelId) => state.feed.filter((e) => e.channelId !== channelId)

// `a` holds 100..149 (the newest page), `b` holds a few rows of its own,
// interleaved so a function that reorders the array would show.
function twoChannels() {
  const a = rows('a', 100, 149)
  const b = rows('b', 1000, 1004)
  const feed = [b[0], ...a.slice(0, 20), b[1], b[2], ...a.slice(20), b[3], b[4]]
  const state = applyLatestPage({ feed, windows: {} }, 'a', page('a', 100, 149))
  return { ...state, feed }
}

test('ids compare by length, then by text', () => {
  assert.equal(compareIds('99', '100'), -1)
  assert.equal(compareIds('100', '99'), 1)
  assert.equal(compareIds('123', '124'), -1)
  assert.equal(compareIds('7', '7'), 0)
  assert.equal(oldestIdIn([row('a', 100), row('a', 99), row('b', 5)], 'a'), '99')
  assert.equal(newestIdIn([row('a', 100), row('a', 99), row('b', 500)], 'a'), '100')
  assert.equal(newestIdIn([], 'a'), null)
})

test('a channel with no window has the default one: attached, start unknown', () => {
  assert.deepEqual(windowOf({}, 'a'), DEFAULT_WINDOW)
  assert.equal(DEFAULT_WINDOW.atLatest, true)
  assert.equal(DEFAULT_WINDOW.atStart, false)
})

test('the newest page fills an empty channel in id order', () => {
  const state = applyLatestPage(EMPTY_CHAT_FEED, 'a', page('a', 90, 139))
  assert.deepEqual(idsOf(state, 'a'), range(90, 139))
  assert.equal(windowOf(state.windows, 'a').atLatest, true)
  assert.equal(windowOf(state.windows, 'a').atStart, false)
})

test('a full newest page leaves the start unknown, a short one reaches it', () => {
  const full = applyLatestPage(EMPTY_CHAT_FEED, 'a', page('a', 1, PAGE_SIZE))
  assert.equal(windowOf(full.windows, 'a').atStart, false)
  const short = applyLatestPage(EMPTY_CHAT_FEED, 'a', page('a', 1, PAGE_SIZE - 1))
  assert.equal(windowOf(short.windows, 'a').atStart, true)
  const none = applyLatestPage(EMPTY_CHAT_FEED, 'a', [])
  assert.equal(windowOf(none.windows, 'a').atStart, true)
  assert.deepEqual(none.feed, [])
})

test('the newest page keeps a held row newer than it and drops older held rows', () => {
  // 10..59 held when the request started, 200 arrived live after the server
  // read the page.
  const held = { feed: [...rows('a', 10, 59), row('a', 200)], windows: {} }
  const state = applyLatestPage(held, 'a', page('a', 150, 199), '59')
  assert.deepEqual(idsOf(state, 'a'), [...range(150, 199), '200'])
})

test('rows held before the request and missing from the newest page were deleted: they go', () => {
  // 147..149 held; 148 and 149 were deleted while the session was lost.
  const held = { feed: rows('a', 100, 149), windows: {} }
  const state = applyLatestPage(held, 'a', page('a', 98, 147), '149')
  assert.deepEqual(idsOf(state, 'a'), range(98, 147))
  // A row that arrived while the request was out stays.
  const arrived = { feed: [...rows('a', 100, 149), row('a', 150)], windows: {} }
  const kept = applyLatestPage(arrived, 'a', page('a', 98, 147), '149')
  assert.deepEqual(idsOf(kept, 'a'), [...range(98, 147), '150'])
})

test('an empty newest page keeps rows that arrived live meanwhile, and no others', () => {
  const held = { feed: [row('a', 7)], windows: {} }
  const state = applyLatestPage(held, 'a', [])
  assert.deepEqual(idsOf(state, 'a'), ['7'])
  assert.equal(windowOf(state.windows, 'a').atStart, true)
  // 5 and 6 were held when it started (since deleted); 7 came in meanwhile.
  const stale = { feed: [row('a', 5), row('a', 6), row('a', 7)], windows: {} }
  assert.deepEqual(idsOf(applyLatestPage(stale, 'a', [], '6'), 'a'), ['7'])
})

test('only a page as long as the server sends is full', () => {
  assert.equal(isFullPage(page('a', 1, PAGE_SIZE)), true)
  assert.equal(isFullPage(page('a', 1, PAGE_SIZE - 1)), false)
  assert.equal(isFullPage([]), false)
})

test('the newest page ends the load and clears an earlier error and missed message', () => {
  let state = failLoad(startLoad(EMPTY_CHAT_FEED, 'a', 'older'), 'a', 'older')
  state = startLoad(state, 'a', 'latest')
  assert.equal(windowOf(state.windows, 'a').loading, 'latest')
  assert.equal(windowOf(state.windows, 'a').error, null)
  state = applyLatestPage(state, 'a', page('a', 1, 60))
  const win = windowOf(state.windows, 'a')
  assert.equal(win.loading, null)
  assert.equal(win.error, null)
  assert.equal(win.missedLive, false)
})

test("every function leaves other channels' rows and their order alone", () => {
  const base = twoChannels()
  const before = others(base, 'a')
  const results = [
    applyLatestPage(base, 'a', page('a', 120, 169)),
    applyOlderPage(base, 'a', page('a', 50, 99), '100').state,
    applyNewerPage(base, 'a', page('a', 150, 160), '149').state,
    appendLive(base, 'a', row('a', 150)),
    startLoad(base, 'a', 'older'),
    failLoad(base, 'a', 'older')
  ]
  for (const state of results) assert.deepEqual(others(state, 'a'), before)
})

test('an older page de-duplicates, sorts, and reports the rows it added', () => {
  const base = startLoad(twoChannels(), 'a', 'older')
  // Out of order, with two rows the window already holds.
  const newestFirst = page('a', 60, 99)
  const older = [
    row('a', 101),
    ...newestFirst.slice(25),
    row('a', 100),
    ...newestFirst.slice(0, 25)
  ]
  const { state, added } = applyOlderPage(base, 'a', older, '100')
  assert.equal(added, 40)
  assert.deepEqual(idsOf(state, 'a'), range(60, 149))
  assert.equal(windowOf(state.windows, 'a').loading, null)
})

test('an older page of 50 leaves the start unknown, a shorter one reaches it', () => {
  const full = applyOlderPage(twoChannels(), 'a', page('a', 50, 99), '100').state
  assert.equal(windowOf(full.windows, 'a').atStart, false)
  const short = applyOlderPage(twoChannels(), 'a', page('a', 51, 99), '100').state
  assert.equal(windowOf(short.windows, 'a').atStart, true)
})

test('an empty older page adds nothing and marks the start', () => {
  const base = twoChannels()
  const { state, added } = applyOlderPage(base, 'a', [], '100')
  assert.equal(added, 0)
  assert.equal(state.feed, base.feed)
  assert.equal(windowOf(state.windows, 'a').atStart, true)
})

test('an older page that no longer joins the window is left out', () => {
  // A live message trimmed the window's oldest row while the page was loading.
  const base = startLoad(twoChannels(), 'a', 'older')
  const trimmed = { ...base, feed: base.feed.filter((e) => e.id !== '100') }
  const { state, added } = applyOlderPage(trimmed, 'a', page('a', 51, 99), '100')
  assert.equal(added, 0)
  assert.equal(state.feed, trimmed.feed)
  assert.equal(windowOf(state.windows, 'a').atStart, false)
  assert.equal(windowOf(state.windows, 'a').loading, null)
})

test('a newer page merges with live rows, de-duplicates and reports what it added', () => {
  // 151 already arrived live; the page has 150..160.
  const base = appendLive(twoChannels(), 'a', row('a', 151))
  const { state, added } = applyNewerPage(base, 'a', page('a', 150, 160), '149')
  assert.equal(added, 10)
  assert.deepEqual(idsOf(state, 'a'), range(100, 160))
})

test('a newer page of 50 leaves the present unreached, a shorter one reaches it', () => {
  const detached = {
    ...twoChannels(),
    windows: { a: { ...DEFAULT_WINDOW, atLatest: false, missedLive: true } }
  }
  const full = applyNewerPage(detached, 'a', page('a', 150, 199), '149').state
  assert.equal(windowOf(full.windows, 'a').atLatest, false)
  assert.equal(windowOf(full.windows, 'a').missedLive, true)
  const short = applyNewerPage(detached, 'a', page('a', 150, 198), '149').state
  assert.equal(windowOf(short.windows, 'a').atLatest, true)
  assert.equal(windowOf(short.windows, 'a').missedLive, false)
})

test('an empty newer page adds nothing and reaches the present', () => {
  const detached = { ...twoChannels(), windows: { a: { ...DEFAULT_WINDOW, atLatest: false } } }
  const { state, added } = applyNewerPage(detached, 'a', [], '149')
  assert.equal(added, 0)
  assert.equal(state.feed, detached.feed)
  assert.equal(windowOf(state.windows, 'a').atLatest, true)
})

test('a live message joins an attached window once', () => {
  const base = twoChannels()
  const once = appendLive(base, 'a', row('a', 150))
  assert.deepEqual(idsOf(once, 'a'), range(100, 150))
  assert.equal(appendLive(once, 'a', row('a', 150)), once)
})

test('a live message that overtook an older one still lands in id order', () => {
  let state = appendLive(twoChannels(), 'a', row('a', 151))
  state = appendLive(state, 'a', row('a', 150))
  assert.deepEqual(idsOf(state, 'a').slice(-3), ['149', '150', '151'])
})

test('a live message leaves a detached window alone and notes that it missed one', () => {
  const base = { ...twoChannels(), windows: { a: { ...DEFAULT_WINDOW, atLatest: false } } }
  const state = appendLive(base, 'a', row('a', 150))
  assert.equal(state.feed, base.feed)
  assert.equal(windowOf(state.windows, 'a').missedLive, true)
  assert.equal(appendLive(state, 'a', row('a', 151)), state)
})

test("the 501st row trims that channel's oldest and forgets its start", () => {
  const a = rows('a', 1, MAX_CHANNEL_ROWS)
  const b = rows('b', 9000, 9009)
  const base = { feed: [...b.slice(0, 5), ...a, ...b.slice(5)], windows: {} }
  const atStart = { ...base, windows: { a: { ...DEFAULT_WINDOW, atStart: true } } }
  const state = appendLive(atStart, 'a', row('a', MAX_CHANNEL_ROWS + 1))
  assert.deepEqual(idsOf(state, 'a'), range(2, MAX_CHANNEL_ROWS + 1))
  assert.equal(windowOf(state.windows, 'a').atStart, false)
  assert.deepEqual(idsOf(state, 'b'), range(9000, 9009))
  assert.deepEqual(others(state, 'a'), others(base, 'a'))
})

test('paging never trims', () => {
  const base = { feed: rows('a', 1000, 1000 + MAX_CHANNEL_ROWS - 1), windows: {} }
  const { state } = applyOlderPage(base, 'a', page('a', 950, 999), '1000')
  assert.equal(idsOf(state, 'a').length, MAX_CHANNEL_ROWS + 50)
})

test('a page request clears only its own edge’s error; a jump keeps every error', () => {
  const failed = failLoad(startLoad(EMPTY_CHAT_FEED, 'a', 'older'), 'a', 'older')
  assert.equal(windowOf(failed.windows, 'a').error, 'older')
  assert.equal(windowOf(failed.windows, 'a').loading, null)
  assert.equal(windowOf(startLoad(failed, 'a', 'newer').windows, 'a').error, 'older')
  assert.equal(windowOf(startLoad(failed, 'a', 'jump').windows, 'a').error, 'older')
  assert.equal(windowOf(startLoad(failed, 'a', 'older').windows, 'a').error, null)
  // Ending a load without naming an edge keeps the error that was there.
  const ended = failLoad(startLoad(failed, 'a', 'jump'), 'a', null)
  assert.equal(windowOf(ended.windows, 'a').error, 'older')
  assert.equal(windowOf(ended.windows, 'a').loading, null)
})

test('the input state is never changed', () => {
  const base = twoChannels()
  const snapshot = JSON.stringify(base)
  applyLatestPage(base, 'a', page('a', 120, 169))
  applyOlderPage(base, 'a', page('a', 50, 99), '100')
  applyNewerPage(base, 'a', page('a', 150, 160), '149')
  appendLive(base, 'a', row('a', 150))
  startLoad(base, 'a', 'older')
  failLoad(base, 'a', 'older')
  applyAroundPage(base, 'a', page('a', 30, 79), '55')
  dropWindow(base, 'a')
  assert.equal(JSON.stringify(base), snapshot)
})

// Rows of `a` with authors: ours are 1, everyone else's 2 or 3.
const authored = (pairs) => pairs.map(([id, authorId]) => ({ ...row('a', id), authorId }))

test('the first unread is the oldest row past the cursor written by someone else', () => {
  const feed = [
    row('b', 5),
    ...authored([
      [100, 2],
      [101, 1],
      [102, 3],
      [103, 2]
    ])
  ]
  assert.equal(firstUnreadId(feed, 'a', '100', 1), '102')
  assert.equal(firstUnreadId(feed, 'a', '99', 1), '100')
  // Held out of order (a send that overtook another): still the oldest.
  assert.equal(firstUnreadId([...feed].reverse(), 'a', '100', 1), '102')
  // Ids compare by length first: 99 is older than 100.
  const across = authored([
    [99, 2],
    [100, 2]
  ])
  assert.equal(firstUnreadId(across, 'a', '99', 1), '100')
})

test('no first unread when every newer row is ours, nothing is newer, or no cursor', () => {
  const feed = authored([
    [100, 2],
    [101, 1],
    [102, 1]
  ])
  assert.equal(firstUnreadId(feed, 'a', '100', 1), null)
  assert.equal(firstUnreadId(feed, 'a', '102', 1), null)
  assert.equal(firstUnreadId(feed, 'a', null, 1), null)
  // Without knowing who we are, every newer row counts.
  assert.equal(firstUnreadId(feed, 'a', '100', null), '101')
  // Author and self ids may differ in type.
  assert.equal(firstUnreadId(feed, 'a', '100', '1'), null)
})

test('the unread part starts above the held rows only past the cursor and short of the start', () => {
  const feed = [row('b', 1), ...rows('a', 200, 249)]
  const open = { ...DEFAULT_WINDOW, atStart: false }
  assert.equal(unreadStartsAbove(feed, 'a', '150', open), true)
  // The cursor is held (or newer): the divider can be found among the rows.
  assert.equal(unreadStartsAbove(feed, 'a', '200', open), false)
  assert.equal(unreadStartsAbove(feed, 'a', '230', open), false)
  // The channel's first message is held: nothing is above it.
  assert.equal(unreadStartsAbove(feed, 'a', '150', { ...open, atStart: true }), false)
  assert.equal(unreadStartsAbove(feed, 'a', null, open), false)
  assert.equal(unreadStartsAbove([row('b', 1)], 'a', '150', open), false)
  // 99 is older than 200 although it sorts after it as text.
  assert.equal(unreadStartsAbove(feed, 'a', '99', open), true)
})

test('a jump page with its target replaces the window and leaves both ends open at 50 rows', () => {
  const base = twoChannels()
  const { state, found } = applyAroundPage(base, 'a', page('a', 30, 79), '55')
  assert.equal(found, true)
  assert.deepEqual(idsOf(state, 'a'), range(30, 79))
  assert.deepEqual(others(state, 'a'), others(base, 'a'))
  const win = windowOf(state.windows, 'a')
  assert.equal(win.atStart, false)
  assert.equal(win.atLatest, false)
  assert.equal(win.epoch, windowOf(base.windows, 'a').epoch + 1)
})

test('a jump page shorter than 50 is the whole channel: both ends held', () => {
  const { state } = applyAroundPage(twoChannels(), 'a', page('a', 1, 49), '20')
  const win = windowOf(state.windows, 'a')
  assert.equal(win.atStart, true)
  assert.equal(win.atLatest, true)
})

test('a jump page without its target changes nothing, unless any landing near it will do', () => {
  const base = twoChannels()
  const missing = applyAroundPage(base, 'a', page('a', 30, 54).concat(page('a', 56, 80)), '55')
  assert.equal(missing.found, false)
  assert.equal(missing.state, base)
  assert.equal(missing.state.feed, base.feed)
  // The cursor an unread jump starts from may be a deleted message.
  const unread = applyAroundPage(base, 'a', page('a', 30, 54).concat(page('a', 56, 80)), '55', {
    anyTarget: true
  })
  assert.equal(unread.found, true)
  assert.deepEqual(
    idsOf(unread.state, 'a'),
    range(30, 80).filter((id) => id !== '55')
  )
})

test('a live message that came in while a jump page was out is noted as missed only if the page stops short of the present', () => {
  // The window stays attached while the jump is out, so the live row joins it.
  const during = appendLive(startLoad(twoChannels(), 'a', 'jump'), 'a', row('a', 150))
  assert.deepEqual(idsOf(during, 'a').slice(-1), ['150'])
  const detached = applyAroundPage(during, 'a', page('a', 30, 79), '55', { arrivedLive: true })
  assert.equal(idsOf(detached.state, 'a').includes('150'), false)
  assert.equal(windowOf(detached.state.windows, 'a').missedLive, true)
  // Nothing came in: nothing missed.
  const quiet = applyAroundPage(twoChannels(), 'a', page('a', 30, 79), '55')
  assert.equal(windowOf(quiet.state.windows, 'a').missedLive, false)
  // A page shorter than 50 is the whole channel: live messages are taken again.
  const whole = applyAroundPage(during, 'a', page('a', 120, 150), '130', { arrivedLive: true })
  assert.equal(windowOf(whole.state.windows, 'a').atLatest, true)
  assert.equal(windowOf(whole.state.windows, 'a').missedLive, false)
})

test('the newest page after a detached window swaps the view; an attached one does not', () => {
  const detached = applyAroundPage(twoChannels(), 'a', page('a', 30, 79), '55').state
  const epoch = windowOf(detached.windows, 'a').epoch
  const back = applyLatestPage(detached, 'a', page('a', 100, 149), '79')
  assert.deepEqual(idsOf(back, 'a'), range(100, 149))
  assert.equal(windowOf(back.windows, 'a').atLatest, true)
  assert.equal(windowOf(back.windows, 'a').epoch, epoch + 1)
  const again = applyLatestPage(back, 'a', page('a', 100, 149), '149')
  assert.equal(windowOf(again.windows, 'a').epoch, epoch + 1)
})

test('dropping a window removes its rows and starts it over', () => {
  const detached = applyAroundPage(twoChannels(), 'a', page('a', 30, 79), '55').state
  const epoch = windowOf(detached.windows, 'a').epoch
  const dropped = dropWindow(detached, 'a')
  assert.deepEqual(idsOf(dropped, 'a'), [])
  assert.deepEqual(others(dropped, 'a'), others(detached, 'a'))
  assert.deepEqual(windowOf(dropped.windows, 'a'), { ...DEFAULT_WINDOW, epoch: epoch + 1 })
  // Nothing held: nothing to drop.
  assert.equal(dropWindow(dropped, 'zz'), dropped)
})
