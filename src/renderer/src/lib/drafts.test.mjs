import assert from 'node:assert/strict'
import test from 'node:test'
import {
  boundDrafts,
  boundScopes,
  createDraftStore,
  DRAFT_WRITE_DELAY_MS,
  DRAFTS_KEY,
  loadDrafts,
  MAX_DRAFT_CHARS,
  MAX_DRAFTS,
  MAX_SCOPES,
  putDraft,
  removeDraft,
  saveDrafts
} from './drafts.js'

const DAY = 24 * 60 * 60 * 1000
const NOW = Date.parse('2026-12-10T09:00:00Z')

function fakeStorage(initial = {}) {
  const items = new Map(Object.entries(initial))
  return {
    items,
    reads: 0,
    writes: 0,
    getItem(key) {
      this.reads++
      return items.has(key) ? items.get(key) : null
    },
    setItem(key, value) {
      this.writes++
      items.set(key, String(value))
    }
  }
}

// A store on fake storage, a fake clock and timers fired by hand.
function setup(storage = fakeStorage()) {
  let time = NOW
  const timers = new Map()
  let nextTimer = 1
  const store = createDraftStore({
    storage: () => storage,
    now: () => time,
    schedule: (fn, ms) => {
      timers.set(nextTimer, { fn, ms })
      return nextTimer++
    },
    cancel: (id) => timers.delete(id)
  })
  return {
    store,
    storage,
    advance: (ms) => (time += ms),
    fireTimers: () => {
      const due = [...timers.values()]
      timers.clear()
      for (const t of due) t.fn()
    },
    pendingDelays: () => [...timers.values()].map((t) => t.ms),
    stored: () => JSON.parse(storage.items.get(DRAFTS_KEY) ?? 'null')
  }
}

const draft = (text, ts, replyToId = null) => ({ text, replyToId, ts })

test('a draft put and written loads back the same', () => {
  const storage = fakeStorage()
  const drafts = putDraft({}, 'c1', { text: 'hello <@2>', replyToId: '1001' }, NOW)
  saveDrafts(storage, 'scope-a', drafts, NOW)
  assert.deepEqual(loadDrafts(storage, NOW), {
    'scope-a': { c1: { text: 'hello <@2>', replyToId: '1001', ts: NOW } }
  })
})

test('the store writes after a pause and a new store reads it back', () => {
  const t = setup()
  t.store.setScope('a')
  t.store.setText('c1', 'half a thought')
  assert.equal(t.storage.writes, 0)
  assert.deepEqual(t.pendingDelays(), [DRAFT_WRITE_DELAY_MS])
  t.store.setText('c1', 'half a thought, finished')
  assert.equal(t.pendingDelays().length, 1)
  t.fireTimers()
  assert.equal(t.storage.writes, 1)

  const restarted = setup(t.storage)
  restarted.store.setScope('a')
  assert.deepEqual(restarted.store.get('c1'), draft('half a thought, finished', NOW))
})

test('two scopes do not see each other', () => {
  const t = setup()
  t.store.setScope('[host,1]')
  t.store.setText('c1', 'first account')
  t.store.setScope('[host,2]')
  assert.equal(t.store.get('c1'), null)
  t.store.setText('c1', 'second account')
  t.store.flush()

  const restarted = setup(t.storage)
  restarted.store.setScope('[host,1]')
  assert.equal(restarted.store.get('c1').text, 'first account')
  restarted.store.setScope('[host,2]')
  assert.equal(restarted.store.get('c1').text, 'second account')
})

test('blank text with no reply removes the draft, blank text with a reply keeps it', () => {
  const start = { c1: draft('words', NOW - 10) }
  assert.deepEqual(putDraft(start, 'c1', { text: '  \n ' }, NOW), {})
  assert.deepEqual(putDraft(start, 'c1', { text: '', replyToId: '42' }, NOW), {
    c1: draft('', NOW, '42')
  })
})

