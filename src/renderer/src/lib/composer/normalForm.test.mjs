import assert from 'node:assert/strict'
import test from 'node:test'

import { AllSelection, TextSelection } from '@tiptap/pm/state'
import { redo, undo, undoDepth } from '@tiptap/pm/history'

import {
  deleteMentionBackward,
  deleteMentionForward,
  insertMention,
  insertText,
  splitLine,
  toggleMarker
} from './commands.js'
import { normalFormKey, normalFormTransaction } from './normalForm.js'
import {
  isNormal,
  mentionIds,
  posAtWireOffset,
  redoOnce,
  run,
  schema,
  show,
  stateFrom,
  stateOf,
  tick,
  type,
  undoOnce
} from './testkit.mjs'
import { EVERYONE_ID, fromWire, toWire } from './wire.js'

const { doc: docType, paragraph, mention } = schema.nodes
const t = (text) => schema.text(text)
const m = (id, attrs = {}) => mention.create({ id, ...attrs })
const line = (...content) => paragraph.create(null, content)
const doc = (...lines) => docType.create(null, lines)

const normalized = (state) => {
  const tr = normalFormTransaction(state)
  return tr ? state.apply(tr) : state
}

const nodeBeforeCaret = (state) => state.selection.$from.nodeBefore?.type.name ?? null

const backspaceChar = (state) =>
  state.apply(state.tr.delete(state.selection.from - 1, state.selection.from).setTime(tick()))

// ── Forming and breaking mention nodes ──────────────────────────────────────

test('a typed standalone @everyone becomes its pill, caret after it', () => {
  const state = type(stateFrom('hi ‸'), '@everyone')
  assert.deepEqual(mentionIds(state.doc), [EVERYONE_ID])
  assert.equal(show(state), 'hi @everyone‸')
  assert.equal(nodeBeforeCaret(state), 'mention')
  assert.ok(isNormal(state.doc))
})

test('a typed <@123> becomes a mention node, caret after it', () => {
  const state = type(stateFrom('see ‸'), '<@123>')
  assert.deepEqual(mentionIds(state.doc), ['123'])
  assert.equal(show(state), 'see <@123>‸')
  assert.equal(nodeBeforeCaret(state), 'mention')
})

test('a pill that formed goes back to text when the token keeps growing', () => {
  const state = type(stateFrom('‸'), '@everyones')
  assert.deepEqual(mentionIds(state.doc), [])
  assert.equal(show(state), '@everyones‸')
})

test('text typed against an @everyone pill turns it back into text', () => {
  const after = type(stateFrom('@everyone‸'), '!')
  assert.deepEqual(mentionIds(after.doc), [])
  assert.equal(show(after), '@everyone!‸')
  const before = type(stateFrom('a ‸@everyone b'), 'x')
  assert.deepEqual(mentionIds(before.doc), [])
  assert.equal(show(before), 'a x‸@everyone b')
})

test('deleting what glued @everyone to its neighbour makes it a pill again', () => {
  const state = backspaceChar(stateFrom('x‸@everyone'))
  assert.deepEqual(mentionIds(state.doc), [EVERYONE_ID])
  assert.equal(show(state), '‸@everyone')
  assert.equal(state.selection.$from.nodeAfter.type.name, 'mention')
})

test('<@id> pills ignore their neighbours; only @everyone needs a boundary', () => {
  const state = type(stateFrom('<@1>‸'), 'x')
  assert.deepEqual(mentionIds(state.doc), ['1'])
  assert.equal(show(state), '<@1>x‸')
})

test('a pasted token becomes its node', () => {
  const state = run(stateFrom('hi ‸'), insertText('<@5> and @everyone\n<@6>'))
  assert.deepEqual(mentionIds(state.doc), ['5', EVERYONE_ID, '6'])
  assert.equal(show(state), 'hi <@5> and @everyone\n<@6>‸')
})

// ── Selection through a normalisation ───────────────────────────────────────

