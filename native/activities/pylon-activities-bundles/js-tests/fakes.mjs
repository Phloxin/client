// Stand-ins for the parts of a browser the pages touch.
import { EMBED_ORIGIN } from '../shell/youtube.js'

// Something with event listeners, and `fire` to call them.
function target(fields = {}) {
  const listeners = new Map()
  return Object.assign(fields, {
    addEventListener(type, fn) {
      listeners.set(type, [...(listeners.get(type) ?? []), fn])
    },
    removeEventListener(type, fn) {
      listeners.set(
        type,
        (listeners.get(type) ?? []).filter((f) => f !== fn)
      )
    },
    fire(type, event = {}) {
      for (const fn of listeners.get(type) ?? []) fn(event)
    },
    listening: (type) => (listeners.get(type) ?? []).length
  })
}

// `posted` has each message its window was posted, and the origin it was for.
export function fakeFrame() {
  const posted = []
  const classes = new Set()
  return target({
    posted,
    classes,
    removed: false,
    contentWindow: { postMessage: (message, origin) => posted.push({ message, origin }) },
    classList: { add: (name) => classes.add(name) },
    remove() {
      this.removed = true
      this.contentWindow = null
    }
  })
}

// The page's window, at the address the pages are served from.
export const SHELL = 'https://shell.invalid'
export const fakeWindow = () => Object.assign(target(), { location: { origin: SHELL } })

// A document with the elements of the page, by id. `created` has the frames made since.
export function fakeDocument(ids) {
  const elements = new Map(
    ids.map((id) => [
      id,
      id === 'player'
        ? { style: {}, children: [], append: (child) => elements.get(id).children.push(child) }
        : fakeFrame()
    ])
  )
  const vars = {}
  const created = []
  return {
    vars,
    created,
    documentElement: { style: { setProperty: (name, value) => (vars[name] = value) } },
    getElementById: (id) => elements.get(id) ?? null,
    createElement() {
      const frame = fakeFrame()
      created.push(frame)
      return frame
    }
  }
}

// The native side: `posted` has what the page posted, and `say` posts to the page.
export function fakeHost() {
  let listener = null
  const posted = []
  return {
    posted,
    post: (json, bytes) => posted.push(bytes ? [JSON.parse(json), bytes] : [JSON.parse(json)]),
    onMessage: (fn) => (listener = fn),
    say: (message, bytes) => listener(JSON.stringify(message), bytes),
    // The page's own messages.
    fromShell: () => posted.filter(([{ from }]) => from === 'shell').map(([{ message }]) => message)
  }
}

export const EMBED = EMBED_ORIGIN

// The functions called in commands posted to an embed.
export const called = (messages) =>
  messages.map((m) => JSON.parse(m)).map((m) => (m.event === 'command' ? m.func : m.event))
