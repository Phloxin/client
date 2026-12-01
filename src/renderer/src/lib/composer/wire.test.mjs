import assert from 'node:assert/strict'
import test from 'node:test'

import { Schema } from '@tiptap/pm/model'

import { mentionName } from './mentionQuery.js'
import { mentionIds, schema, stateFrom, type } from './testkit.mjs'
import {
  EVERYONE_ID,
  fromWire,
  isBlank,
  isEmptyDoc,
  normalizeLineEndings,
  sameWire,
  toWire
} from './wire.js'

const doc = (text) => fromWire(text, schema)
const roundTrip = (text) => toWire(doc(text))

// The document as a readable list: paragraphs of text runs and [id] mentions.
function outline(d) {
  const lines = []
  d.forEach((para) => {
    const parts = []
    para.forEach((node) => parts.push(node.isText ? node.text : `[${node.attrs.id}]`))
    lines.push(parts)
  })
  return lines
}

test('toWire joins lines with \\n and writes mentions as their tokens', () => {
  const { mention, paragraph } = schema.nodes
  const d = schema.nodes.doc.create(null, [
    paragraph.create(null, [schema.text('hi '), mention.create({ id: '42' })]),
    paragraph.create(null, [mention.create({ id: EVERYONE_ID }), schema.text(' look')])
  ])
  assert.equal(toWire(d), 'hi <@42>\n@everyone look')
})

test('fromWire makes <@digits> a mention node and leaves everything else as text', () => {
  assert.deepEqual(outline(doc('a <@1> b <@22>')), [['a ', '[1]', ' b ', '[22]']])
  for (const text of [
    '<@>',
    '<@abc>',
    '<@ 1>',
    '<@1 >',
    '<@-1>',
    '<@1',
    '@1>',
    '<1>',
    '<@everyone>'
  ]) {
    assert.deepEqual(outline(doc(text)), [[text]], text)
  }
})

test('fromWire keeps the id string exactly: leading zeros, very long ids', () => {
  assert.deepEqual(mentionIds(doc('<@007>')), ['007'])
  const long = '9'.repeat(40)
  assert.deepEqual(mentionIds(doc(`<@${long}>`)), [long])
  assert.equal(roundTrip(`<@007> <@${long}>`), `<@007> <@${long}>`)
})

test('adjacent tokens become adjacent nodes and round-trip', () => {
  assert.deepEqual(outline(doc('<@1><@2>')), [['[1]', '[2]']])
  assert.equal(roundTrip('<@1><@2>'), '<@1><@2>')
  assert.equal(roundTrip('<@1>\n<@2>'), '<@1>\n<@2>')
})

test('every mention node carries no label, so the shown name always comes from the roster', () => {
  doc('<@1> @everyone').descendants((node) => {
    if (node.type.name === 'mention') assert.equal(node.attrs.label, null)
  })
})

test('text ending in newlines keeps its empty last lines', () => {
  for (const [text, lines] of [
    ['a\n', 2],
    ['a\n\n', 3],
    ['a\n\n\n', 4],
    ['\n', 2],
    ['\n\n', 3],
    ['<@1>\n', 2],
    ['@everyone\n\n', 3],
    [' \n', 2]
  ]) {
    const d = doc(text)
    assert.equal(d.childCount, lines, JSON.stringify(text))
    assert.equal(d.lastChild.childCount, 0, `${JSON.stringify(text)} last line is empty`)
    assert.equal(toWire(d), text, JSON.stringify(text))
  }
})

test('leading and inner blank lines survive too', () => {
  for (const text of ['\na', '\n\na', 'a\n\nb', 'a\n\n\n\nb\n']) {
    assert.equal(roundTrip(text), text, JSON.stringify(text))
  }
})

test('the empty string is one empty line', () => {
  const d = doc('')
  assert.equal(d.childCount, 1)
  assert.equal(d.firstChild.childCount, 0)
  assert.equal(toWire(d), '')
})

test('line endings: \\r\\n and lone \\r become \\n, nothing else changes', () => {
  assert.equal(normalizeLineEndings('a\r\nb\rc\nd\r\n\r\n'), 'a\nb\nc\nd\n\n')
  assert.equal(roundTrip('a\r\nb\r\n'), 'a\nb\n')
  assert.equal(roundTrip('a\rb'), 'a\nb')
  assert.equal(roundTrip('a\r\n\r\nb'), 'a\n\nb')
  // Other separators are text, not line breaks.
  assert.equal(doc('a\u2028b').childCount, 1)
  assert.equal(doc('a\u0085b').childCount, 1)
})

