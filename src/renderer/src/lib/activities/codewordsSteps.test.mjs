// Codewords' steps.js (activities/ui/codewords/steps.js), a plain bundle script with no DOM,
// loaded through node:vm. Snapshots are built by hand in the shape of the server's View
// (codewords.rs), with 1 and 2 on red, 3 and 4 on blue and 9 watching.
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import test from 'node:test'
import vm from 'node:vm'

const code = readFileSync(
  new URL('../../activities/ui/codewords/steps.js', import.meta.url),
  'utf8'
)
const context = {}
context.window = context
vm.createContext(context)
vm.runInContext(code, context)
const { busy, sounds, COVER_MS } = context.cwsteps

// Arrays from the vm's realm, compared by value.
const plain = (v) => JSON.parse(JSON.stringify(v))

const TEAMS = {
  red: { spymaster: '1', operatives: ['2'] },
  blue: { spymaster: '3', operatives: ['4'] }
}
const WORDS = Array.from({ length: 25 }, (_, i) => `WORD${i}`)

const card = (word, revealed = false) => ({
  word,
  kind: revealed ? 'bystander' : null,
  revealed,
  revealed_by: revealed ? '2' : null,
  marks: []
})
const entry = (team, clue = null) => ({
  team,
  spymaster: clue ? (team === 'red' ? '1' : '3') : null,
  clue,
  guesses: [],
  ended: null
})

function view({
  status = { kind: 'playing' },
  teams = TEAMS,
  words = WORDS,
  revealed = [],
  log = [entry('red')]
} = {}) {
  return {
    status,
    leader: '1',
    timer_s: null,
    teams,
    game: words && {
      first: 'red',
      cards: words.map((w, i) => card(w, revealed.includes(i))),
      remaining: { red: 9, blue: 8 },
      turn: status.kind === 'playing' ? { team: 'red', phase: 'clue', clue: null } : null,
      log
    },
    you: { team: null, saw_key: false },
    wins: {}
  }
}
const lobby = () => ({ ...view(), status: { kind: 'waiting' }, game: null })

test('a seated client is busy only while a game is being played', () => {
  for (const id of ['1', '2', '3', '4']) assert.equal(busy(view(), id), true, id)
  assert.equal(busy(view(), 9), false)
  assert.equal(busy(view(), '9'), false)
  // Ids compare as text, whatever type they come as.
  assert.equal(busy(view(), 2), true)
  assert.equal(busy(lobby(), '1'), false)
  assert.equal(
    busy(view({ status: { kind: 'over', winner: 'red', reason: 'agents' } }), '1'),
    false
  )
  assert.equal(busy(view(), null), false)
  assert.equal(busy(null, '1'), false)
})

test('a client who stood up mid-game is not busy', () => {
  const teams = { red: { spymaster: null, operatives: ['2'] }, blue: TEAMS.blue }
  assert.equal(busy(view({ teams }), '1'), false)
  assert.equal(busy(view({ teams }), '2'), true)
})

test('the first snapshot plays nothing', () => {
  assert.deepEqual(plain(sounds(null, view())), [])
  assert.deepEqual(plain(sounds(null, lobby())), [])
})

test('a new board shuffles, from the lobby and from a finished game', () => {
  assert.deepEqual(plain(sounds(lobby(), view())), [['shuffle', 0]])
  const over = view({ status: { kind: 'over', winner: 'red', reason: 'agents' }, revealed: [1] })
  const next = view({ words: WORDS.map((w) => `${w}X`) })
  assert.deepEqual(plain(sounds(over, next)), [['shuffle', 0]])
})

test('a board going away or staying the same plays nothing', () => {
  assert.deepEqual(plain(sounds(view(), lobby())), [])
  assert.deepEqual(plain(sounds(lobby(), lobby())), [])
  assert.deepEqual(plain(sounds(view(), view())), [])
})

test('a card turned over is placed when its cover lands', () => {
  assert.equal(COVER_MS, 360)
  const log = [entry('red', { word: 'SEA', count: 2 })]
  assert.deepEqual(plain(sounds(view({ log }), view({ log, revealed: [7] }))), [['place', 360]])
  // Two at once are one sound, and a card revealed before is not placed again.
  assert.deepEqual(
    plain(sounds(view({ log, revealed: [7] }), view({ log, revealed: [7, 8, 9] }))),
    [['place', 360]]
  )
  // The last card of a game is placed too.
  const over = view({
    log,
    revealed: [7],
    status: { kind: 'over', winner: 'blue', reason: 'assassin' }
  })
  assert.deepEqual(plain(sounds(view({ log }), over)), [['place', 360]])
})

test('a clue slides in, once', () => {
  const before = view({ log: [entry('red')] })
  const after = view({ log: [entry('red', { word: 'sea', count: null })] })
  assert.deepEqual(plain(sounds(before, after)), [['slide', 0]])
  assert.deepEqual(plain(sounds(after, after)), [])
  // A turn that timed out with no clue and the next one opening play nothing.
  const timedOut = view({
    log: [{ ...entry('red'), ended: 'timeout' }, entry('blue')]
  })
  assert.deepEqual(plain(sounds(before, timedOut)), [])
})

test('a clue missed between two snapshots still slides in', () => {
  const before = view({ log: [entry('red')] })
  const after = view({
    log: [{ ...entry('red'), ended: 'timeout' }, entry('blue', { word: 'MOON', count: 1 })]
  })
  assert.deepEqual(plain(sounds(before, after)), [['slide', 0]])
})

test('a guess that ends the turn places the card and slides nothing', () => {
  const log = [entry('red', { word: 'SEA', count: 2 })]
  const after = view({
    revealed: [3],
    log: [{ ...log[0], ended: 'miss' }, entry('blue')]
  })
  assert.deepEqual(plain(sounds(view({ log }), after)), [['place', 360]])
})
