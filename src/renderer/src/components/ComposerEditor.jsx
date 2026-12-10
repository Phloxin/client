import { useEffect, useImperativeHandle, useLayoutEffect, useState } from 'react'
import { Extension } from '@tiptap/core'
import { Placeholder, UndoRedo } from '@tiptap/extensions'
import { DOMSerializer } from '@tiptap/pm/model'
import { Plugin, Selection } from '@tiptap/pm/state'
import { EditorContent, useEditor } from '@tiptap/react'
import { boxKeysExtension } from '../lib/composer/boxKeys'
import { insertText, plainTextSlice } from '../lib/composer/commands'
import { dropText } from '../lib/composer/drop'
import { composerExtensions } from '../lib/composer/extensions'
import { freshState } from '../lib/composer/freshState'
import { isolateHistory } from '../lib/composer/historyIsolation'
import { mentionPopup } from '../lib/composer/mentionPopup'
import { mentionName } from '../lib/composer/mentionQuery'
import { composerSchema } from '../lib/composer/schema'
import { fromWire, isBlank, isEmptyDoc, toWire } from '../lib/composer/wire'
import { messageCharLimit, pasteTooLong } from '../lib/messageLength'
import './ComposerEditor.css'

// The one editor behind the chat composer and the message editor, so the two
// boxes cannot behave differently. It owns its document: `initialWire` is read
// once, and the parent hears every change as wire text through `onChange` but
// never feeds it back.
//
// Props: initialWire, placeholder, disabled, roster (the clients list),
// onChange(wire), onEnter(), onArrowUpEmpty(), onEscape() (each returns true
// when it took the key), onPasteFiles(files), onPasteLongText(text),
// onMentionState(state | null), onBlur. `ref` gets focus, insertText,
// setWire, getWire, isEmpty, isBlank, clear.

// A pill's text comes from the roster as it is now (a rename, a user who
// appears), never from the node, so a pill is a node view that can be
// relabelled in place when the roster changes.
function pillViews(nameOf, pills) {
  return (node) => {
    const { id } = node.attrs
    const dom = document.createElement('span')
    dom.className = 'chat-mention'
    dom.dataset.type = 'mention'
    dom.dataset.id = id
    const pill = {
      dom,
      relabel() {
        const text = `@${nameOf(id)}`
        if (dom.textContent !== text) dom.textContent = text
      },
      update: (next) => next.type === node.type && next.attrs.id === id,
      // Our own relabelling is not an edit; a selection landing in the pill is.
      ignoreMutation: (mutation) => mutation.type !== 'selection',
      destroy: () => pills.delete(pill)
    }
    pill.relabel()
    pills.add(pill)
    return pill
  }
}

function imageFiles(data) {
  return Array.from(data.items || [])
    .filter((item) => item.kind === 'file' && item.type.startsWith('image/'))
    .map((item) => item.getAsFile())
    .filter(Boolean)
}

// HTML copied or dragged out of these editors carries this attribute on the
// element ProseMirror marks with `data-pm-slice`. That attribute alone is on
// every ProseMirror or Tiptap app's copy, whose mention spans would otherwise
// turn into mentions of our users.
const OWN_SLICE = 'data-pylon-slice'

// The schema's own serializer, with the first top-level element (where
// ProseMirror then writes `data-pm-slice`) marked as ours.
function ownSliceSerializer(schema) {
  const serializer = DOMSerializer.fromSchema(schema)
  return {
    serializeFragment(fragment, options, target) {
      const dom = serializer.serializeFragment(fragment, options, target)
      if (dom.firstChild?.nodeType === Node.ELEMENT_NODE) dom.firstChild.setAttribute(OWN_SLICE, '')
      return dom
    }
  }
}

// Pasted or dropped HTML shapes the document only when these editors wrote
// it (so a copied mention stays a mention); anything else goes in as its plain
// text, so foreign HTML can never shape the document.
function isOwnSlice(html) {
  return !!new DOMParser()
    .parseFromString(html, 'text/html')
    .querySelector(`[data-pm-slice][${OWN_SLICE}]`)
}

