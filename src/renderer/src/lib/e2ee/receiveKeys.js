// What a native receiver is told of the keys it opens frames with: each sender's key of each epoch
// this member holds. After everything that can change that set, the worker compares what the
// session exports now with what the receivers were last told, and tells them the difference. A
// told key is known here only by sendingKeyHash, never by its bytes.
//   node --test src/renderer/src/lib/e2ee/receiveKeys.test.mjs
import { sendingKeyHash } from './engineKids.js'

// A receiver holds one key per sender and epoch byte.
function slot({ sender, epoch }) {
  return `${sender}/${epoch}`
}

// `told`: what the receivers were last told, as returned here before (an empty Map at first).
// `keys`: [{ sender, format, epoch, key }] the session exports now, `key` its bytes.
// Returns the new `told`, and the changes in the order a receiver must apply them:
//   { type: 'remove-all' }             none of what was told is still held (a leave, a move, a
//                                      new group, another account): forget every key
//   { type: 'remove', sender, epoch }  that key is no longer held (retired, evicted)
//   { type: 'add', key }               `key` is one of `keys`, held now and not told so before;
//                                      it replaces anything told for its sender and epoch
export function receiveKeyChanges(told, keys) {
  const next = new Map()
  for (const key of keys) {
    next.set(slot(key), { sender: key.sender, epoch: key.epoch, hash: sendingKeyHash(key) })
  }
  const still = (at, { hash }) => next.get(at)?.hash === hash

  const changes = []
  let all = false
  if (told.size > 0 && ![...told].some(([at, entry]) => still(at, entry))) {
    all = true
    changes.push({ type: 'remove-all' })
  } else {
    for (const [at, { sender, epoch }] of told) {
      if (!next.has(at)) changes.push({ type: 'remove', sender, epoch })
    }
  }
  for (const key of keys) {
    const at = slot(key)
    if (all || !told.has(at) || !still(at, told.get(at))) changes.push({ type: 'add', key })
  }
  return { told: next, changes }
}
