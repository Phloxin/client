import assert from 'node:assert/strict'
import test from 'node:test'

import { Schema } from '@tiptap/pm/model'

import {
  EVERYONE_MATCH,
  findMentionMatch,
  MAX_MENTION_MATCHES,
  MENTION_SUGGESTION,
  mentionMatches
} from './mentionQuery.js'
import { mentionIds, parseMarked, schema, show, stateFrom, type } from './testkit.mjs'
import { EVERYONE_ID } from './wire.js'

const roster = (...names) => names.map((name, i) => ({ id: String(i + 1), name }))
const ids = (matches) => matches.map((c) => c.id)

test('@everyone is offered first, with the id its node carries', () => {
  const matches = mentionMatches('', roster('ann', 'bob'))
  assert.equal(matches[0], EVERYONE_MATCH)
  assert.equal(EVERYONE_MATCH.id, EVERYONE_ID)
  assert.deepEqual(ids(matches), [EVERYONE_ID, '1', '2'])
})

test('@everyone is offered while the query is part of "everyone", in any case', () => {
  for (const q of ['', 'e', 'ev', 'ERY', 'one', 'everyone', 'Everyone']) {
    assert.equal(mentionMatches(q, [])[0], EVERYONE_MATCH, q)
  }
  for (const q of ['everyones', 'x', 'evr']) {
    assert.deepEqual(mentionMatches(q, []), [], q)
  }
})

test('names match by case-insensitive substring, in roster order', () => {
  const r = roster('Alice', 'bob', 'MALLORY', 'carol')
  assert.deepEqual(ids(mentionMatches('al', r)), ['1', '3'])
  assert.deepEqual(ids(mentionMatches('O', r)), [EVERYONE_ID, '2', '3', '4'])
  assert.deepEqual(ids(mentionMatches('zzz', r)), [])
})

test('the list stops at 8, @everyone counted', () => {
  assert.equal(MAX_MENTION_MATCHES, 8)
  const r = roster(...Array.from({ length: 20 }, (_, i) => `user${i}`))
  assert.deepEqual(ids(mentionMatches('', r)), [EVERYONE_ID, '1', '2', '3', '4', '5', '6', '7'])
  assert.deepEqual(ids(mentionMatches('user', r)), ['1', '2', '3', '4', '5', '6', '7', '8'])
})

test('entries without a name are skipped; a missing roster is an empty one', () => {
  const r = [{ id: '1' }, { id: '2', name: null }, { id: '3', name: 'zed' }]
  assert.deepEqual(ids(mentionMatches('z', r)), ['3'])
  assert.deepEqual(ids(mentionMatches('e', undefined)), [EVERYONE_ID])
})

test('a query matching names that prefix each other lists both', () => {
  assert.deepEqual(ids(mentionMatches('tim', roster('timothy', 'tim'))), ['1', '2'])
})

test('same-named roster entries are listed separately by id', () => {
  const r = [
    { id: '10', name: 'sam' },
    { id: '11', name: 'sam' }
  ]
  assert.deepEqual(ids(mentionMatches('sam', r)), ['10', '11'])
})

test('names with regex characters or spaces are matched as plain strings', () => {
  const r = roster('a.b', 'c++', 'Mary Ann', '(x)|[y]$\\', '.*')
  assert.deepEqual(ids(mentionMatches('a', r)), ['1', '3'])
  assert.deepEqual(ids(mentionMatches('+', r)), ['2'])
  assert.deepEqual(ids(mentionMatches('y a', r)), ['3'])
  assert.deepEqual(ids(mentionMatches('.', r)), ['1', '5'])
  assert.deepEqual(ids(mentionMatches('(', r)), ['4'])
  assert.deepEqual(ids(mentionMatches('\\', r)), ['4'])
})

test('the shared suggestion options use @ and our matcher', () => {
  assert.equal(MENTION_SUGGESTION.char, '@')
  assert.equal(MENTION_SUGGESTION.findSuggestionMatch, findMentionMatch)
})

test('non-ASCII names match by case-insensitive substring', () => {
  const r = roster('Zoë', 'Ωmega', '中文名')
  assert.deepEqual(ids(mentionMatches('ZOË', r)), ['1'])
  assert.deepEqual(ids(mentionMatches('ωme', r)), ['2'])
  assert.deepEqual(ids(mentionMatches('中文', r)), ['3'])
})

