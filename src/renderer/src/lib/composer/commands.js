import { Fragment, Slice } from '@tiptap/pm/model'
import { TextSelection } from '@tiptap/pm/state'

import { isolateHistory } from './historyIsolation.js'
import { normalizeLineEndings } from './wire.js'

// ProseMirror commands, `(state, dispatch) => boolean`, for the view to bind.
// Every programmatic edit is one transaction, so it is one undo step, kept
// apart from the edits before and after it.

export const FORMAT_MARKERS = Object.freeze({
  bold: '**',
  italic: '*',
  underline: '__',
  code: '`',
  strike: '~~'
})

// Plain text as lines: one paragraph per line, open at both ends so the first
// and last lines join the line they are inserted into. Every line is kept,
// blank ones included (ProseMirror's default text paste collapses runs of
// newlines).
export function plainTextSlice(text, schema) {
  if (!text) return Slice.empty
  const { paragraph } = schema.nodes
  const lines = normalizeLineEndings(text).split('\n')
  const paragraphs = lines.map((line) => paragraph.create(null, line ? schema.text(line) : null))
  return new Slice(Fragment.from(paragraphs), 1, 1)
}

// Replace the selection with text (emoji, imperative insertText); the caret
// ends after it.
export const insertText = (text) => (state, dispatch) => {
  if (!text) return false
  if (dispatch) {
    const tr = state.tr.replaceSelection(plainTextSlice(text, state.schema))
    dispatch(isolateHistory(tr).scrollIntoView())
  }
  return true
}

// Replace exactly the typed `@query` (`range`) with a mention node and one
// space, caret after the space. Unlike the stock Mention command, a space that
// already follows is not swallowed.
export const insertMention = (range, id) => (state, dispatch) => {
  const $from = state.doc.resolve(range.from)
  if (!$from.parent.isTextblock || !$from.sameParent(state.doc.resolve(range.to))) return false
  if (dispatch) {
    const { schema } = state
    const mention = schema.nodes.mention.create({ id: String(id) })
    const tr = state.tr.replaceWith(range.from, range.to, [mention, schema.text(' ')])
    tr.setSelection(TextSelection.create(tr.doc, range.from + mention.nodeSize + 1))
    dispatch(isolateHistory(tr).scrollIntoView())
  }
  return true
}

// Leaf text for a mention when reading markers: never part of a marker.
const LEAF = '\ufffc'

function textBefore($pos, length) {
  if ($pos.parentOffset < length) return null
  return $pos.parent.textBetween($pos.parentOffset - length, $pos.parentOffset, '', LEAF)
}

function textAfter($pos, length) {
  if ($pos.parent.content.size - $pos.parentOffset < length) return null
  return $pos.parent.textBetween($pos.parentOffset, $pos.parentOffset + length, '', LEAF)
}

// Wrap the selection in `marker`, or unwrap it when the marker sits directly
// outside both ends (the textarea's rule). The selection stays on the same
// text, direction kept.
export const toggleMarker = (marker) => (state, dispatch) => {
  const { selection } = state
  // Select-all and block selections reach outside the lines; use the text inside.
  const range =
    selection instanceof TextSelection
      ? selection
      : TextSelection.between(selection.$from, selection.$to)
  const { from, to } = range
  if (dispatch) {
    const len = marker.length
    const wrapped = textBefore(range.$from, len) === marker && textAfter(range.$to, len) === marker
    const tr = state.tr
    let start, end
    if (wrapped) {
      tr.delete(to, to + len).delete(from - len, from)
      start = from - len
      end = to - len
    } else {
      tr.insertText(marker, to).insertText(marker, from)
      start = from + len
      end = to + len
    }
    const backward = range.anchor > range.head
    tr.setSelection(TextSelection.create(tr.doc, backward ? end : start, backward ? start : end))
    dispatch(isolateHistory(tr).scrollIntoView())
  }
  return true
}

// Shift+Enter: replace the selection with a line break (a new paragraph).
export const splitLine = (state, dispatch) => {
  if (dispatch) {
    const tr = state.tr
    if (!state.selection.empty) tr.deleteSelection()
    const pos = tr.selection.from
    tr.split(pos)
    tr.setSelection(TextSelection.create(tr.doc, pos + 2))
    dispatch(tr.scrollIntoView())
  }
  return true
}

// Backspace directly after a mention removes the whole node in one step.
// Anywhere else it returns false and the key keeps its normal behaviour.
export const deleteMentionBackward = (state, dispatch) => {
  const $cursor = state.selection.$cursor
  const node = $cursor?.nodeBefore
  if (node?.type.name !== 'mention') return false
  if (dispatch) dispatch(state.tr.delete($cursor.pos - node.nodeSize, $cursor.pos).scrollIntoView())
  return true
}

// Delete directly before a mention, likewise.
export const deleteMentionForward = (state, dispatch) => {
  const $cursor = state.selection.$cursor
  const node = $cursor?.nodeAfter
  if (node?.type.name !== 'mention') return false
  if (dispatch) dispatch(state.tr.delete($cursor.pos, $cursor.pos + node.nodeSize).scrollIntoView())
  return true
}
