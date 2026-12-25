// Who gets what a bundle and the native side say. A bundle's `player` ops are the page's own
// business; everything else it posts goes to the native side as it is, and unchecked: the checks
// are made there. What cannot be handed over is refused here, since the bundle waits for its answer.
// Callers have already checked that a message is from the bundle's frame.

import { postToHost } from './envelope.js'
import { isId, readPlayerOp } from './playerOps.js'

// The messages whose `data` is bytes, which then travel beside the JSON.
const WITH_BYTES = new Set(['input', 'export'])

// The most a picture may be, as in `src/bridge.rs`.
const MAX_EXPORT_BYTES = 8 * 1024 * 1024

// The most an action or an input may take as it is handed over. Far more than the server takes of
// either: those limits are the native side's to check.
const MAX_ROOM_MESSAGE_BYTES = 64 * 1024
const FOR_THE_ROOM = new Set(['action', 'input'])

// `toBundle(message)` posts to the bundle, `surface` is the video surface or null for a bundle
// without one, `onTheme(vars)` and `onActive(bool)` are for the page itself.
export function createRouter({ host, toBundle, surface, onTheme, onActive }) {
  const refuse = ({ type, id }, reason) => {
    if (!isId(id)) return
    if (type === 'action') toBundle({ type: 'rejected', id, reason })
    if (type === 'export') toBundle({ type: 'export', id, ok: false, error: 'export_failed' })
  }

  // Returns null, or why it was not handed over.
  const post = (data) => {
    const most = FOR_THE_ROOM.has(data?.type) ? MAX_ROOM_MESSAGE_BYTES : undefined
    if (!WITH_BYTES.has(data?.type) || !(data.data instanceof Uint8Array)) {
      return postToHost(host, 'bundle', data, undefined, most)
    }
    const { data: bytes, ...message } = data
    if (data.type === 'export' && bytes.length > MAX_EXPORT_BYTES) {
      console.warn('[Shell] Refused an export over 8 MiB')
      return 'too_large'
    }
    return postToHost(host, 'bundle', message, bytes, most)
  }

  const forward = (data) => {
    const refused = post(data)
    if (refused) refuse(data, refused)
  }

  const player = (data) => {
    if (!surface) {
      console.warn('[Shell] Dropped player from a bundle without the player capability')
      return
    }
    const op = readPlayerOp(data)
    if (op.type === 'drop') console.warn('[Shell] Dropped a message from the activity:', op.why)
    // The native side looks videos up, and its answer goes to the bundle.
    else if (op.op === 'describe') forward(op)
    else surface.command(op)
  }

  const forShell = (message) => {
    if (message?.type === 'active' && typeof message.active === 'boolean') onActive(message.active)
    else console.warn('[Shell] Unknown message', message?.type)
  }

  return {
    fromBundle(data) {
      if (data?.type === 'player') {
        player(data)
        return
      }
      // A new bundle instance has placed and loaded nothing.
      if (data?.type === 'ready') surface?.reset()
      forward(data)
    },
    fromHost(json, bytes) {
      const { to, message } = JSON.parse(json)
      if (to !== 'bundle') {
        forShell(message)
        return
      }
      if (message.type === 'theme') onTheme(message.vars)
      toBundle(bytes ? { ...message, data: bytes } : message)
      if (message.type === 'init' && surface) {
        toBundle({ type: 'player', ...surface.readyEvent() })
      }
    }
  }
}
