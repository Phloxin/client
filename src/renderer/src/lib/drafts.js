// Unsent composer text per channel, kept across restarts. One localStorage key
// holds { [scope]: { [channelId]: { text, replyToId, ts } } }, where a scope is
// one account on one server, so two accounts on a host never see each other's
// text. Attachments are never stored.

export const DRAFTS_KEY = 'chatDrafts'
export const MAX_DRAFT_CHARS = 20000
export const MAX_DRAFTS = 50
export const MAX_SCOPE_CHARS = 200000
export const MAX_SCOPES = 8
export const DRAFT_MAX_AGE_MS = 30 * 24 * 60 * 60 * 1000
// Typing writes once it pauses, not on every keystroke.
export const DRAFT_WRITE_DELAY_MS = 500

const isPlainObject = (v) => v !== null && typeof v === 'object' && !Array.isArray(v)
const isId = (v) => typeof v === 'string' || (typeof v === 'number' && Number.isFinite(v))
const validDraft = (d) =>
  isPlainObject(d) &&
  typeof d.text === 'string' &&
  (d.replyToId == null || isId(d.replyToId)) &&
  Number.isFinite(d.ts)

// Scope and channel ids come from storage, which can hold any string, so maps
// are written as own data properties and read as own properties only: a key
// like `__proto__` or `toString` is then an ordinary key.
const setOwn = (obj, key, value) =>
  Object.defineProperty(obj, key, { value, writable: true, enumerable: true, configurable: true })
const getOwn = (obj, key) => (Object.hasOwn(obj, key) ? obj[key] : undefined)

// The composer's wire tokens, read the same way as lib/composer/wire.js does.
const WIRE_TOKEN = /<@\d+>|(?<=^|\p{White_Space})@everyone(?=\p{White_Space}|$)/gu
const TRAILING_EVERYONE = /(?<=^|\p{White_Space})@everyone$/u
const isHighSurrogate = (unit) => unit >= 0xd800 && unit <= 0xdbff

// Text held to the length limit. The cut moves back so the kept text never ends
// in half a surrogate pair or part of a mention token, and never ends in an
// @everyone that only stands alone because the text after it was cut, so a
// restored draft shows no broken character or token and pings no one new.
function cutText(text) {
  if (text.length <= MAX_DRAFT_CHARS) return text
  let end = MAX_DRAFT_CHARS
  if (isHighSurrogate(text.charCodeAt(end - 1))) end--
  for (const m of text.matchAll(WIRE_TOKEN)) {
    if (m.index >= end) break
    if (m.index + m[0].length > end) end = m.index
  }
  if (TRAILING_EVERYONE.test(text.slice(0, end)) && !/\p{White_Space}/u.test(text[end])) {
    end -= '@everyone'.length
  }
  return text.slice(0, end)
}

// Every scope's drafts as stored, without anything unreadable or past the age
// limit. A store that cannot be read at all loads as empty.
export function loadDrafts(storage, now) {
  let raw
  try {
    raw = JSON.parse(storage.getItem(DRAFTS_KEY))
  } catch {
    return {}
  }
  if (!isPlainObject(raw)) return {}
  const out = {}
  for (const [scope, drafts] of Object.entries(raw)) {
    if (!isPlainObject(drafts)) continue
    const kept = {}
    for (const [channelId, d] of Object.entries(drafts)) {
      if (!validDraft(d)) continue
      // A time ahead of the clock (a clock set back, or edited storage) counts
      // as now, so the draft still ages out and does not sort as newest forever.
      const ts = Math.min(d.ts, now)
      if (now - ts > DRAFT_MAX_AGE_MS) continue
      setOwn(kept, channelId, { text: cutText(d.text), replyToId: d.replyToId ?? null, ts })
    }
    if (Object.keys(kept).length) setOwn(out, scope, kept)
  }
  return out
}

// One scope's drafts within the count and total-length limits: the newest are
// kept, so the oldest go first.
export function boundDrafts(drafts) {
  const newestFirst = Object.entries(drafts).sort((a, b) => b[1].ts - a[1].ts)
  const out = {}
  let chars = 0
  for (const [channelId, d] of newestFirst.slice(0, MAX_DRAFTS)) {
    if (chars + d.text.length > MAX_SCOPE_CHARS) break
    chars += d.text.length
    setOwn(out, channelId, d)
  }
  return out
}

