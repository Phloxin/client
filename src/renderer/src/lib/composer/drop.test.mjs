import assert from 'node:assert/strict'
import test from 'node:test'

import { dropText } from './drop.js'
import { applies, mentionIds, posAtWireOffset, run, show, stateFrom, undoOnce } from './testkit.mjs'
import { toWire } from './wire.js'

// Drop `text` at a wire-text offset of the state's document.
const drop = (state, text, offset) => run(state, dropText(text, posAtWireOffset(state.doc, offset)))

test('a dropped block keeps every line, blank runs included, and its ends join the line it lands in', () => {
  assert.equal(show(drop(stateFrom('AB'), 'x\n\n\ny', 1)), 'A«x\n\n\ny»B')
  assert.equal(show(drop(stateFrom('AB'), 'x\n', 1)), 'A«x\n»B')
  assert.equal(show(drop(stateFrom('AB'), '\n\nx', 2)), 'AB«\n\nx»')
})

test('a drop with \\r\\n endings lands as \\n lines', () => {
  const next = drop(stateFrom(''), 'one\r\n\r\ntwo\r\n', 0)
  assert.equal(toWire(next.doc), 'one\n\ntwo\n')
  assert.equal(next.doc.childCount, 4)
})

test('a drop copies to the drop point, not the caret: selected text stays, the dropped text becomes the selection', () => {
  assert.equal(show(drop(stateFrom('«ab»cd'), 'X', 3)), 'abc«X»d')
  assert.equal(show(drop(stateFrom('ab‸cd'), 'X', 0)), '«X»abcd')
})

test('a drop between two mentions lands between them, both kept', () => {
  const next = drop(stateFrom('<@1><@2>'), 'x', 4)
  assert.equal(show(next), '<@1>«x»<@2>')
  assert.deepEqual(mentionIds(next.doc), ['1', '2'])
})

test('a drop at a line boundary outside any line lands as lines of its own', () => {
  const state = stateFrom('ab\ncd')
  // Position 4 is between the two paragraphs, not inside either.
  assert.equal(show(run(state, dropText('x\ny', 4))), 'ab\n«x\ny»\ncd')
})

test('dropped text is plain text: @name stays text, a spelled-out token becomes the mention as typed text does', () => {
  const next = drop(stateFrom(''), 'hi @bob and <@4>', 0)
  assert.equal(toWire(next.doc), 'hi @bob and <@4>')
  assert.deepEqual(mentionIds(next.doc), ['4'])
})

test('nothing to drop: empty text does not apply', () => {
  assert.equal(applies(stateFrom('ab'), dropText('', 1)), false)
})

test('a drop is one transaction marked as a drop, and one undo takes all of it back', () => {
  const state = stateFrom('ab‸', { undoable: true })
  const trs = []
  dropText('x\n\ny', 2)(state, (tr) => trs.push(tr))
  assert.equal(trs.length, 1)
  assert.equal(trs[0].getMeta('uiEvent'), 'drop')
  const next = drop(state, 'x\n\ny', 1)
  assert.equal(toWire(next.doc), 'ax\n\nyb')
  assert.ok(undoOnce(next).doc.eq(state.doc))
})
