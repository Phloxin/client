// The poll waiting in each channel's composer, and whether it is on its way.
// Kept here rather than in the chat panel, which remounts on every tab switch,
// so the poll is still there when the user comes back, as the text draft is.
// Memory only: a pending poll does not outlive the app.
//
// Scoped like the text drafts (lib/drafts): a scope is one account on one
// server, and only the current scope's polls are seen, so another account
// never sees them. With no scope the polls live only until a scope is set.

export function createPendingPollStore() {
  // scope -> Map(channel id -> poll)
  const scopes = new Map()
  // The polls on their way to the server, by identity.
  const sending = new Set()
  const listeners = new Set()
  let scope = null

  const notify = () => {
    for (const listener of listeners) listener()
  }
  // Channel ids may come as numbers or strings.
  const key = (channelId) => String(channelId)
  const polls = () => scopes.get(scope)

  const clear = (channelId) => {
    const held = polls()
    if (channelId == null || !held?.delete(key(channelId))) return
    if (!held.size) scopes.delete(scope)
    notify()
  }

  return {
    setScope(next) {
      if ((next ?? null) === scope) return
      scopes.delete(null)
      scope = next ?? null
      notify()
    },
    get(channelId) {
      if (channelId == null) return null
      return polls()?.get(key(channelId)) ?? null
    },
    // Sets the channel's poll; null removes it.
    set(channelId, poll) {
      if (channelId == null) return
      if (poll == null) return clear(channelId)
      if (!scopes.has(scope)) scopes.set(scope, new Map())
      polls().set(key(channelId), poll)
      notify()
    },
    clear,
    // `poll` was sent: it goes from wherever it waits, in any scope, and a
    // poll saved in its place meanwhile stays.
    forget(poll) {
      let changed = false
      for (const [scopeKey, held] of scopes) {
        for (const [channelId, waiting] of held) {
          if (waiting !== poll) continue
          held.delete(channelId)
          changed = true
        }
        if (!held.size) scopes.delete(scopeKey)
      }
      if (changed) notify()
    },
    isSending: (poll) => poll != null && sending.has(poll),
    setSending(poll, on) {
      if (poll == null || sending.has(poll) === !!on) return
      if (on) sending.add(poll)
      else sending.delete(poll)
      notify()
    },
    // For useSyncExternalStore: `listener` runs after every change.
    subscribe(listener) {
      listeners.add(listener)
      return () => listeners.delete(listener)
    }
  }
}

const store = createPendingPollStore()

export const setPendingPollScope = (scope) => store.setScope(scope)
export const getPendingPoll = (channelId) => store.get(channelId)
export const setPendingPoll = (channelId, poll) => store.set(channelId, poll)
export const clearPendingPoll = (channelId) => store.clear(channelId)
export const forgetPendingPoll = (poll) => store.forget(poll)
export const isPendingPollSending = (poll) => store.isSending(poll)
export const setPendingPollSending = (poll, on) => store.setSending(poll, on)
export const subscribePendingPolls = (listener) => store.subscribe(listener)
