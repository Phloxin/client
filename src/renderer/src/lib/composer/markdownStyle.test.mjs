import assert from 'node:assert/strict'
import test from 'node:test'

import { undoDepth } from '@tiptap/pm/history'
import { EditorState, TextSelection } from '@tiptap/pm/state'

import {
  markdownDecorations,
  markdownStyleKey,
  markdownStylePlugin,
  PARSE_BUDGET_MS,
  PARSE_PAUSE_MS,
  reparseTransaction,
  STYLE_CLASS,
  styleAfter,
  styleOf,
  styleSpans
} from './markdownStyle.js'
import { composerPlugins, run, schema, show, stateFrom, tick, type, undoOnce } from './testkit.mjs'
import { fromWire, mentionToken, toWire } from './wire.js'
import { insertText, toggleMarker, FORMAT_MARKERS } from './commands.js'

const docOf = (wire) => fromWire(wire, schema)

// A clock under which every parse takes no time: styling on every keystroke.
const FAST = { now: () => 0 }

// Document text between two positions, a mention as its token.
const textAt = (doc, from, to) =>
  doc.textBetween(from, to, '\n', (node) => mentionToken(node.attrs.id))

// A style as `kind from-to "text"`.
const shown = (doc, list) =>
  list.map(({ from, to, kind }) => `${kind} ${from}-${to} ${JSON.stringify(textAt(doc, from, to))}`)

test('wire offsets map to document positions on a line of text', () => {
  const doc = docOf('a **b**')
  const { inline, lines } = styleSpans(doc, [
    { from: 2, to: 7, kind: 'strong' },
    { from: 2, to: 4, kind: 'marker' }
  ])
  assert.deepEqual(shown(doc, inline), ['strong 3-8 "**b**"', 'marker 3-5 "**"'])
  assert.deepEqual(lines, [])
})

test('a mention before, inside and after a styled range counts as its token in the wire and one position in the document', () => {
  const before = docOf('<@1> **b**')
  assert.deepEqual(
    shown(before, styleSpans(before, [{ from: 5, to: 10, kind: 'strong' }]).inline),
    ['strong 3-8 "**b**"']
  )
  const inside = docOf('**a <@1> b**')
  assert.deepEqual(
    shown(
      inside,
      styleSpans(inside, [
        { from: 0, to: 12, kind: 'strong' },
        { from: 10, to: 12, kind: 'marker' }
      ]).inline
    ),
    ['strong 1-10 "**a <@1> b**"', 'marker 8-10 "**"']
  )
  const after = docOf('**b** <@1> @everyone')
  assert.deepEqual(shown(after, styleSpans(after, [{ from: 0, to: 5, kind: 'strong' }]).inline), [
    'strong 1-6 "**b**"'
  ])
  // Two mentions and text between them.
  const two = docOf('<@1><@22> `x` <@3>')
  assert.deepEqual(shown(two, styleSpans(two, [{ from: 10, to: 13, kind: 'inlineCode' }]).inline), [
    'inlineCode 4-7 "`x`"'
  ])
})

test('a range edge inside a mention token keeps the whole mention in the range', () => {
  const doc = docOf('<@1> x')
  assert.deepEqual(shown(doc, styleSpans(doc, [{ from: 2, to: 6, kind: 'strong' }]).inline), [
    'strong 1-4 "<@1> x"'
  ])
  assert.deepEqual(shown(doc, styleSpans(doc, [{ from: 0, to: 2, kind: 'strong' }]).inline), [
    'strong 1-2 "<@1>"'
  ])
})

test('a text style across lines gives one piece per line, never the line break', () => {
  const doc = docOf('**a\nb**\nc')
  assert.deepEqual(shown(doc, styleSpans(doc, [{ from: 0, to: 7, kind: 'strong' }]).inline), [
    'strong 1-4 "**a"',
    'strong 6-9 "b**"'
  ])
  // A range covering only a line break styles nothing.
  assert.deepEqual(styleSpans(doc, [{ from: 3, to: 4, kind: 'strong' }]).inline, [])
})

