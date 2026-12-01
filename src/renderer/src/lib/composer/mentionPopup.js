import { PluginKey } from '@tiptap/pm/state'

import { insertMention } from './commands.js'
import { mentionMatches } from './mentionQuery.js'

// The mention popup: the Suggestion options for a box's Mention, and the
// state the box renders the app's MentionList from.
//
// The popup is open while the typed @query has matches and the editor has
// focus, so the keys go to it exactly while it shows: arrows move, Enter and
// Tab pick, Escape closes, Shift+Enter is never taken (a new line). A pick
// replaces the @query with the mention node and one space (insertMention); the
// stock command would swallow a space that already follows.
//
// `getRoster()` is the current roster, `getAnchorRect(editor)` the rect a popup
// fixed to the window is placed from, and `onState(state | null)` is told every
// change: { matches, index, pick(i), setIndex(i), anchorRect }.
export function mentionPopup({ getRoster, getAnchorRect, onState }) {
  // { query, command, editor, matches, index } while open.
  let open = null

  const emit = () =>
    onState(
      open && {
        matches: open.matches,
        index: open.index,
        pick,
        setIndex,
        anchorRect: getAnchorRect(open.editor)
      }
    )

  const pick = (i) => {
    const match = open?.matches[i]
    if (match) open.command({ id: match.id })
  }

  const setIndex = (i) => {
    if (!open || i === open.index || !open.matches[i]) return
    open = { ...open, index: i }
    emit()
  }

  // Suggestion reports the same query more than once per change; the index
  // only goes back to the top when the query changes.
  const show = ({ query, command, editor }) => {
    const matches = mentionMatches(query, getRoster())
    if (!matches.length) return close()
    const index = open?.query === query ? Math.min(open.index, matches.length - 1) : 0
    open = { query, command, editor, matches, index }
    emit()
  }

  const close = () => {
    if (!open) return
    open = null
    emit()
  }

  const onKeyDown = ({ event }) => {
    if (!open) return false
    const { key } = event
    if (key === 'ArrowDown' || key === 'ArrowUp') {
      const n = open.matches.length
      open = { ...open, index: (open.index + (key === 'ArrowDown' ? 1 : -1) + n) % n }
      emit()
      return true
    }
    if ((key === 'Enter' && !event.shiftKey) || key === 'Tab') {
      pick(open.index)
      return true
    }
    return false
  }

  return {
    suggestion: {
      pluginKey: new PluginKey('composerMentionPopup'),
      command: ({ editor, range, props }) =>
        insertMention(range, props.id)(editor.state, editor.view.dispatch),
      shouldShow: ({ editor, query }) =>
        editor.isFocused && mentionMatches(query, getRoster()).length > 0,
      render: () => ({ onStart: show, onUpdate: show, onExit: close, onKeyDown })
    },
    // The roster changed under an open popup: list it again.
    refresh: () => open && show(open),
    isOpen: () => open != null
  }
}