test('standalone @everyone becomes the node at start, end, between spaces or newlines', () => {
  for (const text of [
    '@everyone',
    '@everyone hi',
    'hi @everyone',
    'a @everyone b',
    'a\n@everyone\nb',
    '@everyone\n',
    '\n@everyone',
    '\t@everyone\t',
    '  @everyone  ',
    '<@1> @everyone',
    '@everyone <@1>',
    '@everyone @everyone'
  ]) {
    const ids = mentionIds(doc(text)).filter((id) => id === EVERYONE_ID)
    const expected = text.split(/\p{White_Space}+/u).filter((t) => t === '@everyone').length
    assert.equal(ids.length, expected, JSON.stringify(text))
    assert.ok(expected > 0)
    assert.equal(roundTrip(text), text, JSON.stringify(text))
  }
})

test('@everyone glued to anything else stays text', () => {
  for (const text of [
    'x@everyone',
    '@everyone!',
    '@everyones',
    '@everyone,',
    '(@everyone)',
    '**@everyone**',
    '`@everyone`',
    '@Everyone',
    '@EVERYONE',
    '@everyone@everyone',
    '<@1>@everyone',
    '@everyone<@1>',
    '@@everyone',
    '@everyone.'
  ]) {
    assert.deepEqual(
      mentionIds(doc(text)).filter((id) => id === EVERYONE_ID),
      [],
      JSON.stringify(text)
    )
    assert.equal(roundTrip(text), text, JSON.stringify(text))
  }
})

test('the token boundary is the server’s whitespace (Unicode White_Space), not JS \\s', () => {
  // The server pings on Rust split_whitespace tokens. U+0085 is White_Space but
  // not \s; U+FEFF is \s but not White_Space.
  for (const ws of [
    ' ',
    '\t',
    '\u00a0',
    '\u2003',
    '\u3000',
    '\u2028',
    '\u000b',
    '\u000c',
    '\u0085'
  ]) {
    const text = `a${ws}@everyone${ws}b`
    assert.deepEqual(mentionIds(doc(text)), [EVERYONE_ID], `U+${ws.codePointAt(0).toString(16)}`)
    assert.equal(roundTrip(text), text)
  }
  for (const text of ['a\ufeff@everyone', '@everyone\ufeff', '@everyone\u200b']) {
    assert.deepEqual(mentionIds(doc(text)), [], JSON.stringify(text))
  }
})

test('a mention of a user missing from the roster keeps its id and reads as unknown', () => {
  const original = 'ping <@999> about it'
  const d = doc(original)
  assert.deepEqual(mentionIds(d), ['999'])
  const roster = new Map([['1', 'alice']])
  assert.equal(
    mentionName('999', (id) => roster.get(id)),
    'unknown'
  )
  assert.equal(
    mentionName('1', (id) => roster.get(id)),
    'alice'
  )
  assert.equal(
    mentionName(EVERYONE_ID, (id) => roster.get(id)),
    'everyone'
  )
  // Opened and saved without a change: the same text, so no edit is issued.
  assert.equal(sameWire(original, toWire(d)), true)
})

test('an unknown mention survives load, an edit elsewhere, and save', () => {
  const original = 'ping <@999> about it'
  const edited = type(stateFrom(`${original}‸`), ' today')
  assert.equal(toWire(edited.doc), 'ping <@999> about it today')
  assert.deepEqual(mentionIds(edited.doc), ['999'])
})

test('empty and whitespace-only documents are blank; a lone mention is not', () => {
  for (const text of ['', ' ', '   ', '\n', '\n\n\n', '\t', ' \n \t\n', '\u00a0', '\u3000']) {
    assert.equal(isBlank(doc(text)), true, JSON.stringify(text))
  }
  for (const text of ['x', ' x ', '\n.\n', '<@1>', ' <@1> ', '@everyone', '\n@everyone\n']) {
    assert.equal(isBlank(doc(text)), false, JSON.stringify(text))
  }
})

test('only a document with no content at all is empty', () => {
  assert.equal(isEmptyDoc(doc('')), true)
  for (const text of [' ', '\n', '<@1>', 'x']) {
    assert.equal(isEmptyDoc(doc(text)), false, JSON.stringify(text))
  }
})