// Everything the editor is built from, made once per mount so the editor never
// sees new options (a changed option would make Tiptap reconfigure it). The
// plugins read the current props through `props()`; `update` keeps it current.
function createSetup(initial) {
  let latest = initial
  const props = () => latest
  const nameOf = (id) =>
    mentionName(id, (key) => props().roster?.find((c) => String(c.id) === key)?.name)
  const pills = new Set()
  let mounted = true
  const popup = mentionPopup({
    getRoster: () => props().roster,
    getAnchorRect: (editor) => editor.view.dom.getBoundingClientRect(),
    onState: (state) => mounted && props().onMentionState?.(state)
  })

  const Pills = Extension.create({
    name: 'composerPills',
    addProseMirrorPlugins: () => [
      new Plugin({ props: { nodeViews: { mention: pillViews(nameOf, pills) } } })
    ]
  })

  // The HTML of copies and drags out of the box. From the live schema: a
  // pill's copied HTML comes from its Mention options.
  const OwnSlices = Extension.create({
    name: 'composerOwnSlices',
    addProseMirrorPlugins() {
      return [
        new Plugin({ props: { clipboardSerializer: ownSliceSerializer(this.editor.schema) } })
      ]
    }
  })

  const extensions = [
    ...composerExtensions({
      mention: {
        HTMLAttributes: { class: 'chat-mention' },
        // What a copy carries: `@name` as text/plain, a pill in text/html.
        renderText: ({ node }) => `@${nameOf(node.attrs.id)}`,
        renderHTML: ({ options, node }) => [
          'span',
          options.HTMLAttributes,
          `@${nameOf(node.attrs.id)}`
        ],
        suggestion: popup.suggestion
      },
      // The normal form waits out an IME composition: rewriting the text
      // under an open composition would break it.
      holdNormalForm: (tr) => tr.getMeta('composition') != null
    }),
    UndoRedo,
    Placeholder.configure({
      placeholder: () => props().placeholder || '',
      showOnlyWhenEditable: false
    }),
    boxKeysExtension(props),
    Pills,
    OwnSlices
  ]

  const editorProps = {
    attributes: () => ({
      spellcheck: 'true',
      'aria-multiline': 'true',
      ...(props().placeholder ? { 'aria-placeholder': props().placeholder } : {})
    }),
    // ProseMirror's own text parser collapses blank lines; ours keeps every line.
    clipboardTextParser: (text, _$context, _plain, view) => plainTextSlice(text, view.state.schema),
    handleDOMEvents: {
      paste(view, event) {
        const data = event.clipboardData
        // During a composition ProseMirror leaves the paste to the browser.
        if (!data || view.composing) return false
        const files = imageFiles(data)
        if (files.length) {
          event.preventDefault()
          props().onPasteFiles?.(files)
          return true
        }
        // Text that would take the message past the server's limit goes to
        // the parent, which can send it as a file instead.
        const text = data.getData('text/plain')
        const { onPasteLongText } = props()
        if (
          text &&
          onPasteLongText &&
          pasteTooLong(toWire(view.state.doc), text, messageCharLimit())
        ) {
          event.preventDefault()
          onPasteLongText(text)
          return true
        }
        const html = data.getData('text/html')
        if (!html || isOwnSlice(html)) return false
        event.preventDefault()
        view.pasteText(text, event)
        return true
      },
      // A drop follows the paste rule. Our own HTML (a drag inside the box
      // moves its slice, mentions and all) and plain text are ProseMirror's;
      // other HTML lands as its plain text. Files are the parent's to attach
      // (the event still bubbles to it): ProseMirror would insert the text a
      // file drag carries (a path, a URI list). These handlers run on a box
      // that is not editable too, where ProseMirror drops nothing.
      drop(view, event) {
        const data = event.dataTransfer
        if (!data || !view.editable) return false
        if (data.types.includes('Files')) return true
        const html = data.getData('text/html')
        if (!html || isOwnSlice(html)) return false
        event.preventDefault()
        const at = view.posAtCoords({ left: event.clientX, top: event.clientY })
        if (at && dropText(data.getData('text/plain'), at.pos)(view.state, view.dispatch)) {
          view.focus()
        }
        return true
      },
      // The lines the normal form held during a composition wait for the next
      // transaction that is not held, and ProseMirror dispatches none when a
      // composition ends. One empty transaction, after it has read the
      // committed text (a microtask), brings them into normal form.
      compositionend(view) {
        setTimeout(() => {
          if (!view.isDestroyed && !view.composing) view.dispatch(view.state.tr)
        })
        return false
      }
    }
  }

  return {
    extensions,
    editorProps,
    // Copied text uses one line break per line, as the wire does.
    coreExtensionOptions: { clipboardTextSerializer: { blockSeparator: '\n' } },
    content: fromWire(initial.initialWire || '', composerSchema).toJSON(),
    pills,
    popup,
    props,
    update: (next) => (latest = next),
    // An open popup belongs to this editor; nothing after unmount does.
    unmount() {
      if (popup.isOpen()) latest.onMentionState?.(null)
      mounted = false
    }
  }
}

