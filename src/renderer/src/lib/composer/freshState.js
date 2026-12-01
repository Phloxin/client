import { EditorState } from '@tiptap/pm/state'

// The same document, selection and plugins with every plugin's state started
// over, as a newly mounted box has it: nothing to undo or redo. A box that has
// just been sent and emptied starts here, so Ctrl+Z cannot bring the sent text
// back.
export function freshState(state) {
  return EditorState.create({ doc: state.doc, selection: state.selection, plugins: state.plugins })
}