test('an edit compares as the wire text, trimmed and with line endings normalised', () => {
  const original = 'hi <@1>\nthere'
  assert.equal(sameWire(original, toWire(doc(original))), true)
  assert.equal(sameWire(original, '  hi <@1>\nthere \n'), true)
  assert.equal(sameWire(`\n ${original}\t\n`, original), true)
  assert.equal(sameWire('hi <@1>\r\nthere', 'hi <@1>\nthere'), true)
  assert.equal(sameWire('hi <@1>\r\nthere\r\n', 'hi <@1>\nthere'), true)
  assert.equal(sameWire(original, 'hi <@1>\nthere!'), false)
  // Same shown name, different user: today's name-based compare missed this.
  assert.equal(sameWire(original, 'hi <@2>\nthere'), false)
  // A picked mention and the same name typed out are different messages.
  assert.equal(sameWire('hi <@1>', 'hi @alice'), false)
  assert.equal(sameWire('a  b', 'a b'), false)
})

test('multi-code-point emoji round-trip untouched', () => {
  for (const e of ['👨‍👩‍👧‍👦', '🏳️‍🌈', '🇯🇵', '👍🏽', '🧑🏿‍🚀', '1️⃣', '❤️', '🫱🏼‍🫲🏿']) {
    for (const text of [
      e,
      `${e}${e}`,
      `a${e}b`,
      `${e} @everyone ${e}`,
      `<@1>${e}<@2>`,
      `${e}\n${e}`
    ]) {
      assert.equal(roundTrip(text), text, text)
    }
  }
})

test('a later inline node without a wire form fails loudly instead of vanishing on send', () => {
  const wider = new Schema({
    nodes: schema.spec.nodes.addToEnd('customEmoji', { inline: true, group: 'inline', atom: true })
  })
  const d = wider.nodes.doc.create(null, [
    wider.nodes.paragraph.create(null, [wider.text('a'), wider.nodes.customEmoji.create()])
  ])
  assert.throws(() => toWire(d), /customEmoji/)
})

// Over generated strings: toWire(fromWire(t)) === t once line
// endings are normalised, the document is a fixed point, and the @everyone
// nodes are exactly the server's pinging tokens.
// prettier-ignore
const PIECES = [
  'a', 'b', 'Z', '0', '7', '42', ' ', ' ', '  ', '\t', '\n', '\n', '\r\n', '\r',
  '@', '@', '<', '>', '<@', '<@1>', '<@123>', '<@007>', '<@>', '<@x>', '@everyone',
  '@everyone', '@everyones', 'x@everyone', '@every', 'one', '*', '**', '_', '__', '`',
  '~~', '\\', '!', '.', ',', '(', ')', '\u00a0', '\u0085', '\ufeff', '\u200b', '\u2028',
  'é', 'ß', '中', '😀', '👨‍👩‍👧', '🇯🇵', '👍🏽', '́'
]

function mulberry32(seed) {
  return () => {
    seed = (seed + 0x6d2b79f5) | 0
    let t = Math.imul(seed ^ (seed >>> 15), 1 | seed)
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296
  }
}

function generated(count, seed) {
  const rand = mulberry32(seed)
  const out = []
  for (let i = 0; i < count; i++) {
    let s = ''
    const n = Math.floor(rand() * 24)
    for (let j = 0; j < n; j++) s += PIECES[Math.floor(rand() * PIECES.length)]
    out.push(s)
  }
  return out
}

test('toWire(fromWire(t)) === t over generated strings', () => {
  for (const t of generated(5000, 0x5eed)) {
    assert.equal(roundTrip(t), normalizeLineEndings(t), JSON.stringify(t))
  }
})

test('the parsed document is a fixed point of wire → document', () => {
  for (const t of generated(2000, 0xc0ffee)) {
    const d = doc(t)
    assert.ok(doc(toWire(d)).eq(d), JSON.stringify(t))
  }
})

test('@everyone nodes equal the server’s whitespace tokens over generated strings', () => {
  for (const t of generated(5000, 0xe7e7)) {
    const nodes = mentionIds(doc(t)).filter((id) => id === EVERYONE_ID).length
    const tokens = t.split(/\p{White_Space}+/u).filter((tok) => tok === '@everyone').length
    assert.equal(nodes, tokens, JSON.stringify(t))
  }
})

test('a document has one line per \\n of the normalised text', () => {
  for (const t of generated(2000, 0x11)) {
    assert.equal(doc(t).childCount, normalizeLineEndings(t).split('\n').length, JSON.stringify(t))
  }
})
