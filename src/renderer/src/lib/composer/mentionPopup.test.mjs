import assert from 'node:assert/strict'
import test from 'node:test'

import { EditorState } from '@tiptap/pm/state'
import { Suggestion } from '@tiptap/suggestion'

import { EVERYONE_MATCH, MENTION_SUGGESTION } from './mentionQuery.js'
import { mentionPopup } from './mentionPopup.js'
import { mentionIds, schema, show, stateFrom, type } from './testkit.mjs'

const ROSTER = [
  { id: 2, name: 'alice' },
  { id: 3, name: 'alfred' },
  { id: 4, name: 'bob' }
]

const key = (k, { shift = false } = {}) => ({ event: { key: k, shiftKey: shift } })

// A popup with a recording onState and command, and the renderer Suggestion
// would drive.
function open({ roster = ROSTER } = {}) {
  const states = []
  const picks = []
  const editor = { name: 'editor' }
  const popup = mentionPopup({
    getRoster: () => roster,
    getAnchorRect: (e) => ({ of: e.name }),
    onState: (s) => states.push(s)
  })
  const renderer = popup.suggestion.render()
  const props = (query) => ({ query, command: (p) => picks.push(p.id), editor })
  return { popup, renderer, props, states, picks, last: () => states.at(-1) }
}

const ids = (state) => state.matches.map((m) => m.id)

test('a query with matches opens the popup with them, the first active, anchored to the editor', () => {
  const p = open()
  p.renderer.onStart(p.props('al'))
  assert.deepEqual(ids(p.last()), [2, 3])
  assert.equal(p.last().index, 0)
  assert.deepEqual(p.last().anchorRect, { of: 'editor' })
  assert.equal(p.popup.isOpen(), true)
})

test('@everyone is listed first while the query is part of it', () => {
  const p = open()
  p.renderer.onStart(p.props('e'))
  assert.equal(p.last().matches[0], EVERYONE_MATCH)
})

test('a query with no matches keeps the popup closed', () => {
  const p = open()
  p.renderer.onStart(p.props('zzz'))
  assert.equal(p.states.length, 0)
  assert.equal(p.popup.isOpen(), false)
  p.renderer.onStart(p.props('al'))
  p.renderer.onUpdate(p.props('alz'))
  assert.equal(p.last(), null)
  assert.equal(p.popup.isOpen(), false)
})

test('arrows move the active row, wrapping at both ends', () => {
  const p = open()
  p.renderer.onStart(p.props('al'))
  assert.equal(p.renderer.onKeyDown(key('ArrowDown')), true)
  assert.equal(p.last().index, 1)
  p.renderer.onKeyDown(key('ArrowDown'))
  assert.equal(p.last().index, 0)
  p.renderer.onKeyDown(key('ArrowUp'))
  assert.equal(p.last().index, 1)
})

test('Enter and Tab pick the active row', () => {
  const p = open()
  p.renderer.onStart(p.props('al'))
  assert.equal(p.renderer.onKeyDown(key('Enter')), true)
  p.renderer.onKeyDown(key('ArrowDown'))
  assert.equal(p.renderer.onKeyDown(key('Tab')), true)
  assert.deepEqual(p.picks, [2, 3])
})

test('Shift+Enter is never taken, so it stays a new line', () => {
  const p = open()
  p.renderer.onStart(p.props('al'))
  assert.equal(p.renderer.onKeyDown(key('Enter', { shift: true })), false)
  assert.deepEqual(p.picks, [])
})

test('Escape and other keys are left alone (Suggestion itself closes on Escape)', () => {
  const p = open()
  p.renderer.onStart(p.props('al'))
  for (const k of ['Escape', 'a', 'Backspace', 'ArrowLeft']) {
    assert.equal(p.renderer.onKeyDown(key(k)), false, k)
  }
  assert.deepEqual(p.picks, [])
})

test('with the popup closed no key is taken', () => {
  const p = open()
  for (const k of ['Enter', 'Tab', 'ArrowDown'])
    assert.equal(p.renderer.onKeyDown(key(k)), false, k)
  p.renderer.onStart(p.props('al'))
  p.renderer.onExit()
  assert.equal(p.last(), null)
  assert.equal(p.renderer.onKeyDown(key('Enter')), false)
})