test('text past the length limit is cut', () => {
  const long = 'x'.repeat(MAX_DRAFT_CHARS + 500)
  const out = putDraft({}, 'c1', { text: long }, NOW)
  assert.equal(out.c1.text.length, MAX_DRAFT_CHARS)
})

const cutOf = (text) => putDraft({}, 'c1', { text }, NOW).c1.text
const pad = (n) => 'x'.repeat(n)

test('the cut never leaves half of an astral character', () => {
  // Unit 20 000 is the first half of the emoji.
  const text = pad(MAX_DRAFT_CHARS - 1) + '😀 and more'
  assert.equal(cutOf(text), pad(MAX_DRAFT_CHARS - 1))
  // An emoji that ends exactly at the limit is kept whole.
  const whole = pad(MAX_DRAFT_CHARS - 2) + '😀 and more'
  assert.equal(cutOf(whole), pad(MAX_DRAFT_CHARS - 2) + '😀')
})

test('the cut never leaves part of a mention token', () => {
  assert.equal(cutOf(pad(MAX_DRAFT_CHARS - 3) + '<@12345> hi'), pad(MAX_DRAFT_CHARS - 3))
  assert.equal(cutOf(pad(MAX_DRAFT_CHARS - 1) + '<@12345> hi'), pad(MAX_DRAFT_CHARS - 1))
  assert.equal(cutOf(pad(MAX_DRAFT_CHARS - 4) + ' @everyone hi'), pad(MAX_DRAFT_CHARS - 4) + ' ')
  // Text the cut would turn into a standalone @everyone goes too.
  assert.equal(cutOf(pad(MAX_DRAFT_CHARS - 10) + ' @everyonex'), pad(MAX_DRAFT_CHARS - 10) + ' ')
  assert.equal(cutOf(pad(MAX_DRAFT_CHARS - 10) + ' @everyone😀'), pad(MAX_DRAFT_CHARS - 10) + ' ')
})

test('the cut keeps a token that ends exactly at the limit, and typed text that is no token', () => {
  const mention = pad(MAX_DRAFT_CHARS - 8) + '<@12345>'
  assert.equal(cutOf(mention + ' more'), mention)
  const everyone = pad(MAX_DRAFT_CHARS - 10) + ' @everyone'
  assert.equal(cutOf(everyone + ' more'), everyone)
  // `<@12` typed as plain text, never a token, is kept as typed.
  const typed = pad(MAX_DRAFT_CHARS - 4) + '<@12'
  assert.equal(cutOf(typed + ' 3'), typed)
})

test('text within the limit is stored as given', () => {
  for (const text of ['ends in <@1', 'ends in \ud83d', 'a @everyone', pad(MAX_DRAFT_CHARS)]) {
    assert.equal(cutOf(text), text)
  }
})

test('one draft past the count limit evicts the oldest', () => {
  let drafts = {}
  for (let i = 0; i < MAX_DRAFTS; i++) drafts = putDraft(drafts, `c${i}`, { text: 't' }, NOW + i)
  assert.equal(Object.keys(drafts).length, MAX_DRAFTS)
  drafts = putDraft(drafts, 'new', { text: 't' }, NOW + 1000)
  assert.equal(Object.keys(drafts).length, MAX_DRAFTS)
  assert.equal(drafts.c0, undefined)
  assert.ok(drafts.c1)
  assert.ok(drafts.new)
})

test('the character total evicts the oldest first until it fits', () => {
  const big = 'y'.repeat(MAX_DRAFT_CHARS)
  let drafts = {}
  // Eleven full drafts are 220 000 characters: the oldest goes, ten fit exactly.
  for (let i = 0; i < 11; i++) drafts = putDraft(drafts, `c${i}`, { text: big }, NOW + i)
  assert.equal(drafts.c0, undefined)
  assert.equal(Object.keys(drafts).length, 10)
  const total = (d) => Object.values(d).reduce((n, x) => n + x.text.length, 0)
  assert.equal(total(drafts), 200000)
  // Two more characters push out the next oldest whole draft.
  const withSmall = putDraft(drafts, 'small', { text: 'hi' }, NOW + 20)
  assert.equal(withSmall.c1, undefined)
  assert.ok(withSmall.c2)
  assert.ok(withSmall.small)
  assert.equal(total(withSmall), 180002)
})