test('selection: a caret in the middle of a demoted token keeps its offset', () => {
  // A picked @everyone with text pasted against it, caret between x and y.
  const d = doc(line(m(EVERYONE_ID), t('xyz')))
  const state = normalized(stateOf(d, { anchor: 3 }))
  assert.deepEqual(mentionIds(state.doc), [])
  assert.equal(show(state), '@everyonex‸yz')
})

test('selection: a caret inside a token that becomes a node moves to just after it', () => {
  const d = doc(line(t('a <@123> b')))
  const state = normalized(stateOf(d, { anchor: 1 + 5 }))
  assert.equal(show(state), 'a <@123>‸ b')
  // The same through typing: the digit completes the token around the caret.
  const typed = type(stateFrom('<@‸>'), '5')
  assert.equal(show(typed), '<@5>‸')
  assert.equal(nodeBeforeCaret(typed), 'mention')
})

test('selection: a selection spanning the changed range keeps both ends, either direction', () => {
  const d = doc(line(t('a <@1> b @everyone c')))
  const end = d.content.size - 1
  const forward = normalized(stateOf(d, { anchor: 1, head: end }))
  assert.equal(show(forward), '«a <@1> b @everyone c»')
  assert.deepEqual(mentionIds(forward.doc), ['1', EVERYONE_ID])
  const backward = normalized(stateOf(d, { anchor: end, head: 1 }))
  assert.equal(show(backward), '»a <@1> b @everyone c«')
})

test('selection: an end inside a token that becomes a node moves to just after it', () => {
  const d = doc(line(t('a <@1> b')))
  assert.equal(show(normalized(stateOf(d, { anchor: 1, head: 1 + 4 }))), '«a <@1>» b')
  assert.equal(show(normalized(stateOf(d, { anchor: 1 + 3, head: 1 + 4 }))), 'a <@1>‸ b')
})

test('selection: lines other than the changed one keep their selection exactly', () => {
  const d = doc(line(t('one')), line(t('two @everyone')), line(t('three')))
  const from = 2
  const to = d.content.size - 2
  const state = normalized(stateOf(d, { anchor: from, head: to }))
  assert.equal(show(state), 'o«ne\ntwo @everyone\nthre»e')
})

test('selection: select-all stays select-all', () => {
  const d = doc(line(t('a <@1>')), line(t('b')))
  const state = stateOf(d)
  const all = state.apply(state.tr.setSelection(new AllSelection(d)))
  const after = normalized(all)
  assert.ok(after.selection instanceof AllSelection)
  assert.deepEqual(mentionIds(after.doc), ['1'])
})

// ── What the normal form does to odd nodes ──────────────────────────────────

test('a mention whose id has no token becomes the text it writes', () => {
  for (const [id, text] of [
    [null, '<@null>'],
    ['abc', '<@abc>'],
    ['', '<@>'],
    ['12a', '<@12a>'],
    [' 1', '<@ 1>']
  ]) {
    const state = normalized(stateOf(doc(line(t('x '), m(id), t(' y')))))
    assert.deepEqual(mentionIds(state.doc), [], String(id))
    assert.equal(toWire(state.doc), `x ${text} y`, String(id))
    assert.ok(isNormal(state.doc))
  }
})

test('a mention’s label and trigger attrs are reset; the id stays', () => {
  const state = normalized(stateOf(doc(line(m('1', { label: 'bob', mentionSuggestionChar: '#' })))))
  const node = state.doc.firstChild.firstChild
  assert.deepEqual({ ...node.attrs }, { id: '1', label: null, mentionSuggestionChar: '@' })
})

test('a line break inside a line splits it, caret kept', () => {
  const d = doc(line(t('a\nb @everyone')), line(t('c')))
  const state = normalized(stateOf(d, { anchor: 1 + 3 }))
  assert.equal(state.doc.childCount, 3)
  assert.equal(show(state), 'a\nb‸ @everyone\nc')
  assert.deepEqual(mentionIds(state.doc), [EVERYONE_ID])
  const crlf = normalized(stateOf(doc(line(t('a\r\nbc'))), { anchor: 1 + 4 }))
  assert.equal(show(crlf), 'a\nb‸c')
  const beforeB = normalized(stateOf(doc(line(t('a\r\nb'))), { anchor: 1 + 3 }))
  assert.equal(show(beforeB), 'a\n‸b')
})