test('the same query reported again keeps the active row; a new query goes back to the top', () => {
  const p = open()
  p.renderer.onStart(p.props('al'))
  p.renderer.onKeyDown(key('ArrowDown'))
  p.renderer.onUpdate(p.props('al'))
  assert.equal(p.last().index, 1)
  p.renderer.onUpdate(p.props('a'))
  assert.equal(p.last().index, 0)
})

test('setIndex (hover) moves the active row; the same or a missing row changes nothing', () => {
  const p = open()
  p.renderer.onStart(p.props('al'))
  const count = p.states.length
  p.last().setIndex(1)
  assert.equal(p.last().index, 1)
  p.last().setIndex(1)
  p.last().setIndex(7)
  assert.equal(p.states.length, count + 1)
})

test('pick(i) picks that row', () => {
  const p = open()
  p.renderer.onStart(p.props('al'))
  p.last().pick(1)
  p.last().pick(9)
  assert.deepEqual(p.picks, [3])
})

test('a roster change lists again: renames show, and the popup closes when nothing matches', () => {
  let roster = ROSTER
  const p = open({ roster: [] })
  const popup = mentionPopup({
    getRoster: () => roster,
    getAnchorRect: () => null,
    onState: (s) => p.states.push(s)
  })
  const renderer = popup.suggestion.render()
  renderer.onStart(p.props('al'))
  roster = [{ id: 2, name: 'alicia' }]
  popup.refresh()
  assert.deepEqual(p.last().matches, [{ id: 2, name: 'alicia' }])
  roster = []
  popup.refresh()
  assert.equal(p.last(), null)
})

test('the command replaces exactly the typed @query with the mention and one space', () => {
  const p = open()
  let state = stateFrom('hi @al‸ there')
  const editor = {
    get state() {
      return state
    },
    view: { dispatch: (tr) => (state = state.apply(tr)) }
  }
  const range = { from: 4, to: 7 }
  assert.equal(p.popup.suggestion.command({ editor, range, props: { id: 3 } }), true)
  assert.equal(show(state), 'hi <@3> ‸ there')
  assert.deepEqual(mentionIds(state.doc), ['3'])
})

// Suggestion's own state, built with the box's options: is it active?
function suggestionActive(marked, { focused = true, roster = ROSTER } = {}) {
  const popup = mentionPopup({ getRoster: () => roster, getAnchorRect: () => null, onState() {} })
  const editor = { isEditable: true, isFocused: focused, view: { composing: false } }
  const plugin = Suggestion({ editor, ...popup.suggestion, ...MENTION_SUGGESTION })
  const base = stateFrom(marked)
  let state = EditorState.create({
    schema,
    doc: base.doc,
    selection: base.selection,
    plugins: [plugin]
  })
  state = state.apply(state.tr)
  return popup.suggestion.pluginKey.getState(state).active
}

test('the popup opens only while the editor has focus and the query has matches', () => {
  assert.equal(suggestionActive('hi @al‸'), true)
  assert.equal(suggestionActive('hi @al‸', { focused: false }), false)
  assert.equal(suggestionActive('hi @zz‸'), false)
  assert.equal(suggestionActive('hi @al‸', { roster: [] }), false)
  assert.equal(suggestionActive('hi al‸'), false)
})

test('typing narrows the query until nothing matches, and the popup follows', () => {
  const popup = mentionPopup({ getRoster: () => ROSTER, getAnchorRect: () => null, onState() {} })
  const editor = { isEditable: true, isFocused: true, view: { composing: false } }
  const plugin = Suggestion({ editor, ...popup.suggestion, ...MENTION_SUGGESTION })
  const base = stateFrom('‸')
  let state = EditorState.create({ schema, doc: base.doc, plugins: [plugin] })
  const seen = []
  for (const ch of '@alfz') {
    state = type(state, ch)
    seen.push(popup.suggestion.pluginKey.getState(state).active)
  }
  assert.deepEqual(seen, [true, true, true, true, false])
})

test('each popup has its own Suggestion plugin key', () => {
  const a = mentionPopup({ getRoster: () => [], getAnchorRect: () => null, onState() {} })
  const b = mentionPopup({ getRoster: () => [], getAnchorRect: () => null, onState() {} })
  assert.notEqual(a.suggestion.pluginKey.key, b.suggestion.pluginKey.key)
})