// `@` at the start of a line or after whitespace, then everything up to the
// caret that is not whitespace or another `@`. A mention node before the `@`
// is neither whitespace nor a line start. Expected: the query,
// or null.
const QUERY_CASES = [
  ['@ at the start', '@‸', ''],
  ['query at the start', '@bo‸', 'bo'],
  ['after a space', 'hi @bo‸', 'bo'],
  ['after a newline', 'hi\n@bo‸', 'bo'],
  ['after a tab', 'a\t@bo‸', 'bo'],
  ['after a no-break space', 'a\u00a0@bo‸', 'bo'],
  ['digits and _', '@b_1‸', 'b_1'],
  ['not mid-word', 'a@b‸', null],
  ['not after another @', '@@bo‸', null],
  ['ends at a space', '@bo ‸', null],
  ['a dot is part of the query', '@bob.‸', 'bob.'],
  ['a hyphen is part of the query', '@e2e-2‸', 'e2e-2'],
  ['non-ASCII letters', '@Zoë‸', 'Zoë'],
  ['text after the caret is not part of it', '@bo‸ more', 'bo'],
  ['caret mid-word: the part before the caret', '@bo‸b', 'bo'],
  ['caret moved away to later text', '@bob hello‸', null],
  ['caret moved before the @', '‸@bob', null],
  ['caret on the next line', '@bo\n‸', null],
  ['directly after a mention node', '<@1>@bo‸', null],
  ['after a mention node and a space', '<@1> @bo‸', 'bo'],
  ['after an emoji', '😀@bo‸', null],
  // Other scripts, emoji and combining marks.
  ['letters of other scripts', 'hi @中文‸', '中文'],
  ['Greek, and digits of other scripts', '@Ωμ٣‸', 'Ωμ٣'],
  ['letters outside the BMP', '@𝒜b‸', '𝒜b'],
  ['an emoji is part of the query', '@bo😀‸', 'bo😀'],
  ['after a mention node, a space and a tab', '<@1> \t@x‸', 'x'],
  ['on a line after one that ends in a mention node', '<@1>\n@x‸', 'x'],
  // A decomposed accent (e + U+0308) reads the same as the precomposed form.
  ['a decomposed accent', '@Zoë‸', 'Zoë'],
  ['text after a decomposed accent', '@Zoëy‸', 'Zoëy'],
  ['a combining mark straight after the @', '@́a‸', '́a'],
  ['marks of other scripts', '@हिन्दी‸', 'हिन्दी'],
  ['a second @ ends it', '@bo@‸', null]
]

const query = (marked) => {
  const match = findMentionMatch({ $position: stateFrom(marked).selection.$from })
  return match ? match.query : null
}

// The table is pinned to the rule itself over the text before the caret, with
// a mention read as `@name`.
test('the expected queries are the rule applied to the text before the caret', () => {
  for (const [label, marked, expected] of QUERY_CASES) {
    const { wire, head } = parseMarked(marked)
    const before = wire.slice(0, head).replace(/<@\d+>/g, '@alice')
    const m = before.match(/(?:^|\s)@([^\s@]*)$/u)
    assert.equal(m ? m[1] : null, expected, label)
  }
})

for (const [label, marked, expected] of QUERY_CASES) {
  test(`${label}`, () => {
    assert.equal(query(marked), expected)
  })
}

test('the match covers exactly the typed @query, ending at the caret', () => {
  const state = stateFrom('<@1> hi @bo‸b')
  const match = findMentionMatch({ $position: state.selection.$from })
  assert.equal(state.doc.textBetween(match.range.from, match.range.to), '@bo')
  assert.equal(match.range.to, state.selection.from)
  assert.equal(match.text, '@bo')
})

test('called with the options Suggestion passes, only the position counts', () => {
  const $position = stateFrom('a @bo‸').selection.$from
  const config = {
    char: '@',
    allowSpaces: true,
    allowToIncludeChar: true,
    allowedPrefixes: null,
    startOfLine: true,
    $position
  }
  assert.deepEqual(findMentionMatch(config), findMentionMatch({ $position }))
})

test('the query follows typing, and ends when a typed @everyone becomes its pill', () => {
  let state = stateFrom('hi ‸')
  const seen = []
  for (const ch of '@everyone') {
    state = type(state, ch)
    seen.push(query(show(state)))
  }
  assert.deepEqual(seen, ['', 'e', 'ev', 'eve', 'ever', 'every', 'everyo', 'everyon', null])
  assert.deepEqual(mentionIds(state.doc), [EVERYONE_ID])
})

test('the matcher keeps the stock check: no query where a mention cannot go', () => {
  const plain = new Schema({
    nodes: schema.spec.nodes.addToEnd('plain', { content: 'text*', group: 'block' })
  })
  const { doc, paragraph } = plain.nodes
  const inPlain = doc.create(null, [plain.nodes.plain.create(null, plain.text('@bo'))])
  assert.equal(findMentionMatch({ $position: inPlain.resolve(4) }), null)
  const inParagraph = doc.create(null, [paragraph.create(null, plain.text('@bo'))])
  assert.equal(findMentionMatch({ $position: inParagraph.resolve(4) }).query, 'bo')
})