// A scope's drafts with one channel's text and reply target set. A draft with
// nothing in it is removed rather than kept empty.
export function putDraft(drafts, channelId, { text, replyToId = null }, now) {
  const next = { ...drafts }
  const cut = cutText(text)
  if (!cut.trim() && replyToId == null) delete next[channelId]
  else setOwn(next, channelId, { text: cut, replyToId, ts: now })
  return boundDrafts(next)
}

export function removeDraft(drafts, channelId) {
  if (!Object.hasOwn(drafts, channelId)) return drafts
  const next = { ...drafts }
  delete next[channelId]
  return next
}

// All scopes within the scope limit: the one whose newest draft is oldest goes.
export function boundScopes(all) {
  const newest = (drafts) => Math.max(...Object.values(drafts).map((d) => d.ts))
  const scopes = Object.entries(all)
    .filter(([, drafts]) => Object.keys(drafts).length)
    .sort((a, b) => newest(b[1]) - newest(a[1]))
  return Object.fromEntries(scopes.slice(0, MAX_SCOPES))
}

// Writes one scope's drafts and leaves the other scopes as stored. A full or
// unavailable storage is ignored: memory still holds the drafts.
export function saveDrafts(storage, scope, drafts, now) {
  try {
    const all = loadDrafts(storage, now)
    if (Object.keys(drafts).length) setOwn(all, scope, drafts)
    else delete all[scope]
    storage.setItem(DRAFTS_KEY, JSON.stringify(boundScopes(all)))
  } catch {
    // Nothing to do: the draft stays in memory for this run.
  }
}

// The drafts of the current scope in memory, written to storage after a pause
// in typing, at once when a draft is cleared, and on flush. With no scope the
// drafts live in memory only and start empty.
export function createDraftStore({
  storage,
  now = Date.now,
  delay = DRAFT_WRITE_DELAY_MS,
  schedule = setTimeout,
  cancel = clearTimeout
}) {
  let scope = null
  let drafts = {}
  let timer = null
  let dirty = false

  const flush = () => {
    if (timer != null) cancel(timer)
    timer = null
    if (!dirty || scope == null) return
    dirty = false
    const store = storage()
    if (store) saveDrafts(store, scope, drafts, now())
  }
  const changed = (writeNow) => {
    if (scope == null) return
    dirty = true
    if (writeNow) return flush()
    if (timer != null) cancel(timer)
    timer = schedule(flush, delay)
  }

  return {
    setScope(next) {
      if ((next ?? null) === scope) return
      flush()
      scope = next ?? null
      drafts = {}
      if (scope == null) return
      const store = storage()
      if (store) drafts = getOwn(loadDrafts(store, now()), scope) ?? {}
    },
    get: (channelId) => (channelId == null ? null : (getOwn(drafts, channelId) ?? null)),
    setText(channelId, text) {
      if (channelId == null) return
      const replyToId = getOwn(drafts, channelId)?.replyToId ?? null
      drafts = putDraft(drafts, channelId, { text, replyToId }, now())
      changed(false)
    },
    setReply(channelId, replyToId) {
      if (channelId == null) return
      const text = getOwn(drafts, channelId)?.text ?? ''
      drafts = putDraft(drafts, channelId, { text, replyToId: replyToId ?? null }, now())
      changed(false)
    },
    clear(channelId) {
      if (channelId == null) return
      drafts = removeDraft(drafts, channelId)
      changed(true)
    },
    flush
  }
}

const browserStorage = () => {
  try {
    return globalThis.localStorage ?? null
  } catch {
    return null
  }
}

const store = createDraftStore({ storage: browserStorage })

export const setDraftScope = store.setScope
export const getDraft = store.get
export const setDraftText = store.setText
export const setDraftReply = store.setReply
export const clearDraft = store.clear
export const flushDrafts = store.flush

// A closing or hidden window may never run the pending write.
if (typeof window !== 'undefined' && typeof document !== 'undefined') {
  window.addEventListener('pagehide', flushDrafts)
  document.addEventListener('visibilitychange', () => {
    if (document.visibilityState === 'hidden') flushDrafts()
  })
}
