import assert from 'node:assert/strict'
import test from 'node:test'

import { Editor } from '@tiptap/core'
import { Placeholder, UndoRedo } from '@tiptap/extensions'
import { EditorState, TextSelection } from '@tiptap/pm/state'

import { boxKeysExtension, boxKeysKey, boxKeysPlugin } from './boxKeys.js'
import { composerExtensions } from './extensions.js'
import { mentionPopup } from './mentionPopup.js'
import { stateFrom } from './testkit.mjs'

const KEY_CODES = { Enter: 13, Escape: 27, ArrowUp: 38, ArrowDown: 40, Tab: 9, Backspace: 8 }

function keydown(key, { ctrl = false, shift = false, alt = false, meta = false } = {}) {
  return {
    type: 'keydown',
    key,
    keyCode: KEY_CODES[key] ?? key.toUpperCase().charCodeAt(0),
    ctrlKey: ctrl,
    shiftKey: shift,
    altKey: alt,
    metaKey: meta,
    preventDefault() {}
  }
}

const viewOf = (state) => {
  const view = {
    state,
    composing: false,
    editable: true,
    dispatch: (tr) => (view.state = view.state.apply(tr))
  }
  return view
}

// The box handlers, recording each call and answering `answer`.
function handlers(answer = true) {
  const calls = []
  const record = (name) => () => {
    calls.push(name)
    return answer
  }
  return {
    calls,
    current: {
      onEnter: record('enter'),
      onArrowUpEmpty: record('arrowUp'),
      onEscape: record('escape')
    }
  }
}

function press(marked, event, answer = true) {
  const h = handlers(answer)
  const handled = boxKeysPlugin(() => h.current).props.handleKeyDown(
    viewOf(stateFrom(marked)),
    event
  )
  return { handled, calls: h.calls }
}

test('Enter calls onEnter, which decides whether the key is taken', () => {
  assert.deepEqual(press('hi‸', keydown('Enter')), { handled: true, calls: ['enter'] })
  assert.deepEqual(press('hi‸', keydown('Enter'), false), { handled: false, calls: ['enter'] })
  // Anything but true leaves the key alone.
  assert.deepEqual(press('hi‸', keydown('Enter'), null), { handled: false, calls: ['enter'] })
})

test('Enter with Ctrl or Alt is still the box’s Enter, as in the textarea; Shift+Enter is not', () => {
  for (const mods of [{ ctrl: true }, { alt: true }, { meta: true }]) {
    assert.deepEqual(press('hi‸', keydown('Enter', mods)).calls, ['enter'], JSON.stringify(mods))
  }
  assert.deepEqual(press('hi‸', keydown('Enter', { shift: true })), { handled: false, calls: [] })
  assert.deepEqual(press('hi‸', keydown('Enter', { shift: true, ctrl: true })).calls, [])
})

test('a bare ArrowUp in a document with no content calls onArrowUpEmpty', () => {
  assert.deepEqual(press('‸', keydown('ArrowUp')), { handled: true, calls: ['arrowUp'] })
  assert.deepEqual(press('‸', keydown('ArrowUp'), false), { handled: false, calls: ['arrowUp'] })
})

test('ArrowUp with any modifier is left to the caret', () => {
  for (const mods of [{ shift: true }, { ctrl: true }, { alt: true }, { meta: true }]) {
    assert.deepEqual(
      press('‸', keydown('ArrowUp', mods)),
      { handled: false, calls: [] },
      JSON.stringify(mods)
    )
  }
})

test('ArrowUp in a blank but not empty document is left to the caret', () => {
  for (const marked of ['\n‸', ' ‸', '‸\n', '<@1>‸', 'x‸']) {
    assert.deepEqual(
      press(marked, keydown('ArrowUp')),
      { handled: false, calls: [] },
      JSON.stringify(marked)
    )
  }
})

test('Escape calls onEscape, which decides whether the key is taken', () => {
  assert.deepEqual(press('hi‸', keydown('Escape')), { handled: true, calls: ['escape'] })
  assert.deepEqual(press('hi‸', keydown('Escape'), false), { handled: false, calls: ['escape'] })
})

test('other keys are not taken and call nothing', () => {
  for (const event of [keydown('ArrowDown'), keydown('Tab'), keydown('Backspace'), keydown('a')]) {
    assert.deepEqual(press('‸', event), { handled: false, calls: [] }, event.key)
  }
})

test('handlers are read at key time, so the box can change them without rebuilding', () => {
  const h = handlers()
  const plugin = boxKeysPlugin(() => h.current)
  const view = viewOf(stateFrom('hi‸'))
  plugin.props.handleKeyDown(view, keydown('Enter'))
  h.current = { onEnter: () => (h.calls.push('later'), true) }
  plugin.props.handleKeyDown(view, keydown('Enter'))
  assert.deepEqual(h.calls, ['enter', 'later'])
})

// ── Order in a box's real extension list ────────────────────────────────────

const CONTENT = {
  type: 'doc',
  content: [{ type: 'paragraph', content: [{ type: 'text', text: '@al' }] }]
}

// The plugins of the list a box builds, with the caret after "@al".
function setup() {
  const popup = mentionPopup({
    getRoster: () => [{ id: 3, name: 'alfred' }],
    getAnchorRect: () => null,
    onState() {}
  })
  const h = handlers()
  const extensions = [
    ...composerExtensions({ mention: { suggestion: popup.suggestion } }),
    UndoRedo,
    Placeholder,
    boxKeysExtension(() => h.current)
  ]
  const editor = new Editor({ element: null, extensions, content: CONTENT })
  editor.isFocused = true
  const plugins = editor.extensionManager.plugins
  let state = EditorState.create({
    schema: editor.schema,
    doc: editor.state.doc,
    selection: TextSelection.create(editor.state.doc, 4),
    plugins
  })
  // Let the plugins see the state once, as a view would.
  state = state.apply(state.tr)
  return { popup, plugins, state }
}

function takers({ plugins, state }, event) {
  const out = []
  plugins.forEach((plugin, index) => {
    const handler = plugin.props.handleKeyDown
    if (handler && handler.call(plugin, viewOf(state), event)) out.push({ index, key: plugin.key })
  })
  return out
}

test('Enter reaches the box before Tiptap’s core keymap, which would split the line', () => {
  const s = setup()
  const found = takers(s, keydown('Enter'))
  assert.equal(found[0].key, boxKeysKey.key)
  assert.ok(found.length > 1, 'the core keymap also wants Enter, later in the list')
})

test('with the popup open, Enter reaches the popup before the box', () => {
  const s = setup()
  const picked = []
  // What Suggestion's view does when the query starts.
  s.popup.suggestion
    .render()
    .onStart({ query: 'al', command: (p) => picked.push(p.id), editor: null })
  const found = takers(s, keydown('Enter'))
  const popupIndex = s.plugins.findIndex((p) => p.spec.key === s.popup.suggestion.pluginKey)
  assert.equal(found[0].index, popupIndex)
  assert.ok(popupIndex < s.plugins.findIndex((p) => p.spec.key === boxKeysKey))
  assert.deepEqual(picked.slice(0, 1), [3])
})
