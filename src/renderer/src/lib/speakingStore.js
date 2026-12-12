import { useEffect, useState } from 'react'

// Who is speaking ({ [clientId]: true | false }), held outside React state so a
// ring flip renders only the rings that show it, not the whole app above them.
// The snapshot is replaced only when a value really changes, so it can be
// compared by identity.
export function createSpeakingStore() {
  let snapshot = {}
  const listeners = new Set()
  const publish = (next) => {
    snapshot = next
    for (const listener of [...listeners]) listener()
  }
  return {
    set(clientId, speaking) {
      if (!!snapshot[clientId] === speaking) return
      publish({ ...snapshot, [clientId]: speaking })
    },
    clear() {
      if (Object.keys(snapshot).length === 0) return
      publish({})
    },
    get: (clientId) => !!snapshot[clientId],
    getSnapshot: () => snapshot,
    subscribe(listener) {
      listeners.add(listener)
      return () => {
        listeners.delete(listener)
      }
    }
  }
}

const NOBODY = Object.freeze({})
const readOne = (store, clientId) => (store && clientId != null ? store.get(clientId) : false)
const readAll = (store) => (store ? store.getSnapshot() : NOBODY)

// React state that follows `read(store, key)`. A change reaches it as an
// ordinary state update from the store's listener, so it renders when and with
// what a speaking change in the session's own state always rendered with. A
// render that brings a new store or key reads the store directly.
function useStoreValue(store, key, read) {
  const [held, setHeld] = useState(() => ({ store, key, value: read(store, key) }))
  let value = held.value
  if (held.store !== store || held.key !== key) {
    value = read(store, key)
    setHeld({ store, key, value })
  }
  useEffect(() => {
    if (!store) return undefined
    const update = () => {
      const next = read(store, key)
      setHeld((prev) =>
        prev.store === store && prev.key === key && prev.value === next
          ? prev
          : { store, key, value: next }
      )
    }
    // A change between the render and this subscription.
    update()
    return store.subscribe(update)
  }, [store, key, read])
  return value
}

// Whether `clientId` is speaking; re-renders only when that changes. False
// without a store or a client.
export const useSpeaking = (store, clientId) => useStoreValue(store, clientId, readOne)

// The whole map, for a consumer that draws everyone's ring at once.
export const useSpeakingMap = (store) => useStoreValue(store, null, readAll)