test('the result is fromWire(toWire(doc)); a second pass changes nothing', () => {
  for (const d of generatedDocs(1500, 0xab1e)) {
    const state = normalized(stateOf(d))
    assert.ok(state.doc.eq(fromWire(toWire(d), schema)), JSON.stringify(d.toJSON()))
    assert.equal(normalFormTransaction(state), null)
  }
})

test('a normal document produces no transaction', () => {
  assert.equal(normalFormTransaction(stateFrom('a <@1> @everyone\n\nx@everyone ‸')), null)
})

// ── The plugin ──────────────────────────────────────────────────────────────

test('plugin: plain typing adds no transaction; a forming pill adds one', () => {
  const state = stateFrom('hi @everyon‸')
  assert.equal(state.applyTransaction(state.tr.insertText('x')).transactions.length, 1)
  const formed = state.applyTransaction(state.tr.insertText('e'))
  assert.equal(formed.transactions.length, 2)
  assert.deepEqual(mentionIds(formed.state.doc), [EVERYONE_ID])
})

test('plugin: only the lines a change touches are checked', () => {
  // Line 1 is out of normal form (built that way); typing on line 3 leaves it.
  const d = doc(line(t('<@1>')), line(t('two')), line(t('three')))
  const typed = type(stateOf(d), '!')
  assert.equal(typed.doc.firstChild, d.firstChild)
  assert.deepEqual(mentionIds(typed.doc), [])
  // The pure function over the whole document does fix it.
  assert.deepEqual(mentionIds(normalized(typed).doc), ['1'])
})

test('plugin: a line inserted among identical lines is still checked', () => {
  // Repeated content makes the changed range's two ends cross; the inserted
  // copy must still be inside it.
  const same = line(t('<@1>'))
  const state = stateOf(doc(same, same))
  const next = state.apply(state.tr.insert(state.doc.content.size, same))
  assert.equal(next.doc.childCount, 3)
  assert.deepEqual(mentionIds(next.doc.lastChild), ['1'])
})

test('plugin: a 50,000-character line stays correct, and typing on it is cheap', (t) => {
  const long = 'x'.repeat(50_000)
  let state = stateFrom(`${long} ‸ ${long}`)
  const start = performance.now()
  state = type(state, '@everyone <@7> hello')
  const perKey = (performance.now() - start) / '@everyone <@7> hello'.length
  assert.equal(toWire(state.doc), `${long} @everyone <@7> hello ${long}`)
  assert.equal(show(state).indexOf('‸'), long.length + ' @everyone <@7> hello'.length)
  assert.deepEqual(mentionIds(state.doc), [EVERYONE_ID, '7'])
  assert.equal(state.doc.childCount, 1)
  assert.ok(isNormal(state.doc))
  t.diagnostic(`50k-char line: ${perKey.toFixed(3)} ms per keystroke`)
  assert.ok(perKey < 50, `${perKey} ms per keystroke`)
})

test('plugin: a 2,000-line document stays correct; untouched lines are the same nodes', (t) => {
  const lines = Array.from({ length: 2000 }, (_, i) => `line ${i} <@${i}>`)
  const original = stateFrom(`${lines.join('\n')}‸`)
  const at = posAtWireOffset(original.doc, `${lines.slice(0, 1000).join('\n')}\nline `.length)
  let state = original.apply(original.tr.setSelection(TextSelection.create(original.doc, at)))
  const start = performance.now()
  state = type(state, '@everyone ')
  const perKey = (performance.now() - start) / '@everyone '.length
  lines[1000] = `line @everyone 1000 <@1000>`
  assert.equal(toWire(state.doc), lines.join('\n'))
  assert.equal(state.doc.childCount, 2000)
  assert.deepEqual(mentionIds(state.doc.child(1000)), [EVERYONE_ID, '1000'])
  for (let i = 0; i < 2000; i++) {
    if (i !== 1000) assert.equal(state.doc.child(i), original.doc.child(i), `line ${i}`)
  }
  t.diagnostic(`2,000 lines: ${perKey.toFixed(3)} ms per keystroke`)
  assert.ok(perKey < 50, `${perKey} ms per keystroke`)
})

