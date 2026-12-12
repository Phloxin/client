import { Extension } from '@tiptap/core'
import { Plugin, PluginKey } from '@tiptap/pm/state'

import { isEmptyDoc } from './wire.js'

// The keys that differ per box: Enter sends or saves, a bare ArrowUp in an
// empty box edits the last message, Escape. Each handler returns true when it
// took the key; otherwise the key keeps its normal behaviour.
//
// At the default priority, after the mention popup's Suggestion plugin (101),
// so Enter, Tab and Escape reach an open popup first, and before Tiptap's core
// keymap, whose Enter would split the line.

export const boxKeysKey = new PluginKey('composerBoxKeys')

const bare = (event) => !event.shiftKey && !event.ctrlKey && !event.altKey && !event.metaKey

// `handlers()` returns the current { onEnter, onArrowUpEmpty, onEscape }.
export function boxKeysPlugin(handlers) {
  return new Plugin({
    key: boxKeysKey,
    props: {
      handleKeyDown(view, event) {
        const { onEnter, onArrowUpEmpty, onEscape } = handlers()
        // Shift+Enter is the shared new-line key; any other Enter is the box's,
        // modifiers included, as in the textarea.
        if (event.key === 'Enter' && !event.shiftKey) return onEnter?.() === true
        // Only a bare ArrowUp, and only with no content at all: a draft of
        // blank lines keeps its caret movement.
        if (event.key === 'ArrowUp' && bare(event) && isEmptyDoc(view.state.doc)) {
          return onArrowUpEmpty?.() === true
        }
        if (event.key === 'Escape') return onEscape?.() === true
        return false
      }
    }
  })
}

export function boxKeysExtension(handlers) {
  return Extension.create({
    name: 'composerBoxKeys',
    addProseMirrorPlugins: () => [boxKeysPlugin(handlers)]
  })
}
