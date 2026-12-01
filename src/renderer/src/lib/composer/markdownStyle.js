import { Plugin, PluginKey } from '@tiptap/pm/state'
import { Decoration, DecorationSet } from '@tiptap/pm/view'

import { markdownRanges } from '../markdownParse.js'
import { inlineWireLength, toWire } from './wire.js'

// The box shows the markdown as typed, every marker kept, styled the way the
// sent message will render it: the ranges come from the same parse the
// message renderer uses, run over the document's wire text. Decorations only,
// so the document, the wire text, the selection and the history never change.

// Kinds that style whole lines (a line is a paragraph); the rest style text.
const LINE_KINDS = new Set(['heading', 'blockQuote', 'codeBlock'])

export const STYLE_CLASS = Object.freeze({
  strong: 'md-strong',
  em: 'md-em',
  u: 'md-u',
  del: 'md-del',
  inlineCode: 'md-code',
  link: 'md-link',
  marker: 'md-marker',
  heading: 'md-heading',
  blockQuote: 'md-quote',
  codeBlock: 'md-code-block'
})

function wireLength(para) {
  let length = 0
  para.forEach((node) => (length += inlineWireLength(node)))
  return length
}

// The document position of `offset` into a line's wire text. An offset inside
// a mention token (which never happens for ranges from the parse, as a token
// is one construct to it) moves out of it on the side that keeps the mention
// in the range: `side` < 0 for a start, > 0 for an end.
function posInLine(line, offset, side) {
  const { para, pos } = line
  let at = pos + 1
  if (para.childCount === 1 && para.firstChild.isText) return at + offset
  let wire = 0
  for (let i = 0; i < para.childCount; i++) {
    const child = para.child(i)
    const length = inlineWireLength(child)
    if (offset <= wire + length) {
      if (child.isText || offset === wire) return at + (offset - wire)
      if (offset === wire + length) return at + child.nodeSize
      return side < 0 ? at : at + child.nodeSize
    }
    wire += length
    at += child.nodeSize
  }
  return at
}

// The last line starting at or before wire offset `offset`.
function lineAt(lines, offset) {
  let lo = 0
  let hi = lines.length - 1
  while (lo < hi) {
    const mid = (lo + hi + 1) >> 1
    if (lines[mid].start <= offset) lo = mid
    else hi = mid - 1
  }
  return lo
}

// Ranges of the wire text (lines joined by `\n`) as document positions. Text
// kinds give one piece per line they cover; line kinds give every line they
// touch, an empty line inside them included, as the paragraph's [from, to).
export function styleSpans(doc, ranges) {
  const lines = []
  let wire = 0
  doc.forEach((para, pos) => {
    const length = wireLength(para)
    lines.push({ start: wire, end: wire + length, pos, para })
    wire += length + 1
  })
  const inline = []
  const lineStyles = []
  for (const { from, to, kind } of ranges) {
    for (let i = lineAt(lines, from); i < lines.length && lines[i].start < to; i++) {
      const line = lines[i]
      if (line.end < from) continue
      if (LINE_KINDS.has(kind)) {
        lineStyles.push({ from: line.pos, to: line.pos + line.para.nodeSize, kind })
        continue
      }
      const f = Math.max(from, line.start)
      const t = Math.min(to, line.end)
      if (f < t) {
        inline.push({
          from: posInLine(line, f - line.start, -1),
          to: posInLine(line, t - line.start, 1),
          kind
        })
      }
    }
  }
  return { inline, lines: lineStyles }
}

export function markdownDecorations(doc) {
  const { inline, lines } = styleSpans(doc, markdownRanges(toWire(doc)))
  const decorations = []
  for (const { from, to, kind } of lines)
    decorations.push(Decoration.node(from, to, { class: STYLE_CLASS[kind] }))
  for (const { from, to, kind } of inline)
    decorations.push(Decoration.inline(from, to, { class: STYLE_CLASS[kind] }))
  return DecorationSet.create(doc, decorations)
}

export const markdownStyleKey = new PluginKey('composerMarkdownStyle')

// A parse and rebuild slower than this (a long message, or one long word,
// which simple-markdown reads in quadratic time) stops styling on every
// keystroke: edits then only move the existing styles along, and the parse
// runs once typing pauses for PARSE_PAUSE_MS.
export const PARSE_BUDGET_MS = 8
export const PARSE_PAUSE_MS = 120

// The meta of the transaction that runs a parse left for the pause.
const REPARSE = 'reparse'

// The plugin's state: the decorations, whether building them took longer
// than the budget, and whether they are only mapped and wait for a parse.
export function styleOf(doc, { now, budget = PARSE_BUDGET_MS }) {
  const start = now()
  const decorations = markdownDecorations(doc)
  return { decorations, slow: now() - start > budget, pending: false }
}

// The state after a transaction: parsed now, unless the last parse was slow,
// in which case a document change only maps the decorations through it.
// `now` is the clock (milliseconds).
export function styleAfter(value, tr, { now, budget = PARSE_BUDGET_MS }) {
  if (tr.getMeta(markdownStyleKey) === REPARSE)
    return value.pending ? styleOf(tr.doc, { now, budget }) : value
  if (!tr.docChanged) return value
  if (!value.slow) return styleOf(tr.doc, { now, budget })
  return { ...value, decorations: value.decorations.map(tr.mapping, tr.doc), pending: true }
}

// The transaction that runs the waiting parse: no step, so no undo entry, and
// the selection stays where it is.
export function reparseTransaction(state) {
  return state.tr.setMeta(markdownStyleKey, REPARSE).setMeta('addToHistory', false)
}

// Runs the waiting parse once edits pause, one timer at a time: each edit
// starts the pause again. Not while an IME composition is open; then the
// parse runs with the first transaction after it ends.
function pauseView(view, { pause, schedule, cancel }) {
  let timer = null
  let afterComposition = false
  const stop = () => {
    if (timer !== null) cancel(timer)
    timer = null
  }
  const fire = () => {
    timer = null
    if (view.isDestroyed) return
    if (view.composing) afterComposition = true
    else view.dispatch(reparseTransaction(view.state))
  }
  return {
    update(view, prevState) {
      if (!markdownStyleKey.getState(view.state).pending) {
        stop()
        afterComposition = false
      } else if (view.state.doc !== prevState.doc) {
        stop()
        afterComposition = false
        timer = schedule(fire, pause)
      } else if (afterComposition && !view.composing) {
        afterComposition = false
        // Not from inside this update: the view is still applying the state.
        timer = schedule(fire, 0)
      }
    },
    destroy: stop
  }
}

// `now`, `schedule` and `cancel` are the clock and timer (injected by tests).
export function markdownStylePlugin({
  now = () => performance.now(),
  budget = PARSE_BUDGET_MS,
  pause = PARSE_PAUSE_MS,
  schedule = (fn, ms) => setTimeout(fn, ms),
  cancel = (id) => clearTimeout(id)
} = {}) {
  return new Plugin({
    key: markdownStyleKey,
    state: {
      init: (_config, state) => styleOf(state.doc, { now, budget }),
      apply: (tr, value) => styleAfter(value, tr, { now, budget })
    },
    view: (view) => pauseView(view, { pause, schedule, cancel }),
    props: {
      decorations: (state) => markdownStyleKey.getState(state).decorations
    }
  })
}
