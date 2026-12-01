import { Slice } from '@tiptap/pm/model'
import { Plugin, PluginKey, TextSelection } from '@tiptap/pm/state'

import { inlineWireLength, lineToWire, linesFromWire, normalizeLineEndings } from './wire.js'

// The document is always in wire normal form: doc ≡ fromWire(toWire(doc)).
// A standalone `@everyone` or a `<@123>` typed or pasted as text
// becomes its node, an @everyone node that stops being standalone and a mention
// whose id has no token become text, and line breaks inside a line split it.
// Each line is re-read through the same parser fromWire uses, so there is no
// second token rule.

export const normalFormKey = new PluginKey('composerNormalForm')

// The transaction that brings the lines overlapping `range` (default: all) into
// normal form, or null when they already are. The wire text does not change
// (beyond `\r\n` becoming `\n`), so the selection keeps its wire offsets; an
// end that falls inside a token that just became a node moves to just after it.
export function normalFormTransaction(state, range) {
  const { doc, schema, selection } = state
  const from = range ? range.from : 0
  const to = range ? range.to : doc.content.size
  const changes = []
  doc.forEach((para, pos) => {
    if (pos > to || pos + para.nodeSize < from) return
    const wire = lineToWire(para)
    const lines = linesFromWire(wire, schema)
    if (lines.length !== 1 || !lines[0].eq(para)) changes.push({ pos, para, wire, lines })
  })
  if (!changes.length) return null

  const tr = state.tr
  // Last line first, so the positions of the lines before it stay valid.
  for (let i = changes.length - 1; i >= 0; i--) {
    const { pos, para, lines } = changes[i]
    if (lines.length === 1) replaceDifference(tr, pos + 1, para.content, lines[0].content)
    else tr.replaceWith(pos, pos + para.nodeSize, lines)
  }
  if (selection instanceof TextSelection) {
    const map = (p) => mapThrough(tr, changes, p)
    tr.setSelection(TextSelection.create(tr.doc, map(selection.anchor), map(selection.head)))
  }
  return tr.setMeta(normalFormKey, true)
}

// Replace only the part of a line that differs, so the step stays small on a
// long line.
function replaceDifference(tr, contentStart, before, after) {
  const start = before.findDiffStart(after)
  if (start == null) return
  let { a: endA, b: endB } = before.findDiffEnd(after)
  // Repeated content can make the two ends cross the start.
  const overlap = start - Math.min(endA, endB)
  if (overlap > 0) {
    endA += overlap
    endB += overlap
  }
  tr.replace(contentStart + start, contentStart + endA, new Slice(after.cut(start, endB), 0, 0))
}

function mapThrough(tr, changes, pos) {
  const change = changes.find((c) => pos > c.pos && pos < c.pos + c.para.nodeSize)
  if (!change) return tr.mapping.map(pos)
  // Offset into the line's wire text, then into the normalised text.
  const wireOffset = wireOffsetAt(change.para, pos - change.pos - 1)
  let offset = normalizeLineEndings(change.wire.slice(0, wireOffset)).length
  let at = tr.mapping.map(change.pos, -1)
  for (const line of change.lines) {
    const length = lineToWire(line).length
    if (offset <= length) return at + 1 + offsetInLine(line, offset)
    offset -= length + 1
    at += line.nodeSize
  }
  return at - 1
}

function wireOffsetAt(para, parentOffset) {
  let wire = 0
  let at = 0
  for (let i = 0; i < para.childCount && at < parentOffset; i++) {
    const child = para.child(i)
    if (at + child.nodeSize <= parentOffset) wire += inlineWireLength(child)
    else wire += parentOffset - at // inside a text node
    at += child.nodeSize
  }
  return wire
}

function offsetInLine(line, wireOffset) {
  let wire = 0
  let at = 0
  for (let i = 0; i < line.childCount; i++) {
    const child = line.child(i)
    const length = inlineWireLength(child)
    if (wireOffset <= wire + length) {
      if (child.isText) return at + (wireOffset - wire)
      return wireOffset === wire ? at : at + child.nodeSize
    }
    wire += length
    at += child.nodeSize
  }
  return at
}

// The part of `after` that differs from `before`, in `after`'s positions.
// Unchanged lines are shared between the two documents, so this skips them by
// identity.
function changedRange(before, after) {
  const start = before.content.findDiffStart(after.content)
  if (start == null) return null
  const { a, b } = before.content.findDiffEnd(after.content)
  return { from: start, to: b + Math.max(0, start - Math.min(a, b)) }
}

function union(x, y) {
  if (!x) return y
  if (!y) return x
  return { from: Math.min(x.from, y.from), to: Math.max(x.to, y.to) }
}

// Applies the normal form after every change, checking only the lines the
// change touched. `hold(tr)` returning true defers it for that transaction (an
// IME composition must not be rewritten under the user); the deferred lines
// are normalised with the next transaction that is not held.
export function normalFormPlugin({ hold = () => false } = {}) {
  const held = (tr) => hold(tr.getMeta('appendedTransaction') || tr)
  return new Plugin({
    key: normalFormKey,
    state: {
      init: () => null,
      apply(tr, pending) {
        if (tr.getMeta(normalFormKey)) return null
        let next = pending && {
          from: tr.mapping.map(pending.from, -1),
          to: tr.mapping.map(pending.to, 1)
        }
        if (tr.docChanged && held(tr)) next = union(next, changedRange(tr.before, tr.doc))
        return next
      }
    },
    appendTransaction(transactions, oldState, newState) {
      if (transactions.some(held)) return null
      const pending = normalFormKey.getState(newState)
      const range = union(pending, changedRange(oldState.doc, newState.doc))
      if (!range) return null
      const tr = normalFormTransaction(newState, range)
      if (tr) return tr
      // Nothing to change, but the deferred range is now checked.
      return pending ? newState.tr.setMeta(normalFormKey, true) : null
    }
  })
}