test('a draft 31 days old is dropped at load, 29 days old is kept', () => {
  const storage = fakeStorage({
    [DRAFTS_KEY]: JSON.stringify({
      a: { old: draft('old', NOW - 31 * DAY), recent: draft('recent', NOW - 29 * DAY) }
    })
  })
  assert.deepEqual(loadDrafts(storage, NOW), {
    a: { recent: draft('recent', NOW - 29 * DAY) }
  })
})

test('a draft dated in the future loads as now and ages out from there', () => {
  const storage = fakeStorage({
    [DRAFTS_KEY]: JSON.stringify({
      a: { ahead: draft('ahead', NOW + 400 * DAY), slightly: draft('slightly', NOW + 60000) }
    })
  })
  assert.deepEqual(loadDrafts(storage, NOW), {
    a: { ahead: draft('ahead', NOW), slightly: draft('slightly', NOW) }
  })
  // Any write keeps the corrected time, so 31 days on the draft is gone.
  saveDrafts(storage, 'b', { c: draft('t', NOW) }, NOW)
  assert.equal(JSON.parse(storage.items.get(DRAFTS_KEY)).a.ahead.ts, NOW)
  assert.deepEqual(loadDrafts(storage, NOW + 31 * DAY), {})
})

test('stored text past the length limit is cut at load the same way', () => {
  const storage = fakeStorage({
    [DRAFTS_KEY]: JSON.stringify({
      a: {
        long: draft(pad(MAX_DRAFT_CHARS + 500000), NOW),
        token: draft(pad(MAX_DRAFT_CHARS - 2) + '<@123>', NOW),
        astral: draft(pad(MAX_DRAFT_CHARS - 1) + '😀', NOW)
      }
    })
  })
  const { a } = loadDrafts(storage, NOW)
  assert.equal(a.long.text, pad(MAX_DRAFT_CHARS))
  assert.equal(a.token.text, pad(MAX_DRAFT_CHARS - 2))
  assert.equal(a.astral.text, pad(MAX_DRAFT_CHARS - 1))
})

const PROTOTYPE_NAMES = ['__proto__', 'constructor', 'toString']
const assertPrototypeClean = () => {
  for (const name of ['c1', 'text', 'ts', 'replyToId', 'scope']) {
    assert.equal(Object.hasOwn(Object.prototype, name), false)
  }
  assert.equal({}.c1, undefined)
}

test('__proto__ and other prototype names as scope ids load, write and read back', () => {
  // Written by hand: a literal `__proto__` key in JS would set the prototype instead.
  const json =
    '{"__proto__":{"c1":{"text":"one","replyToId":null,"ts":' +
    NOW +
    '}},"constructor":{"c1":{"text":"two","replyToId":null,"ts":' +
    NOW +
    '}}}'
  const loaded = loadDrafts(fakeStorage({ [DRAFTS_KEY]: json }), NOW)
  assert.equal(Object.getPrototypeOf(loaded), Object.prototype)
  assert.deepEqual(Object.keys(loaded), ['__proto__', 'constructor'])
  assert.deepEqual(Object.getOwnPropertyDescriptor(loaded, '__proto__').value, {
    c1: draft('one', NOW)
  })

  const t = setup(fakeStorage({ [DRAFTS_KEY]: json }))
  for (const scope of PROTOTYPE_NAMES) {
    t.store.setScope(scope)
    assert.doesNotThrow(() => t.store.setText('c1', `typed in ${scope}`))
    t.store.setReply('c1', '5')
    assert.deepEqual(t.store.get('c1'), draft(`typed in ${scope}`, NOW, '5'))
  }
  t.store.flush()

  const restarted = setup(t.storage)
  for (const scope of PROTOTYPE_NAMES) {
    restarted.store.setScope(scope)
    assert.deepEqual(restarted.store.get('c1'), draft(`typed in ${scope}`, NOW, '5'))
  }
  assertPrototypeClean()
})