test('line styles cover every line they touch, empty lines inside included, and no other', () => {
  const fence = docOf('before\n```\na\n\nb\n```\nafter')
  // Lines: before(0) ```(1) a(2) ''(3) b(4) ```(5) after(6); the fence is wire 7-19.
  const { lines } = styleSpans(fence, [{ from: 7, to: 19, kind: 'codeBlock' }])
  const index = (pos) => {
    let i = 0
    let found = -1
    fence.forEach((_p, at) => {
      if (at === pos) found = i
      i++
    })
    return found
  }
  assert.deepEqual(
    lines.map((l) => index(l.from)),
    [1, 2, 3, 4, 5]
  )
  for (const l of lines) {
    assert.equal(l.kind, 'codeBlock')
    assert.equal(l.to - l.from, fence.nodeAt(l.from).nodeSize)
  }
  const quote = docOf('> a\n> <@1>\nnot')
  assert.deepEqual(
    shown(quote, styleSpans(quote, [{ from: 0, to: 10, kind: 'blockQuote' }]).lines),
    ['blockQuote 0-5 "> a"', 'blockQuote 5-10 "> <@1>"']
  )
  const heading = docOf('x\n# h\ny')
  assert.deepEqual(
    shown(heading, styleSpans(heading, [{ from: 2, to: 5, kind: 'heading' }]).lines),
    ['heading 3-8 "# h"']
  )
})

// The decorations the plugin shows, as `class from-to "text"`, sorted.
function decorations(state) {
  const { doc } = state
  return markdownStyleKey
    .getState(state)
    .decorations.find()
    .map(
      (d) => `${d.type.attrs.class} ${d.from}-${d.to} ${JSON.stringify(textAt(doc, d.from, d.to))}`
    )
    .sort()
}

function styled(marked, options) {
  const state = stateFrom(marked, options)
  return state.reconfigure({ plugins: [...state.plugins, markdownStylePlugin(FAST)] })
}

test('decorations: text kinds inline, line kinds on the paragraph, one class per kind', () => {
  const state = styled('**b** `c`\n> q\n```\nx\n```\n# h')
  assert.deepEqual(decorations(state), [
    'md-code 7-10 "`c`"',
    'md-code-block 16-21 "```"',
    'md-code-block 21-24 "x"',
    'md-code-block 24-29 "```"',
    'md-heading 29-34 "# h"',
    'md-marker 1-3 "**"',
    'md-marker 12-13 ">"',
    'md-marker 17-20 "```"',
    'md-marker 25-28 "```"',
    'md-marker 30-31 "#"',
    'md-marker 4-6 "**"',
    'md-marker 7-8 "`"',
    'md-marker 9-10 "`"',
    'md-quote 11-16 "> q"',
    'md-strong 1-6 "**b**"'
  ])
  for (const d of markdownStyleKey.getState(state).decorations.find()) {
    const inline = d.to - d.from !== state.doc.resolve(d.from).nodeAfter?.nodeSize
    assert.ok(Object.values(STYLE_CLASS).includes(d.type.attrs.class))
    if (['md-quote', 'md-heading', 'md-code-block'].includes(d.type.attrs.class))
      assert.equal(inline, false, `${d.type.attrs.class} is on the paragraph`)
  }
})

test('the decorations are the ones markdownDecorations builds for the document', () => {
  const state = styled('a **b** <@1> ~~c~~')
  assert.deepEqual(
    markdownStyleKey
      .getState(state)
      .decorations.find()
      .map((d) => [d.from, d.to, d.type.attrs.class]),
    markdownDecorations(state.doc)
      .find()
      .map((d) => [d.from, d.to, d.type.attrs.class])
  )
})

test('typing the closing marker styles at once; deleting it unstyles at once', () => {
  let state = styled('')
  state = type(state, '**test')
  assert.deepEqual(decorations(state), [])
  // One star closes an italic, as it renders: a plain star, then *test*.
  state = type(state, '*')
  const italic = ['md-em 2-8 "*test*"', 'md-marker 2-3 "*"', 'md-marker 7-8 "*"']
  assert.deepEqual(decorations(state), italic)
  state = type(state, '*')
  assert.deepEqual(decorations(state), [
    'md-marker 1-3 "**"',
    'md-marker 7-9 "**"',
    'md-strong 1-9 "**test**"'
  ])
  state = state.apply(state.tr.delete(8, 9).setTime(tick()))
  assert.equal(toWire(state.doc), '**test*')
  assert.deepEqual(decorations(state), italic)
  state = state.apply(state.tr.delete(7, 8).setTime(tick()))
  assert.equal(toWire(state.doc), '**test')
  assert.deepEqual(decorations(state), [])
})

test('only a document change parses again: a selection change keeps the same decorations', () => {
  let state = styled('**a** b‸')
  const before = markdownStyleKey.getState(state)
  state = state.apply(state.tr.setSelection(TextSelection.create(state.doc, 2)))
  assert.equal(markdownStyleKey.getState(state), before)
  state = state.apply(state.tr.setMeta('anything', true))
  assert.equal(markdownStyleKey.getState(state), before)
  state = type(state, 'x')
  assert.notEqual(markdownStyleKey.getState(state), before)
})

