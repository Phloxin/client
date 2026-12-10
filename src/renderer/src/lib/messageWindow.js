// The part of each channel's history the chat feed holds. The feed is one flat
// array for every channel (handlers patch rows by id across all of them);
// beside it, per channel, a window says whether the held rows reach the
// channel's first message (`atStart`) and its newest (`atLatest`), what is
// loading, and what failed. A channel's rows are always one contiguous run of
// its history, in id order. Every function here takes and returns
// `{ feed, windows }` and leaves other channels' rows, and their order, alone.

import { isNewerId } from './channelCursor.js'

// The server's largest page; a shorter page means that end was reached.
export const PAGE_SIZE = 50
// Live messages trim a channel back to this many rows (paging never trims).
export const MAX_CHANNEL_ROWS = 500

// `loading`: null | 'latest' | 'older' | 'newer' | 'jump'
// `error`: null | 'latest' | 'older' | 'newer'
// `missedLive`: a live message was left out because the window stops short of
// the present. `epoch` counts window replacements, for the view's swap fade.
export const DEFAULT_WINDOW = Object.freeze({
  atStart: false,
  atLatest: true,
  loading: null,
  error: null,
  missedLive: false,
  epoch: 0
})

export const EMPTY_CHAT_FEED = Object.freeze({ feed: [], windows: {} })

// A page as long as the server sends: more may follow it.
export const isFullPage = (page) => page.length >= PAGE_SIZE

export function windowOf(windows, channelId) {
  return windows[channelId] ?? DEFAULT_WINDOW
}

// Message ids are decimal strings that only grow: longer is newer, then by text.
export function compareIds(a, b) {
  if (a === b) return 0
  return isNewerId(a, b) ? 1 : -1
}

const isRowOf = (channelId) => (e) => e.type === 'message' && e.channelId === channelId

export function oldestIdIn(feed, channelId) {
  let oldest = null
  for (const e of feed) {
    if (isRowOf(channelId)(e) && (oldest == null || isNewerId(oldest, e.id))) oldest = e.id
  }
  return oldest
}

export function newestIdIn(feed, channelId) {
  let newest = null
  for (const e of feed) {
    if (isRowOf(channelId)(e) && (newest == null || isNewerId(e.id, newest))) newest = e.id
  }
  return newest
}

// A page as rows: one per id, oldest first.
function pageRows(page) {
  const byId = new Map()
  for (const row of page) byId.set(row.id, row)
  return [...byId.values()].sort((a, b) => compareIds(a.id, b.id))
}

// The feed with `channelId`'s rows replaced by `rows` (already in order), put
// at the front; everything else keeps its place relative to each other.
function withChannelRows(feed, channelId, rows) {
  const isRow = isRowOf(channelId)
  return [...rows, ...feed.filter((e) => !isRow(e))]
}

function setWindow(state, channelId, patch) {
  const current = windowOf(state.windows, channelId)
  return { ...state, windows: { ...state.windows, [channelId]: { ...current, ...patch } } }
}

// A request for `kind` starts. The newest page clears any error, a page
// request only its own edge's; a jump leaves the window, errors included, as
// it is until it lands.
export function startLoad(state, channelId, kind) {
  const { error } = windowOf(state.windows, channelId)
  const keep = kind === 'jump' || ((kind === 'older' || kind === 'newer') && error !== kind)
  return setWindow(state, channelId, { loading: kind, error: keep ? error : null })
}

// A request failed. `edge` ('latest' | 'older' | 'newer') is remembered so that
// edge waits for Retry instead of being asked for again; null just ends the load.
export function failLoad(state, channelId, edge) {
  const { error } = windowOf(state.windows, channelId)
  return setWindow(state, channelId, { loading: null, error: edge ?? error })
}

// The newest page. It replaces the channel's rows, except rows that arrived
// live while it was out: newer than the page's newest, and newer than
// `heldNewest`, the newest row held when the request started. A row held
// before then and missing from the page was deleted meanwhile.
export function applyLatestPage(state, channelId, page, heldNewest = null) {
  const rows = pageRows(page)
  const newest = rows.length ? rows[rows.length - 1].id : null
  const inPage = new Set(rows.map((r) => r.id))
  const arrived = (id) =>
    (newest == null || isNewerId(id, newest)) && (heldNewest == null || isNewerId(id, heldNewest))
  const kept = state.feed
    .filter(isRowOf(channelId))
    .filter((e) => !inPage.has(e.id) && arrived(e.id))
    .sort((a, b) => compareIds(a.id, b.id))
  const next = { ...state, feed: withChannelRows(state.feed, channelId, [...rows, ...kept]) }
  const win = windowOf(state.windows, channelId)
  return setWindow(next, channelId, {
    atStart: rows.length < PAGE_SIZE,
    atLatest: true,
    loading: null,
    error: null,
    missedLive: false,
    // Coming back to the present from elsewhere in the history swaps the view.
    epoch: win.atLatest ? win.epoch : win.epoch + 1
  })
}