test('a scope stored under __proto__ does not stand in for other scopes', () => {
  const json = '{"__proto__":{"s":{"text":"t","replyToId":null,"ts":' + NOW + '}}}'
  const t = setup(fakeStorage({ [DRAFTS_KEY]: json }))
  t.store.setScope('s')
  assert.equal(t.store.get('c1'), null)
  assert.equal(t.store.get('text'), null)
  assert.doesNotThrow(() => t.store.setText('c1', 'fine'))
  t.store.flush()
  assert.deepEqual(Object.keys(t.stored()), ['__proto__', 's'])
  assert.equal(t.stored().s.c1.text, 'fine')
  assertPrototypeClean()
})

test('__proto__ and other prototype names as channel ids are ordinary channels', () => {
  const json =
    '{"a":{"__proto__":{"text":"proto","replyToId":"9","ts":' +
    NOW +
    '},"constructor":{"text":"ctor","replyToId":null,"ts":' +
    NOW +
    '}}}'
  const t = setup(fakeStorage({ [DRAFTS_KEY]: json }))
  t.store.setScope('a')
  assert.deepEqual(t.store.get('__proto__'), draft('proto', NOW, '9'))
  assert.deepEqual(t.store.get('constructor'), draft('ctor', NOW))
  assert.equal(t.store.get('toString'), null)
  t.advance(1000)
  assert.doesNotThrow(() => t.store.setText('__proto__', 'proto, edited'))
  assert.equal(t.store.get('__proto__').replyToId, '9')
  t.store.setText('toString', 'a new one')
  t.store.clear('constructor')
  assert.equal(t.store.get('constructor'), null)

  const restarted = setup(t.storage)
  restarted.advance(1000)
  restarted.store.setScope('a')
  assert.deepEqual(restarted.store.get('__proto__'), draft('proto, edited', NOW + 1000, '9'))
  assert.deepEqual(restarted.store.get('toString'), draft('a new one', NOW + 1000))
  assert.equal(restarted.store.get('constructor'), null)
  assertPrototypeClean()
})

test('a ninth scope evicts the one whose newest draft is oldest', () => {
  const all = {}
  for (let i = 0; i < MAX_SCOPES; i++) {
    all[`s${i}`] = { c: draft('t', NOW - (i + 1) * DAY), d: draft('t', NOW - 20 * DAY) }
  }
  const storage = fakeStorage({ [DRAFTS_KEY]: JSON.stringify(all) })
  saveDrafts(storage, 'ninth', { c: draft('t', NOW) }, NOW)
  const stored = JSON.parse(storage.items.get(DRAFTS_KEY))
  assert.equal(Object.keys(stored).length, MAX_SCOPES)
  assert.ok(stored.ninth)
  // s7's newest draft is 8 days old, the stalest of the eight.
  assert.equal(stored.s7, undefined)
  assert.ok(stored.s0)
})

test('broken JSON, an array and wrong shapes load as empty', () => {
  const load = (value) => loadDrafts(fakeStorage({ [DRAFTS_KEY]: value }), NOW)
  assert.deepEqual(load('{not json'), {})
  assert.deepEqual(load('[1,2]'), {})
  assert.deepEqual(load('null'), {})
  assert.deepEqual(load('"text"'), {})
  assert.deepEqual(load(JSON.stringify({ a: [draft('t', NOW)] })), {})
  assert.deepEqual(
    load(
      JSON.stringify({
        a: {
          noText: { replyToId: null, ts: NOW },
          numberText: { text: 5, replyToId: null, ts: NOW },
          badReply: { text: 't', replyToId: {}, ts: NOW },
          noTs: { text: 't', replyToId: null },
          stringTs: { text: 't', replyToId: null, ts: 'yesterday' },
          ok: draft('fine', NOW)
        }
      })
    ),
    { a: { ok: draft('fine', NOW) } }
  )
  assert.deepEqual(loadDrafts(fakeStorage(), NOW), {})
})

