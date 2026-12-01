import assert from 'node:assert/strict'
import test from 'node:test'

import { Editor } from '@tiptap/core'
import { Placeholder, UndoRedo } from '@tiptap/extensions'
import { EditorState, TextSelection } from '@tiptap/pm/state'

import { deleteMentionBackward, deleteMentionForward, splitLine } from './commands.js'
import { composerExtensions } from './extensions.js'
import { historyIsolationKey } from './historyIsolation.js'
import { COMPOSER_KEYS, composerKeysKey, composerKeysPlugin } from './keys.js'
import { normalFormKey } from './normalForm.js'
import { show, stateFrom } from './testkit.mjs'

const KEY_CODES = { Backspace: 8, Delete: 46, Enter: 13, Tab: 9, Escape: 27, ArrowUp: 38 }

// A keydown as the browser reports it. Tests run on Linux, where Mod is Ctrl.
function keydown(key, { ctrl = false, shift = false, alt = false, meta = false } = {}) {
  const keyCode = KEY_CODES[key] ?? key.toUpperCase().charCodeAt(0)
  return {
    type: 'keydown',
    key: shift && key.length === 1 ? key.toUpperCase() : key,
    keyCode,
    ctrlKey: ctrl,
    shiftKey: shift,
    altKey: alt,
    metaKey: meta,
    preventDefault() {}
  }
}

// A stand-in view: the state, and a dispatch that applies to it.
function viewOf(state) {
  const view = {
    state,
    composing: false,
    editable: true,
    dispatch: (tr) => (view.state = view.state.apply(tr))
  }
  return view
}

const keysHandler = composerKeysPlugin().props.handleKeyDown

function press(marked, event) {
  const view = viewOf(stateFrom(marked))
  const handled = keysHandler(view, event)
  return { handled, after: show(view.state) }
}

test('each shared key maps to its command', () => {
  assert.deepEqual(Object.keys(COMPOSER_KEYS).sort(), [
    'Backspace',
    'Delete',
    'Mod-Shift-x',
    'Mod-b',
    'Mod-e',
    'Mod-i',
    'Mod-u',
    'Shift-Backspace',
    'Shift-Delete',
    'Shift-Enter'
  ])
  assert.equal(COMPOSER_KEYS.Backspace, deleteMentionBackward)
  assert.equal(COMPOSER_KEYS['Shift-Backspace'], deleteMentionBackward)
  assert.equal(COMPOSER_KEYS.Delete, deleteMentionForward)
  assert.equal(COMPOSER_KEYS['Shift-Delete'], deleteMentionForward)
  assert.equal(COMPOSER_KEYS['Shift-Enter'], splitLine)
})

test('Backspace after a mention and Delete before one remove it whole', () => {
  assert.deepEqual(press('a <@1>‸ b', keydown('Backspace')), { handled: true, after: 'a ‸ b' })
  assert.deepEqual(press('a ‸<@1> b', keydown('Delete')), { handled: true, after: 'a ‸ b' })
})

test('Shift+Backspace and Shift+Delete remove a mention whole too, as in a textarea', () => {
  assert.deepEqual(press('a <@1>‸ b', keydown('Backspace', { shift: true })), {
    handled: true,
    after: 'a ‸ b'
  })
  assert.deepEqual(press('a ‸<@1> b', keydown('Delete', { shift: true })), {
    handled: true,
    after: 'a ‸ b'
  })
  assert.equal(press('ab‸', keydown('Backspace', { shift: true })).handled, false)
  assert.equal(press('‸ab', keydown('Delete', { shift: true })).handled, false)
})

test('Backspace and Delete elsewhere are left to the normal handling', () => {
  assert.equal(press('ab‸', keydown('Backspace')).handled, false)
  assert.equal(press('‸ab', keydown('Delete')).handled, false)
  assert.equal(press('<@1> ‸', keydown('Backspace')).handled, false)
})

test('Backspace or Delete with Ctrl or Alt next to a mention are not taken', () => {
  for (const mods of [{ ctrl: true }, { alt: true }, { ctrl: true, shift: true }]) {
    const label = JSON.stringify(mods)
    assert.equal(press('a <@1>‸ b', keydown('Backspace', mods)).handled, false, label)
    assert.equal(press('a ‸<@1> b', keydown('Delete', mods)).handled, false, label)
  }
})

