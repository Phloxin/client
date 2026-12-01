import { TextSelection } from '@tiptap/pm/state'

import { plainTextSlice } from './commands.js'

// Drop text at document position `pos` as ProseMirror drops a drag that
// carries only plain text, so a drop of foreign HTML lands exactly as its
// text alone would: every line kept (the paste slice), the dropped text
// selected afterwards. A drop from outside copies, so whatever was selected
// before stays. Like a paste it is the user's edit, not a programmatic one,
// so its undo step is not isolated.
//
// ProseMirror first looks for the nearest point the slice fits (`dropPoint`);
// lines of text fit anywhere inside a line and nowhere between lines, so that
// never moves a drop here.
export const dropText = (text, pos) => (state, dispatch) => {
  const tr = state.tr.replaceRange(pos, pos, plainTextSlice(text, state.schema))
  if (tr.doc.eq(state.doc)) return false
  if (dispatch) {
    const $end = tr.doc.resolve(tr.mapping.map(pos))
    tr.setSelection(TextSelection.between(tr.doc.resolve(pos), $end))
    dispatch(tr.setMeta('uiEvent', 'drop'))
  }
  return true
}