// A page of messages around `targetId`, as a jump fetches it. It replaces the
// channel's rows: the window now stops wherever the page does, usually short
// of the present (live messages then wait for paging to reach it). `found`
// is false, and the state left as it was, when the target is missing from the
// page (deleted) unless `anyTarget` says landing near it is enough.
// `arrivedLive`: a live message came in while the page was out. It joined the
// rows being replaced, so a window that stops short of the present missed it.
export function applyAroundPage(
  state,
  channelId,
  page,
  targetId,
  { anyTarget = false, arrivedLive = false } = {}
) {
  const rows = pageRows(page)
  if (!anyTarget && !rows.some((r) => r.id === targetId)) return { state, found: false }
  const whole = rows.length < PAGE_SIZE
  const next = { ...state, feed: withChannelRows(state.feed, channelId, rows) }
  const win = windowOf(state.windows, channelId)
  return {
    state: setWindow(next, channelId, {
      atStart: whole,
      atLatest: whole,
      loading: null,
      error: null,
      missedLive: !whole && arrivedLive,
      epoch: win.epoch + 1
    }),
    found: true
  }
}

// The channel's rows and window dropped: what it held stops short of the
// present and is not to be shown again (its newest page is loaded instead).
export function dropWindow(state, channelId) {
  const isRow = isRowOf(channelId)
  if (!(channelId in state.windows) && !state.feed.some(isRow)) return state
  const win = windowOf(state.windows, channelId)
  const windows = { ...state.windows, [channelId]: { ...DEFAULT_WINDOW, epoch: win.epoch + 1 } }
  return { feed: state.feed.filter((e) => !isRow(e)), windows }
}

// A page of messages before `beforeId`. It is added only while `beforeId` is
// still the channel's oldest row; otherwise the window moved meanwhile (a live
// message trimmed it, or that row was deleted) and the page would not join it.
export function applyOlderPage(state, channelId, page, beforeId) {
  const win = windowOf(state.windows, channelId)
  const loading = win.loading === 'older' ? null : win.loading
  if (oldestIdIn(state.feed, channelId) !== beforeId) {
    return { state: setWindow(state, channelId, { loading }), added: 0 }
  }
  const held = new Set(state.feed.filter(isRowOf(channelId)).map((e) => e.id))
  const fresh = pageRows(page).filter((r) => !held.has(r.id) && isNewerId(beforeId, r.id))
  const next = fresh.length ? { ...state, feed: [...fresh, ...state.feed] } : state
  return {
    state: setWindow(next, channelId, { atStart: page.length < PAGE_SIZE, loading }),
    added: fresh.length
  }
}

// A page of messages after `afterId`, merged with what the window holds (live
// messages may already have added some of them).
export function applyNewerPage(state, channelId, page, afterId) {
  const win = windowOf(state.windows, channelId)
  const loading = win.loading === 'newer' ? null : win.loading
  const own = state.feed.filter(isRowOf(channelId))
  const held = new Set(own.map((e) => e.id))
  const fresh = pageRows(page).filter((r) => !held.has(r.id) && isNewerId(r.id, afterId))
  const next = fresh.length
    ? {
        ...state,
        feed: withChannelRows(
          state.feed,
          channelId,
          [...own, ...fresh].sort((a, b) => compareIds(a.id, b.id))
        )
      }
    : state
  const atLatest = page.length < PAGE_SIZE
  return {
    state: setWindow(next, channelId, {
      atLatest,
      loading,
      missedLive: atLatest ? false : win.missedLive
    }),
    added: fresh.length
  }
}

const byOthers = (selfId) => (e) => selfId == null || String(e.authorId) !== String(selfId)

// Where the unread part of a channel starts among the rows held: the oldest
// message newer than `afterId` (the read cursor it was opened with) that
// someone else wrote. Our own messages are never news to us.
export function firstUnreadId(feed, channelId, afterId, selfId) {
  if (afterId == null) return null
  let first = null
  for (const e of feed) {
    if (!isRowOf(channelId)(e) || !isNewerId(e.id, afterId) || !byOthers(selfId)(e)) continue
    if (first == null || isNewerId(first, e.id)) first = e.id
  }
  return first
}

// Whether the unread part may start above the rows held: the oldest of them is
// already past the cursor and the channel's start is not held.
export function unreadStartsAbove(feed, channelId, afterId, win) {
  if (afterId == null || win.atStart) return false
  const oldest = oldestIdIn(feed, channelId)
  return oldest != null && isNewerId(oldest, afterId)
}

// A message from the event socket. A window that stops short of the present
// takes no live rows (one would leave a gap); it only notes that it missed
// one. Past MAX_CHANNEL_ROWS the channel's oldest rows go, and with them the
// start of the channel.
export function appendLive(state, channelId, entry) {
  const win = windowOf(state.windows, channelId)
  if (!win.atLatest) {
    return win.missedLive ? state : setWindow(state, channelId, { missedLive: true })
  }
  const isRow = isRowOf(channelId)
  const { feed } = state
  if (feed.some((e) => e.type === 'message' && e.id === entry.id)) return state
  // After the channel's last row that is older; sends can arrive out of order.
  let at = feed.length
  for (let i = feed.length - 1; i >= 0; i--) {
    if (!isRow(feed[i])) continue
    if (isNewerId(entry.id, feed[i].id)) break
    at = i
  }
  let next = [...feed.slice(0, at), entry, ...feed.slice(at)]
  let count = 0
  for (const e of next) if (isRow(e)) count++
  if (count <= MAX_CHANNEL_ROWS) return { ...state, feed: next }
  let drop = count - MAX_CHANNEL_ROWS
  next = next.filter((e) => !(isRow(e) && drop-- > 0))
  return setWindow({ ...state, feed: next }, channelId, { atStart: false })
}