// ── Undo ────────────────────────────────────────────────────────────────────

test('undo: undoing the keystroke that formed a pill removes the pill with it', () => {
  let state = type(stateFrom('hi ‸', { undoable: true }), '@everyon')
  tick(1000) // a pause, so the last keystroke is its own undo step
  state = type(state, 'e')
  assert.deepEqual(mentionIds(state.doc), [EVERYONE_ID])
  const undone = undoOnce(state)
  assert.equal(show(undone), 'hi @everyon‸')
  assert.deepEqual(mentionIds(undone.doc), [])
  const redone = redoOnce(undone)
  assert.deepEqual(mentionIds(redone.doc), [EVERYONE_ID])
  assert.ok(isNormal(redone.doc))
})

test('undo: undoing a demotion brings the pill back whole', () => {
  let state = stateFrom('@everyone‸', { undoable: true })
  state = type(state, '!')
  assert.deepEqual(mentionIds(state.doc), [])
  const undone = undoOnce(state)
  assert.ok(undone.doc.eq(stateFrom('@everyone').doc))
})

test('a programmatic insert that forms nodes is exactly one undo step', () => {
  let state = type(stateFrom('‸', { undoable: true }), 'hi ')
  const depth = undoDepth(state)
  state = run(state, insertText('<@5> @everyone'))
  assert.deepEqual(mentionIds(state.doc), ['5', EVERYONE_ID])
  assert.equal(undoDepth(state), depth + 1)
  state = type(state, ' yo')
  assert.equal(undoDepth(state), depth + 2)
  const undone = undoOnce(state)
  assert.equal(show(undone), 'hi <@5> @everyone‸')
  assert.equal(show(undoOnce(undone)), 'hi ‸')
})

test('a programmatic insert that breaks a pill is exactly one undo step', () => {
  const state = stateFrom('@everyone‸', { undoable: true })
  const inserted = run(state, insertText('!'))
  assert.equal(toWire(inserted.doc), '@everyone!')
  assert.deepEqual(mentionIds(inserted.doc), [])
  assert.ok(undoOnce(inserted).doc.eq(state.doc))
})

test('undo: random edits, undos and redos never leave the normal form', () => {
  const rand = mulberry32(0x0d0)
  const pieces = ['a', ' ', '@', '@everyone', 'everyone', '<@', '1', '>', '<@12>', '!', '\t', 'é']
  const pick = (list) => list[Math.floor(rand() * list.length)]
  for (let run_ = 0; run_ < 150; run_++) {
    let state = stateFrom('‸', { undoable: true })
    for (let step = 0; step < 40; step++) {
      const r = rand()
      const size = state.doc.content.size
      if (r < 0.35) state = type(state, pick(pieces))
      else if (r < 0.45) state = apply(state, insertText(pick(pieces)))
      else if (r < 0.5) state = apply(state, splitLine)
      else if (r < 0.58 && state.selection.from > 1) state = backspaceChar(state)
      else if (r < 0.62) state = apply(state, deleteMentionBackward)
      else if (r < 0.65) state = apply(state, deleteMentionForward)
      else if (r < 0.7) state = apply(state, toggleMarker(pick(['**', '*', '`'])))
      else if (r < 0.75) {
        const at = state.selection.from
        state = apply(state, insertMention({ from: at, to: at }, pick(['1', EVERYONE_ID])))
      } else if (r < 0.85) state = apply(state, undo)
      else if (r < 0.9) state = apply(state, redo)
      else {
        const $a = state.doc.resolve(Math.floor(rand() * (size + 1)))
        const $h = state.doc.resolve(Math.floor(rand() * (size + 1)))
        state = state.apply(state.tr.setSelection(TextSelection.between($a, $h)))
      }
      state.doc.check()
      assert.ok(
        isNormal(state.doc),
        `run ${run_} step ${step}: ${JSON.stringify(toWire(state.doc))}`
      )
    }
  }
})

