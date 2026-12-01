import assert from 'node:assert/strict'
import test from 'node:test'

import { redo, undo } from '@tiptap/pm/history'

import { insertMention, insertText } from './commands.js'
import { freshState } from './freshState.js'
import { isolateHistory } from './historyIsolation.js'
import { mentionIds, run, schema, show, stateFrom, tick, type, undoOnce } from './testkit.mjs'
import { fromWire, toWire } from './wire.js'

// The box after a send: the whole document replaced by an empty one, as its
// own undo step (what the handle's setWire does).
function emptied(state) {
  const tr = state.tr.replaceWith(0, state.doc.content.size, fromWire('', schema).content)
  return state.apply(isolateHistory(tr).setTime(tick()))
}

// A message typed with a picked mention and an inserted emoji, then emptied.
function sent() {
  let state = type(stateFrom('', { undoable: true }), 'hi @al')
  state = run(state, insertMention({ from: 4, to: 7 }, '2'))
  state = run(type(state, 'there '), insertText('🎉'))
  assert.equal(toWire(state.doc), 'hi <@2> there 🎉')
  return emptied(state)
}

test('emptied without a fresh state, the sent text is one undo away (what the fresh state is for)', () => {
  assert.equal(toWire(undoOnce(sent()).doc), 'hi <@2> there 🎉')
})

test('a fresh state has nothing to undo and nothing to redo, however many steps came before', () => {
  const state = sent()
  const fresh = freshState(state)
  assert.equal(undo(fresh), false)
  assert.equal(redo(fresh), false)
  // An undone step waiting to be redone is dropped too.
  const undone = undoOnce(state)
  assert.equal(redo(undone), true)
  assert.equal(redo(freshState(undone)), false)
})

test('a fresh state keeps the document, the selection and every plugin', () => {
  const state = stateFrom('a «b <@1>» c', { undoable: true })
  const fresh = freshState(state)
  assert.ok(fresh.doc.eq(state.doc))
  assert.ok(fresh.selection.eq(state.selection))
  assert.equal(show(fresh), 'a «b <@1>» c')
  assert.equal(fresh.plugins.length, state.plugins.length)
  fresh.plugins.forEach((plugin, i) => assert.equal(plugin, state.plugins[i]))
})

test('after a fresh start, typing is recorded again and undo takes back only the new typing', () => {
  const fresh = freshState(sent())
  const typed = type(fresh, 'new')
  assert.equal(show(typed), 'new‸')
  const undone = undoOnce(typed)
  assert.equal(show(undone), '‸')
  assert.equal(undo(undone), false)
})

test('after a fresh start the document rules still apply: a typed token becomes the mention', () => {
  const typed = type(freshState(sent()), 'to <@5> ')
  assert.deepEqual(mentionIds(typed.doc), ['5'])
})
