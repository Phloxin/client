// The page an activity's bundle runs in: the bundle's frame and, for one with the `player`
// capability, the YouTube embed under it.

import { connectEmbed } from './embed.js'
import { postToHost } from './envelope.js'
import { createRouter } from './router.js'
import { createSurface } from './surface.js'
import { embedUrl } from './youtube.js'

// The ops that can make a video play.
const PLAYS = new Set(['load', 'play', 'seek'])

// The surface in its box under the bundle's frame: one embed, placed at the bundle's rect, taking
// no input of its own.
function mountPlayer({ window, document, host, choice, toBundle }) {
  const box = document.getElementById('player')
  const tell = (message) => postToHost(host, 'shell', message)
  let frame = null
  let disconnect = null
  let placed = false
  let active = true
  const show = () => (box.style.visibility = active && placed ? 'visible' : 'hidden')

  const surface = createSurface({
    choice,
    view: {
      frame: () => frame?.contentWindow ?? null,
      mount(videoId) {
        disconnect?.()
        frame?.remove()
        frame = document.createElement('iframe')
        frame.title = ''
        frame.tabIndex = -1
        disconnect = connectEmbed({
          window,
          frame,
          onLoad: () => surface.embedLoaded(),
          onMessage: (message) => surface.message(message)
        })
        // Named as its owner, the embed takes commands from this page alone. Without it the embed
        // belongs to whoever speaks to it first, and a bundle can speak before this page does.
        frame.src = `${embedUrl(videoId)}&origin=${encodeURIComponent(window.location.origin)}`
        box.append(frame)
      },
      // Hidden, it keeps the last rect, so the embed keeps its size.
      place(rect) {
        if (rect) {
          for (const [side, px] of Object.entries({
            left: rect.x,
            top: rect.y,
            width: rect.width,
            height: rect.height
          })) {
            box.style[side] = `${px}px`
          }
        }
        placed = rect != null
        show()
      },
      emit(event) {
        toBundle({ type: 'player', ...event })
        if (event.event === 'error') tell({ type: 'error', code: event.code })
      },
      audible: (on) => tell({ type: 'audible', on }),
      volumeChosen: (volume) => tell({ type: 'volume', ...volume }),
      captionsChosen: (on) => tell({ type: 'captions', on })
    }
  })
  return {
    surface: {
      ...surface,
      // A bundle can ask for a video after the room is over: it loads one again that did not play.
      command(op) {
        if (active || !PLAYS.has(op.op)) surface.command(op)
      }
    },
    // False once the room is over: nothing plays or shows any more.
    setActive(on) {
      active = on
      if (!active) surface.unload()
      show()
    }
  }
}

// `start` is { srcdoc, player, theme }: the bundle's document, the viewer's choice of volume and
// subtitles or null for a bundle without the capability, and the theme's variables.
export function mountActivity({ window, document, host, start }) {
  const bundle = document.getElementById('bundle')
  const toBundle = (message) => bundle.contentWindow?.postMessage(message, '*')
  const player =
    start.player && mountPlayer({ window, document, host, choice: start.player, toBundle })
  const applyTheme = (vars) => {
    for (const [name, value] of Object.entries(vars ?? {})) {
      document.documentElement.style.setProperty(name, value)
    }
  }
  applyTheme(start.theme)
  if (player) bundle.classList.add('clear')

  const router = createRouter({
    host,
    toBundle,
    surface: player?.surface ?? null,
    onTheme: applyTheme,
    onActive: (on) => player?.setActive(on)
  })
  window.addEventListener('message', (e) => {
    if (e.source === bundle.contentWindow) router.fromBundle(e.data)
  })
  host.onMessage(router.fromHost)
  // Last: the bundle speaks as soon as it runs.
  bundle.srcdoc = start.srcdoc
}