test('styling never changes the document, the selection or the undo steps', () => {
  // The same edits with and without the styling plugin, step by step.
  const steps = [
    (s) => type(s, '**a**'),
    (s) => run(s, insertText(' <@1> ')),
    (s) => type(s, '`x`'),
    (s) => s.apply(s.tr.setSelection(TextSelection.create(s.doc, 3, 4))),
    (s) => run(s, toggleMarker(FORMAT_MARKERS.italic)),
    (s) => undoOnce(s),
    (s) => undoOnce(s),
    (s) => undoOnce(s)
  ]
  let plain = stateFrom('', { undoable: true })
  let withStyle = plain.reconfigure({ plugins: [...plain.plugins, markdownStylePlugin(FAST)] })
  for (const step of steps) {
    plain = step(plain)
    withStyle = step(withStyle)
    assert.equal(show(withStyle), show(plain))
    assert.ok(withStyle.doc.eq(plain.doc))
    assert.equal(undoDepth(withStyle), undoDepth(plain))
  }
  assert.ok(decorations(withStyle).length > 0)
})

test('typing **a** then undoing steps back exactly as it does without styling', () => {
  const walk = (state) => {
    state = type(state, '**a**')
    const seen = [show(state)]
    while (undoDepth(state) > 0) {
      state = undoOnce(state)
      seen.push(show(state))
    }
    return seen
  }
  const plain = stateFrom('', { undoable: true })
  const withStyle = plain.reconfigure({ plugins: [...plain.plugins, markdownStylePlugin(FAST)] })
  assert.deepEqual(walk(withStyle), walk(plain))
})

test('a fresh state (as after a send) styles its document from the start', () => {
  const state = styled('**x**')
  const fresh = EditorState.create({
    doc: state.doc,
    selection: state.selection,
    plugins: state.plugins
  })
  assert.deepEqual(decorations(fresh), decorations(state))
  assert.ok(decorations(fresh).length > 0)
})

test('the plugin sits with the document rules in the shared plugin order', () => {
  // Without the composer's other plugins it still works on its own.
  const state = EditorState.create({
    schema,
    doc: docOf('__u__'),
    plugins: [...composerPlugins(), markdownStylePlugin(FAST)]
  })
  assert.deepEqual(decorations(state), [
    'md-marker 1-3 "__"',
    'md-marker 4-6 "__"',
    'md-u 1-6 "__u__"'
  ])
})

// ── Slow parses wait for a pause in typing ───────────────────────────────

// A clock that moves on `cost` ms each time it is read, so every parse takes
// `cost` ms.
function clockOf(cost) {
  const clock = { t: 0, cost, now: () => (clock.t += clock.cost) - clock.cost }
  return clock
}

// Timers that run only when the test says so.
function timersOf() {
  const pending = new Map()
  let next = 0
  return {
    pending,
    schedule: (fn, ms) => (pending.set(++next, { fn, ms }), next),
    cancel: (id) => pending.delete(id),
    delays: () => [...pending.values()].map((t) => t.ms),
    run() {
      const due = [...pending.values()]
      pending.clear()
      for (const t of due) t.fn()
    }
  }
}

// Just enough of an EditorView for the plugin's view: state, dispatch (which
// updates the plugin views as the real one does), composing, destroy.
function viewOf(state) {
  const view = {
    state,
    composing: false,
    isDestroyed: false,
    dispatched: 0,
    dispatch(tr) {
      const prev = view.state
      view.state = prev.apply(tr)
      view.dispatched++
      for (const v of views) v.update?.(view, prev)
    },
    destroy() {
      view.isDestroyed = true
      for (const v of views) v.destroy?.()
    }
  }
  const views = state.plugins.filter((p) => p.spec.view).map((p) => p.spec.view(view))
  return view
}

function deferring(marked, cost) {
  const clock = clockOf(cost)
  const timers = timersOf()
  const base = stateFrom(marked, { undoable: true })
  const plugin = markdownStylePlugin({ now: clock.now, ...timers })
  const view = viewOf(base.reconfigure({ plugins: [...base.plugins, plugin] }))
  const typeIn = (text) => {
    for (const ch of text) view.dispatch(view.state.tr.insertText(ch).setTime(tick()))
  }
  const styleState = () => markdownStyleKey.getState(view.state)
  const shownNow = () => decorations(view.state)
  const parsedNow = () => decorations(stateWithFreshStyle(view.state))
  return { clock, timers, view, typeIn, styleState, shownNow, parsedNow }
}

