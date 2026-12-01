import { closeHistory } from '@tiptap/pm/history'
import { Plugin, PluginKey } from '@tiptap/pm/state'

// A programmatic edit is its own undo step on both sides.
// closeHistory on the edit keeps it out of the typing before it; the plugin
// closes history again right after it, so the typing that follows does not
// join it either.

export const historyIsolationKey = new PluginKey('composerHistoryIsolation')

export function isolateHistory(tr) {
  return closeHistory(tr).setMeta(historyIsolationKey, true)
}

// Must come after the normal-form plugin in the plugin list: a normalisation
// appended to an isolated edit belongs to the edit's undo step, so history may
// only close once it has been added.
export function historyIsolationPlugin() {
  return new Plugin({
    key: historyIsolationKey,
    appendTransaction(transactions, _oldState, newState) {
      if (!transactions.some((tr) => tr.getMeta(historyIsolationKey))) return null
      return closeHistory(newState.tr)
    }
  })
}