test('Shift+Enter is a new line', () => {
  assert.deepEqual(press('ab‸cd', keydown('Enter', { shift: true })), {
    handled: true,
    after: 'ab\n‸cd'
  })
})

test('the format hotkeys wrap with today’s markers', () => {
  for (const [key, marker, mods] of [
    ['b', '**', { ctrl: true }],
    ['i', '*', { ctrl: true }],
    ['u', '__', { ctrl: true }],
    ['e', '`', { ctrl: true }],
    ['x', '~~', { ctrl: true, shift: true }]
  ]) {
    assert.deepEqual(press('«t»', keydown(key, mods)), {
      handled: true,
      after: `${marker}«t»${marker}`
    })
  }
})

test('box keys and other combinations are not taken', () => {
  for (const event of [
    keydown('Enter'),
    keydown('Enter', { ctrl: true }),
    keydown('Tab'),
    keydown('Escape'),
    keydown('ArrowUp'),
    keydown('b', { ctrl: true, alt: true }),
    keydown('b', { ctrl: true, shift: true }),
    keydown('x', { ctrl: true }),
    keydown('b')
  ]) {
    assert.equal(press('«t»', event).handled, false, JSON.stringify(event))
  }
})

// ── Order in the real extension list ────────────────────────────────────────

const CONTENT = {
  type: 'doc',
  content: [
    {
      type: 'paragraph',
      content: [
        { type: 'text', text: 'a ' },
        { type: 'mention', attrs: { id: '1' } }
      ]
    }
  ]
}

// The plugins Tiptap builds from an extension list, in the order it hands
// them to the view, with the caret after the mention.
function pluginsOf(extensions) {
  const editor = new Editor({ element: null, extensions, content: CONTENT })
  editor.commands.setTextSelection(4)
  return { editor, plugins: editor.extensionManager.plugins }
}

// Which plugins would take the key, in order. ProseMirror asks the plugins in
// this order and stops at the first that returns true.
function takers({ editor, plugins }, event) {
  const state = EditorState.create({
    schema: editor.schema,
    doc: editor.state.doc,
    selection: TextSelection.create(editor.state.doc, 4),
    plugins
  })
  const out = []
  plugins.forEach((plugin, index) => {
    const handler = plugin.props.handleKeyDown
    if (handler && handler.call(plugin, viewOf(state), event)) out.push({ index, key: plugin.key })
  })
  return out
}

const fullList = () => [...composerExtensions(), UndoRedo, Placeholder]

test('the shared keys sit above the stock Mention, by priority', () => {
  const keys = composerExtensions().find((e) => e.name === 'composerKeys')
  const mention = composerExtensions().find((e) => e.name === 'mention')
  assert.equal(mention.config.priority, 101)
  assert.ok(keys.config.priority > 101)
})

test('Backspace after a mention reaches our keymap before Mention’s own handler', () => {
  const found = takers(pluginsOf(fullList()), keydown('Backspace'))
  assert.equal(found[0].key, composerKeysKey.key)
  // The stock Mention handler also wants the key, later in the list: the order
  // is what keeps it from running.
  assert.ok(found.length > 1)
  const without = takers(
    pluginsOf(fullList().filter((e) => e.name !== 'composerKeys')),
    keydown('Backspace')
  )
  assert.ok(without.length > 0)
  assert.notEqual(without[0].key, composerKeysKey.key)
})

test('Shift+Enter and the format keys reach our keymap first', () => {
  const list = pluginsOf(fullList())
  for (const event of [
    keydown('Enter', { shift: true }),
    // Tiptap's core keymap binds Shift-Backspace too.
    keydown('Backspace', { shift: true }),
    keydown('b', { ctrl: true }),
    keydown('x', { ctrl: true, shift: true })
  ]) {
    assert.equal(takers(list, event)[0]?.key, composerKeysKey.key, JSON.stringify(event))
  }
})

test('the normal form comes before history isolation in the plugin list', () => {
  const { plugins } = pluginsOf(fullList())
  const normal = plugins.findIndex((p) => p.key === normalFormKey.key)
  const isolation = plugins.findIndex((p) => p.key === historyIsolationKey.key)
  assert.ok(normal >= 0 && isolation >= 0)
  assert.ok(normal < isolation)
})
