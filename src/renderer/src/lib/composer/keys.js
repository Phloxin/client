import { keydownHandler } from '@tiptap/pm/keymap'
import { Plugin, PluginKey } from '@tiptap/pm/state'

import {
  deleteMentionBackward,
  deleteMentionForward,
  FORMAT_MARKERS,
  splitLine,
  toggleMarker
} from './commands.js'

// Keys both boxes share. Enter, ArrowUp, Escape and Tab differ
// per box and stay with the view. Mod is Cmd on macOS, Ctrl elsewhere. Shift
// with Backspace or Delete deletes as without it, as in a textarea.
export const COMPOSER_KEYS = Object.freeze({
  Backspace: deleteMentionBackward,
  'Shift-Backspace': deleteMentionBackward,
  Delete: deleteMentionForward,
  'Shift-Delete': deleteMentionForward,
  'Shift-Enter': splitLine,
  'Mod-b': toggleMarker(FORMAT_MARKERS.bold),
  'Mod-i': toggleMarker(FORMAT_MARKERS.italic),
  'Mod-u': toggleMarker(FORMAT_MARKERS.underline),
  'Mod-e': toggleMarker(FORMAT_MARKERS.code),
  'Mod-Shift-x': toggleMarker(FORMAT_MARKERS.strike)
})

export const composerKeysKey = new PluginKey('composerKeys')

export function composerKeysPlugin() {
  return new Plugin({
    key: composerKeysKey,
    props: { handleKeyDown: keydownHandler(COMPOSER_KEYS) }
  })
}