// The decorations a parse of the state's document gives.
function stateWithFreshStyle(state) {
  return EditorState.create({ doc: state.doc, plugins: [markdownStylePlugin(FAST)] })
}

test('the budget and the pause are 8 ms and 120 ms', () => {
  assert.equal(PARSE_BUDGET_MS, 8)
  assert.equal(PARSE_PAUSE_MS, 120)
})

test('styleAfter: after a fast parse an edit parses at once; after a slow one it maps and waits', () => {
  let state = stateFrom('**a** b‸')
  const fast = styleOf(state.doc, { now: clockOf(1).now })
  const slow = styleOf(state.doc, { now: clockOf(PARSE_BUDGET_MS + 1).now })
  assert.equal(fast.slow, false)
  assert.equal(slow.slow, true)
  const tr = state.tr.insertText('**c**')
  state = state.apply(tr)
  const now = clockOf(1).now
  const afterFast = styleAfter(fast, tr, { now })
  assert.deepEqual(
    [afterFast.pending, afterFast.decorations.find().length],
    [false, markdownDecorations(state.doc).find().length]
  )
  const afterSlow = styleAfter(slow, tr, { now })
  assert.equal(afterSlow.pending, true)
  assert.deepEqual(
    afterSlow.decorations.find().map((d) => [d.from, d.to]),
    slow.decorations.find().map((d) => [tr.mapping.map(d.from), tr.mapping.map(d.to)])
  )
  // The waiting parse, and a parse transaction with nothing waiting.
  const done = styleAfter(afterSlow, reparseTransaction(state), { now })
  assert.equal(done.pending, false)
  assert.equal(done.decorations.find().length, markdownDecorations(state.doc).find().length)
  assert.equal(styleAfter(done, reparseTransaction(state), { now }), done)
})

test('a fast document is styled on every keystroke and never starts a timer', () => {
  const s = deferring('‸', 1)
  for (const ch of '**a** `b`') {
    s.typeIn(ch)
    assert.equal(s.styleState().pending, false)
    assert.deepEqual(s.shownNow(), s.parsedNow())
    assert.equal(s.timers.pending.size, 0)
  }
  assert.ok(s.shownNow().includes('md-strong 1-6 "**a**"'))
})

test('after a slow parse, edits only move the styles and the parse runs after the pause', () => {
  const s = deferring('**a** b‸', 20)
  assert.equal(s.styleState().slow, true)
  s.typeIn(' **x**')
  assert.equal(s.styleState().pending, true)
  assert.deepEqual(s.timers.delays(), [PARSE_PAUSE_MS])
  // The old bold moved along; the new one is not styled yet.
  assert.deepEqual(s.shownNow(), [
    'md-marker 1-3 "**"',
    'md-marker 4-6 "**"',
    'md-strong 1-6 "**a**"'
  ])
  s.timers.run()
  assert.equal(s.styleState().pending, false)
  assert.deepEqual(s.shownNow(), s.parsedNow())
  assert.ok(s.shownNow().includes('md-strong 9-14 "**x**"'))
  // Still slow: the next edit waits again.
  assert.equal(s.styleState().slow, true)
  s.typeIn('y')
  assert.equal(s.styleState().pending, true)
})

test('a waiting parse that comes back fast styles the next keystroke at once', () => {
  const s = deferring('a‸', 20)
  s.typeIn('b')
  assert.equal(s.styleState().pending, true)
  s.clock.cost = 1
  s.timers.run()
  assert.equal(s.styleState().slow, false)
  s.typeIn(' **c**')
  assert.equal(s.styleState().pending, false)
  assert.equal(s.timers.pending.size, 0)
  assert.ok(s.shownNow().includes('md-strong 4-9 "**c**"'))
})

test('one timer at a time: each edit starts the pause again, and destroying the view clears it', () => {
  const s = deferring('x‸', 20)
  s.typeIn('a')
  const [first] = s.timers.pending.keys()
  s.typeIn('bc')
  assert.equal(s.timers.pending.size, 1)
  assert.ok(!s.timers.pending.has(first), 'the first timer was not cleared')
  assert.deepEqual(s.timers.delays(), [PARSE_PAUSE_MS])
  // A selection change is not an edit: the pause goes on.
  const [current] = s.timers.pending.keys()
  s.view.dispatch(s.view.state.tr.setSelection(TextSelection.create(s.view.state.doc, 1)))
  assert.deepEqual([...s.timers.pending.keys()], [current])
  s.view.destroy()
  assert.equal(s.timers.pending.size, 0)
})

