// The page the composer DOM checks drive (run.mjs). It mounts the real
// ChatPanel (mode=panel) or one bare ComposerEditor (mode=probe) with the
// app's own CSS, and exposes `window.__dc` for the runner to set props and
// read state. No backend, no account, no sound.
/* eslint-disable react-refresh/only-export-components -- a built page, never hot-reloaded */
import { useEffect, useRef, useState } from 'react'
import { createRoot } from 'react-dom/client'
import '@fontsource-variable/inter'
import '../../../src/renderer/src/styles/main.css'
import '../../../src/renderer/src/styles/animations.css'
import '../../../src/renderer/src/App.css'
import ChatPanel from '../../../src/renderer/src/components/ChatPanel'
import ComposerEditor from '../../../src/renderer/src/components/ComposerEditor'
import { SettingsProvider } from '../../../src/renderer/src/context/SettingsContext'
import { setServerLimits } from '../../../src/renderer/src/lib/attachments'
import { inlineWireLength, lineToWire, toWire } from '../../../src/renderer/src/lib/composer/wire'
import { initializeTheme } from '../../../src/renderer/src/lib/themeUtils'

// Motion off, so popups and rows are where they end up the moment they mount.
localStorage.setItem('animationSettings', JSON.stringify({ enabled: false }))
initializeTheme()
// What a connected server would advertise, so pasted images can be attached.
setServerLimits({
  attachment_bytes: 8 << 20,
  message_upload_bytes: 32 << 20,
  attachments_per_message: 10
})

const SELF = 1
const ROSTER = [
  { id: 1, name: 'me' },
  { id: 2, name: 'alice' },
  { id: 3, name: 'alfred' },
  { id: 4, name: 'bob' },
  { id: 5, name: 'Mary Ann' }
]

const LONG = Array.from(
  { length: 6 },
  (_, i) => `line ${i} of a longer message that wraps across the list width at least once or twice`
).join('\n')

// One of our own rows carries markdown, for the message editor's styling.
const FORMATTED = '**bold** `code` ~~gone~~ <@2>\n> quoted'

// 40 rows, every fifth one ours, spaced past the grouping window so each row
// has its own header. The last row is ours (ArrowUp edit-last).
function makeFeed() {
  const start = Date.parse('2026-11-30T10:00:00Z')
  return Array.from({ length: 40 }, (_, i) => {
    const own = i % 5 === 4
    return {
      id: `m${i}`,
      type: 'message',
      kind: 'default',
      channelId: 'c1',
      authorId: own ? SELF : 2 + (i % 3),
      author: own ? 'me' : ROSTER[1 + (i % 3)].name,
      ts: start + i * 10 * 60 * 1000,
      text:
        own && i % 10 === 9
          ? `mine ${i}: hi <@2> and <@99>\n${LONG}`
          : i === 24
            ? FORMATTED
            : `message ${i}`
    }
  })
}

const dc = {
  log: [],
  ready: false,
  set: {},
  handle: null,
  editors: () => [...document.querySelectorAll('.composer-editor > .ProseMirror')],
  composer: () => document.querySelector('.chat-input-bar .composer-editor > .ProseMirror'),
  messageEditor: () => document.querySelector('.chat-message-edit .composer-editor > .ProseMirror'),
  probe: () => document.querySelector('#probe .composer-editor > .ProseMirror'),
  // Editor state as the runner reads it: wire text, mention ids, selection.
  state(el) {
    const { state } = el.editor
    const ids = []
    state.doc.descendants((node) => {
      if (node.type.name === 'mention') ids.push(node.attrs.id)
    })
    return {
      wire: toWire(state.doc),
      ids,
      from: state.selection.from,
      to: state.selection.to,
      size: state.doc.content.size,
      lines: state.doc.childCount
    }
  },
  // Document positions just before and after the n-th mention node.
  mentionPos(el, n = 0) {
    const found = []
    el.editor.state.doc.descendants((node, pos) => {
      if (node.type.name === 'mention') found.push({ before: pos, after: pos + node.nodeSize })
    })
    return found[n]
  },
  select(el, from, to = from) {
    el.editor.commands.setTextSelection({ from, to })
  },
  // Wire offset of the caret (the selection head).
  caret(el) {
    const { state } = el.editor
    return toWire(state.doc.cut(0, state.selection.head)).length
  },
  // Document position of a wire offset (a mention's start for one inside it).
  posAtWire(el, offset) {
    let line = 0
    let result = null
    el.editor.state.doc.forEach((para, pos) => {
      const end = line + lineToWire(para).length
      if (result === null && offset <= end) {
        let wire = line
        let at = pos + 1
        para.forEach((child) => {
          const length = inlineWireLength(child)
          if (result === null && offset < wire + length)
            result = child.isText ? at + offset - wire : at
          wire += length
          at += child.nodeSize
        })
        if (result === null) result = at
      }
      line = end + 1
    })
    return result
  }
}
window.__dc = dc
for (const type of ['compositionstart', 'compositionupdate', 'compositionend']) {
  document.addEventListener(type, (e) => dc.log.push({ type, data: e.data }), true)
}

function Panel() {
  const [channel, setChannel] = useState('c1')
  const [disabled, setDisabled] = useState(false)
  const [roster, setRoster] = useState(ROSTER)
  const [feed] = useState(makeFeed)
  useEffect(() => {
    dc.set = { channel: setChannel, disabled: setDisabled, roster: setRoster }
    dc.ready = true
  }, [])
  const log =
    (type) =>
    (...args) =>
      dc.log.push({ type, args })
  return (
    <ChatPanel
      feed={feed}
      clients={roster}
      selfId={SELF}
      channelKey={channel}
      disabled={disabled}
      onSend={(text, attachments, replyTo) =>
        dc.log.push({ type: 'send', text, attachments: attachments.length, replyTo })
      }
      onEditMessage={(id, text) => dc.log.push({ type: 'edit', id, text })}
      onTyping={log('typing')}
      onError={log('error')}
      onLoadOlder={() => 0}
      roomTabs={new Set()}
    />
  )
}

function Probe() {
  const ref = useRef(null)
  const [roster, setRoster] = useState(ROSTER)
  const [disabled, setDisabled] = useState(false)
  useEffect(() => {
    dc.set = { roster: setRoster, disabled: setDisabled }
    dc.handle = ref.current
    dc.ready = true
  }, [])
  const call = (type, result) => (arg) => {
    dc.log.push({ type, arg })
    return result
  }
  // Inside the composer's own bar, so the probe has the composer's CSS.
  return (
    <div className="chat-composer">
      <div className="chat-input-bar" id="probe">
        <ComposerEditor
          ref={ref}
          initialWire=""
          placeholder="Probe"
          disabled={disabled}
          roster={roster}
          onChange={call('change')}
          onEnter={call('enter', true)}
          onArrowUpEmpty={call('arrowUpEmpty', true)}
          onEscape={call('escape', true)}
          onPasteFiles={(files) => dc.log.push({ type: 'pasteFiles', count: files.length })}
          onMentionState={(s) => dc.log.push({ type: 'mention', count: s ? s.matches.length : 0 })}
        />
      </div>
    </div>
  )
}

const mode = new URLSearchParams(location.search).get('mode') || 'panel'
createRoot(document.getElementById('root')).render(
  <SettingsProvider>
    <div className={`dc-shell dc-${mode}`}>{mode === 'probe' ? <Probe /> : <Panel />}</div>
  </SettingsProvider>
)