// Replace the whole document, as one undo step of its own.
function replaceWire(editor, wire) {
  const { state } = editor
  const doc = fromWire(wire, state.schema)
  if (doc.eq(state.doc)) return
  const tr = state.tr.replaceWith(0, state.doc.content.size, doc.content)
  tr.setSelection(Selection.atEnd(tr.doc))
  editor.view.dispatch(isolateHistory(tr).scrollIntoView())
}

// Empty the box with nothing left to undo, so Ctrl+Z after a send cannot
// bring the sent text back (and send it twice). The emptying is an ordinary
// transaction, so onChange and an open popup hear it as any edit; only then
// does every plugin, the history among them, start over.
function clearAll(editor) {
  replaceWire(editor, '')
  editor.view.updateState(freshState(editor.state))
}

// eslint-disable-next-line react/prop-types -- The renderer does not use runtime PropTypes.
export default function ComposerEditor({ ref, disabled = false, placeholder, roster, ...props }) {
  const current = { ...props, disabled, placeholder, roster }
  const [setup] = useState(() => createSetup(current))
  useLayoutEffect(() => {
    setup.update(current)
  })

  const editor = useEditor({
    extensions: setup.extensions,
    editorProps: setup.editorProps,
    coreExtensionOptions: setup.coreExtensionOptions,
    content: setup.content,
    editable: !disabled,
    onUpdate: ({ editor: e }) => setup.props().onChange?.(toWire(e.state.doc)),
    onBlur: ({ event }) => setup.props().onBlur?.(event)
  })

  // A loaded draft or message starts with the caret at its end, as in the
  // textarea. Before the parent's effects, which may focus the editor.
  useLayoutEffect(() => {
    const { state } = editor
    editor.view.dispatch(state.tr.setSelection(Selection.atEnd(state.doc)))
  }, [editor])

  useEffect(() => setup.unmount, [setup])

  // Without an update event: a toggle is not an edit. Redraws the placeholder.
  useEffect(() => {
    editor.setEditable(!disabled, false)
  }, [editor, disabled, placeholder])

  // Relabel the pills, and let an open popup re-check its matches.
  useEffect(() => {
    for (const pill of setup.pills) pill.relabel()
    if (setup.popup.isOpen()) {
      editor.view.dispatch(editor.state.tr)
      setup.popup.refresh()
    }
  }, [editor, setup, roster])

  useImperativeHandle(
    ref,
    () => ({
      focus: () => editor.view.focus(),
      insertText: (text) => insertText(text)(editor.state, editor.view.dispatch),
      setWire: (wire) => replaceWire(editor, wire),
      getWire: () => toWire(editor.state.doc),
      isEmpty: () => isEmptyDoc(editor.state.doc),
      isBlank: () => isBlank(editor.state.doc),
      clear: () => clearAll(editor)
    }),
    [editor]
  )

  return <EditorContent editor={editor} className="composer-editor" />
}
