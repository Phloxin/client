import { useInsertionEffect, useState } from 'react'

// Wrappers for `handlers`, one per name, that keep their identity while
// `update` swaps the set they call. A wrapper passes its arguments to the
// current handler of its name and returns its result; a missing handler is
// skipped, as an optional prop called with `?.`. The names are fixed by the
// first set.
export function createLatestHandlers(handlers) {
  let latest = handlers
  const wrappers = {}
  for (const name of Object.keys(handlers)) {
    wrappers[name] = (...args) => latest[name]?.(...args)
  }
  return { wrappers, update: (next) => (latest = next) }
}

// `handlers` as wrappers that keep their identity for the component's life
// and always run the latest render's closures, so a memoised child can take
// them without re-rendering on every render of this one. Pass the same names
// every render. The latest set is stored in an insertion effect: it runs in
// the commit before any layout effect, so even a child's layout effect in the
// same commit reaches the new closures.
export function useLatestHandlers(handlers) {
  const [{ wrappers, update }] = useState(() => createLatestHandlers(handlers))
  useInsertionEffect(() => {
    update(handlers)
  })
  return wrappers
}