test('the waiting parse reads the document as it is when the timer fires', () => {
  const s = deferring('a‸', 20)
  s.typeIn('b')
  // The document changes after the timer was started (without the views
  // hearing of it, so the timer stays): the parse must see the new text.
  s.view.state = s.view.state.apply(s.view.state.tr.insertText(' **late**'))
  s.timers.run()
  assert.deepEqual(s.shownNow(), s.parsedNow())
  assert.ok(s.shownNow().includes('md-strong 4-12 "**late**"'))
})

test('the waiting parse makes no undo step, keeps the selection and the document', () => {
  const s = deferring('one **two**‸', 20)
  s.typeIn(' three')
  const before = s.view.state
  s.timers.run()
  const after = s.view.state
  assert.equal(s.view.dispatched, ' three'.length + 1)
  assert.equal(after.doc, before.doc)
  assert.ok(after.selection.eq(before.selection))
  assert.equal(undoDepth(after), undoDepth(before))
  assert.equal(show(undoOnce(after)), show(undoOnce(before)))
})

test('the waiting parse does not run while an IME composition is open; it runs with the first transaction after it', () => {
  const s = deferring('a‸', 20)
  s.typeIn('b')
  s.view.composing = true
  s.timers.run()
  assert.equal(s.view.dispatched, 1, 'parsed during the composition')
  assert.equal(s.styleState().pending, true)
  // Transactions while it is open change nothing; an edit starts the pause again.
  s.view.dispatch(s.view.state.tr)
  assert.equal(s.timers.pending.size, 0)
  s.typeIn('c')
  assert.deepEqual(s.timers.delays(), [PARSE_PAUSE_MS])
  s.timers.run()
  assert.equal(s.styleState().pending, true)
  // The composition ends; the empty transaction after it brings the parse.
  s.view.composing = false
  s.view.dispatch(s.view.state.tr)
  assert.deepEqual(s.timers.delays(), [0])
  s.timers.run()
  assert.equal(s.styleState().pending, false)
  assert.deepEqual(s.shownNow(), s.parsedNow())
})

// Every decoration inside the document, line styles on whole paragraphs.
function assertSane(state) {
  const { doc } = state
  for (const d of markdownStyleKey.getState(state).decorations.find()) {
    assert.ok(0 <= d.from && d.from < d.to && d.to <= doc.content.size, `${d.from}-${d.to}`)
    if (['md-quote', 'md-heading', 'md-code-block'].includes(d.type.attrs.class)) {
      const node = doc.nodeAt(d.from)
      assert.ok(node?.type.name === 'paragraph' && d.to === d.from + node.nodeSize)
    }
  }
}

test('while a parse waits, the moved styles stay sound: typing inside bold stays bold, deleting shrinks, nothing breaks', () => {
  const s = deferring('**bold**‸', 20)
  // Inside the bold (between "bo" and "ld").
  s.view.dispatch(s.view.state.tr.insertText('XY', 5).setTime(tick()))
  assert.ok(s.shownNow().includes('md-strong 1-11 "**boXYld**"'))
  s.view.dispatch(s.view.state.tr.delete(4, 8).setTime(tick()))
  assert.ok(s.shownNow().includes('md-strong 1-7 "**bd**"'))
  // The whole range deleted: it collapses away.
  s.view.dispatch(s.view.state.tr.delete(1, 7).setTime(tick()))
  assert.deepEqual(s.shownNow(), [])
  assertSane(s.view.state)

  const lines = deferring('> q\n```\nx\n```\n# h‸', 20)
  const tr = () => lines.view.state.tr.setTime(tick())
  // Split the quote line, join the fence's lines, split the heading.
  lines.view.dispatch(tr().split(3))
  assertSane(lines.view.state)
  const second = lines.view.state.doc.child(0).nodeSize + lines.view.state.doc.child(1).nodeSize
  lines.view.dispatch(tr().join(second + lines.view.state.doc.child(2).nodeSize))
  assertSane(lines.view.state)
  lines.view.dispatch(tr().join(second))
  assertSane(lines.view.state)
  lines.view.dispatch(tr().split(lines.view.state.doc.content.size - 2))
  assertSane(lines.view.state)
  assert.equal(lines.styleState().pending, true)
  lines.timers.run()
  assert.deepEqual(lines.shownNow(), lines.parsedNow())
})