test('a throwing setItem does not throw out and memory keeps the draft', () => {
  const storage = fakeStorage()
  storage.setItem = () => {
    throw new Error('QuotaExceededError')
  }
  assert.doesNotThrow(() => saveDrafts(storage, 'a', { c1: draft('t', NOW) }, NOW))

  const t = setup(storage)
  t.store.setScope('a')
  t.store.setText('c1', 'kept anyway')
  assert.doesNotThrow(() => t.store.flush())
  assert.equal(t.store.get('c1').text, 'kept anyway')
  // A throwing getItem is the same.
  storage.getItem = () => {
    throw new Error('SecurityError')
  }
  assert.deepEqual(loadDrafts(storage, NOW), {})
})

test('a null scope never touches storage and keeps drafts in memory only', () => {
  const t = setup()
  t.store.setScope(null)
  t.store.setText('c1', 'memory only')
  t.store.setReply('c1', '9')
  t.store.clear('c2')
  t.store.flush()
  t.fireTimers()
  assert.equal(t.storage.reads, 0)
  assert.equal(t.storage.writes, 0)
  assert.equal(t.store.get('c1').text, 'memory only')
  // Choosing a scope starts from what that scope stored, not from memory.
  t.store.setScope('a')
  assert.equal(t.store.get('c1'), null)
  // Leaving it empties memory.
  t.store.setText('c1', 'scoped')
  t.store.setScope(null)
  assert.equal(t.store.get('c1'), null)
})

test('removing a channel draft leaves the others, and clearing writes at once', () => {
  const start = { c1: draft('one', NOW), c2: draft('two', NOW) }
  assert.deepEqual(removeDraft(start, 'c1'), { c2: draft('two', NOW) })
  assert.equal(removeDraft(start, 'missing'), start)

  const t = setup()
  t.store.setScope('a')
  t.store.setText('c1', 'one')
  t.store.setText('c2', 'two')
  t.fireTimers()
  const writes = t.storage.writes
  t.store.clear('c1')
  assert.equal(t.storage.writes, writes + 1)
  assert.deepEqual(Object.keys(t.stored().a), ['c2'])
})

test('a reply target is kept with the text and cleared on its own', () => {
  const t = setup()
  t.store.setScope('a')
  t.store.setText('c1', 'about that')
  t.store.setReply('c1', '777')
  assert.deepEqual(t.store.get('c1'), draft('about that', NOW, '777'))
  t.advance(1000)
  t.store.setText('c1', 'about that, again')
  assert.equal(t.store.get('c1').replyToId, '777')
  t.store.setReply('c1', null)
  assert.deepEqual(t.store.get('c1'), draft('about that, again', NOW + 1000))
  t.store.setText('c1', '')
  assert.equal(t.store.get('c1'), null)
})

test('a pending write goes out when a scope is left', () => {
  const t = setup()
  t.store.setScope('a')
  t.store.setText('c1', 'unsaved')
  t.store.setScope('b')
  assert.equal(t.stored().a.c1.text, 'unsaved')
  assert.deepEqual(t.pendingDelays(), [])
})

test('inputs are not mutated', () => {
  const drafts = Object.freeze({ c1: Object.freeze(draft('one', NOW - 5)) })
  putDraft(drafts, 'c2', { text: 'two' }, NOW)
  putDraft(drafts, 'c1', { text: '' }, NOW)
  removeDraft(drafts, 'c1')
  boundDrafts(drafts)
  const all = Object.freeze({ a: drafts })
  boundScopes(all)
  assert.deepEqual(drafts, { c1: draft('one', NOW - 5) })
})
