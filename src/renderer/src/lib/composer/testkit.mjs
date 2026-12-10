// Shared helpers for the composer tests: states written as wire text with the
// selection marked inline, and a fake clock so undo grouping never depends on
// how fast the machine runs.
//
// Markers: ‸ caret, « anchor, » head (»x« is a backward selection).

import assert from 'node:assert/strict'

import { EditorState, Selection, TextSelection } from '@tiptap/pm/state'
import { history, undo, redo } from '@tiptap/pm/history'

import { historyIsolationPlugin } from './historyIsolation.js'
import { normalFormPlugin } from './normalForm.js'
import { composerSchema as schema } from './schema.js'
import { fromWire, mentionToken, toWire } from './wire.js'

export { schema }

const CARET = '‸'
const ANCHOR = '«'
const HEAD = '»'

// Every transaction made here is stamped 10 ms after the last, well inside
// the history's 500 ms grouping window: the worst case for "one undo step".
let clock = 1_000_000
export function tick(ms = 10) {
  clock += ms
  return clock
}

export function parseMarked(marked) {
  let wire = ''
  let anchor = null
  let head = null
  for (let i = 0; i < marked.length; i++) {
    const ch = marked[i]
    if (ch === CARET) anchor = head = wire.length
    else if (ch === ANCHOR) anchor = wire.length
    else if (ch === HEAD) head = wire.length
    else wire += ch
  }
  if ((anchor === null) !== (head === null)) throw new Error(`unpaired selection marker: ${marked}`)
  return { wire, anchor, head }
}

// Document position of a wire-text offset. An offset inside a mention token
// has no position.
export function posAtWireOffset(doc, offset) {
  let w = 0
  let result = null
  doc.forEach((para, paraPos) => {
    if (result !== null) return
    const start = paraPos + 1
    let o = 0
    para.forEach((node) => {
      if (result !== null) return
      const len = node.isText ? node.text.length : mentionToken(node.attrs.id).length
      if (offset >= w && offset <= w + len) {
        if (node.isText) result = start + o + (offset - w)
        else if (offset === w) result = start + o
        else if (offset === w + len) result = start + o + node.nodeSize
        else throw new Error(`wire offset ${offset} is inside a mention token`)
      }
      w += len
      o += node.nodeSize
    })
    if (result === null && offset === w) result = start + o
    w += 1
  })
  if (result === null) throw new Error(`wire offset ${offset} is past the end`)
  return result
}

export function wireOffsetAt(doc, pos) {
  return toWire(doc.cut(0, pos)).length
}

// The plugins the shared extension list adds, in its order, plus the history
// the view adds when `undoable`. `rules: false` leaves the normal form and
// history isolation out.
export function composerPlugins({ undoable = false, rules = true, hold } = {}) {
  return [
    ...(rules ? [normalFormPlugin({ hold }), historyIsolationPlugin()] : []),
    ...(undoable ? [history()] : [])
  ]
}

export function stateFrom(marked, options = {}) {
  const { wire, anchor, head } = parseMarked(marked)
  const doc = fromWire(wire, schema)
  const selection =
    anchor === null
      ? Selection.atEnd(doc)
      : TextSelection.create(doc, posAtWireOffset(doc, anchor), posAtWireOffset(doc, head))
  return EditorState.create({ schema, doc, selection, plugins: composerPlugins(options) })
}

// A state over any document, normal form or not, with the selection given as
// document positions (default: the end).
export function stateOf(doc, { anchor, head = anchor, ...options } = {}) {
  const selection = anchor == null ? Selection.atEnd(doc) : TextSelection.create(doc, anchor, head)
  return EditorState.create({ schema, doc, selection, plugins: composerPlugins(options) })
}

// The document is in wire normal form.
export function isNormal(doc) {
  return fromWire(toWire(doc), schema).eq(doc)
}

// The state as wire text with its selection marked, for readable assertions.
export function show(state) {
  const { doc, selection } = state
  const wire = toWire(doc)
  const a = wireOffsetAt(doc, selection.anchor)
  const h = wireOffsetAt(doc, selection.head)
  if (a === h) return wire.slice(0, a) + CARET + wire.slice(a)
  const marks = [
    [a, ANCHOR],
    [h, HEAD]
  ].sort((x, y) => y[0] - x[0])
  let out = wire
  for (const [at, mark] of marks) out = out.slice(0, at) + mark + out.slice(at)
  return out
}

// Run a command that must apply, with exactly one transaction.
export function run(state, command, { time = tick() } = {}) {
  const trs = []
  const ok = command(state, (tr) => trs.push(tr))
  assert.equal(ok, true, 'command did not apply')
  assert.equal(trs.length, 1, 'command must dispatch exactly one transaction')
  return state.apply(trs[0].setTime(time))
}

// Whether a command applies, without changing anything.
export function applies(state, command) {
  return command(state)
}

// Keystrokes as the view turns them into transactions: one insert per
// character, replacing the selection.
export function type(state, text) {
  for (const ch of text) state = state.apply(state.tr.insertText(ch).setTime(tick()))
  return state
}

// One plain Backspace over the character before the caret.
export const backspaceChar = (state) =>
  state.apply(state.tr.delete(state.selection.from - 1, state.selection.from).setTime(tick()))

export function undoOnce(state) {
  let next = null
  assert.equal(
    undo(state, (tr) => (next = state.apply(tr))),
    true,
    'nothing to undo'
  )
  return next
}

export function redoOnce(state) {
  let next = null
  assert.equal(
    redo(state, (tr) => (next = state.apply(tr))),
    true,
    'nothing to redo'
  )
  return next
}

export function mentionIds(doc) {
  const ids = []
  doc.descendants((node) => {
    if (node.type.name === 'mention') ids.push(node.attrs.id)
  })
  return ids
}

const KEY_CODES = {
  Backspace: 8,
  Tab: 9,
  Enter: 13,
  Escape: 27,
  ArrowUp: 38,
  ArrowDown: 40,
  Delete: 46
}

// A keydown as the browser reports it. Tests run on Linux, where Mod is Ctrl.
export function keydown(key, { ctrl = false, shift = false, alt = false, meta = false } = {}) {
  return {
    type: 'keydown',
    key: shift && key.length === 1 ? key.toUpperCase() : key,
    keyCode: KEY_CODES[key] ?? key.toUpperCase().charCodeAt(0),
    ctrlKey: ctrl,
    shiftKey: shift,
    altKey: alt,
    metaKey: meta,
    preventDefault() {}
  }
}

// A stand-in view: the state, and a dispatch that applies to it.
export function standInView(state) {
  const view = {
    state,
    composing: false,
    editable: true,
    dispatch: (tr) => (view.state = view.state.apply(tr))
  }
  return view
}

// A seeded random number generator (mulberry32), so generated cases are the
// same on every run.
export function mulberry32(seed) {
  return () => {
    seed = (seed + 0x6d2b79f5) | 0
    let t = Math.imul(seed ^ (seed >>> 15), 1 | seed)
    t = (t + Math.imul(t ^ (t >>> 7), 61 | t)) ^ t
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296
  }
}