// ── Holding the normal form back (IME composition) ──────────────────────────

const composing = (tr) => tr.getMeta('composition') != null

test('hold: transactions the predicate holds are not normalised', () => {
  let state = stateFrom('hi ‸', { hold: composing })
  for (const ch of '@everyone') {
    state = state.apply(state.tr.insertText(ch).setMeta('composition', 1).setTime(tick()))
  }
  assert.equal(toWire(state.doc), 'hi @everyone')
  assert.deepEqual(mentionIds(state.doc), [])
  assert.notEqual(normalFormKey.getState(state), null)
})

test('hold: the held lines are normalised by the next transaction that is not held', () => {
  let state = stateFrom('a\n‸\nb', { hold: composing })
  for (const ch of '@everyone') {
    state = state.apply(state.tr.insertText(ch).setMeta('composition', 1).setTime(tick()))
  }
  // A caret move elsewhere ends it, with no edit of its own.
  state = state.apply(state.tr.setSelection(TextSelection.create(state.doc, 1)))
  assert.deepEqual(mentionIds(state.doc), [EVERYONE_ID])
  assert.equal(normalFormKey.getState(state), null)
  assert.ok(isNormal(state.doc))
})

test('hold: a held line is still normalised when the next edit is on another line', () => {
  let state = stateFrom('a ‸\nb', { hold: composing })
  state = state.apply(state.tr.insertText('<@9>').setMeta('composition', 1).setTime(tick()))
  assert.deepEqual(mentionIds(state.doc), [])
  const end = state.doc.content.size - 1
  state = state.apply(state.tr.insertText('!', end).setTime(tick()))
  assert.deepEqual(mentionIds(state.doc), ['9'])
  assert.equal(toWire(state.doc), 'a <@9>\nb!')
})

test('hold: held lines that need no change are cleared, not carried into later checks', () => {
  let state = stateFrom('a ‸\nb', { hold: composing })
  state = state.apply(state.tr.insertText('xyz').setMeta('composition', 1).setTime(tick()))
  assert.notEqual(normalFormKey.getState(state), null)
  state = state.apply(state.tr.setSelection(TextSelection.create(state.doc, 1)))
  assert.equal(normalFormKey.getState(state), null)
})

// ── helpers ─────────────────────────────────────────────────────────────────

function apply(state, command) {
  let next = state
  command(state, (tr) => (next = state.apply(tr.setTime(tick()))))
  return next
}

function mulberry32(seed) {
  return () => {
    seed = (seed + 0x6d2b79f5) | 0
    let x = Math.imul(seed ^ (seed >>> 15), 1 | seed)
    x = (x + Math.imul(x ^ (x >>> 7), 61 | x)) ^ x
    return ((x ^ (x >>> 14)) >>> 0) / 4294967296
  }
}

// Documents built node by node, normal form or not: text runs that may hold
// tokens or line breaks, and mention nodes with good and bad ids.
function generatedDocs(count, seed) {
  const rand = mulberry32(seed)
  const texts = [
    'a',
    ' ',
    '@everyone',
    'everyone',
    '<@1>',
    '<@',
    '>',
    'x@',
    '\n',
    '\r\n',
    '!',
    '😀'
  ]
  const ids = ['1', '22', EVERYONE_ID, null, 'abc', '']
  const out = []
  for (let i = 0; i < count; i++) {
    const lines = []
    const n = 1 + Math.floor(rand() * 3)
    for (let j = 0; j < n; j++) {
      const content = []
      const k = Math.floor(rand() * 6)
      for (let c = 0; c < k; c++) {
        if (rand() < 0.3) content.push(m(ids[Math.floor(rand() * ids.length)]))
        else content.push(t(texts[Math.floor(rand() * texts.length)]))
      }
      lines.push(line(...content))
    }
    out.push(doc(...lines))
  }
  return out
}
