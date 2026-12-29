// The line to a YouTube embed's frame: `listening` until it answers, then its messages, from that
// frame and its origin only.

import { EMBED_ORIGIN, listeningMessage, readEmbedMessage } from './youtube.js'

const LISTEN_EVERY_MS = 250

// `onLoad()` for each document the frame loads, before it is spoken to; `onMessage(message)` for
// each message of the embed. Connected before the frame has its URL, so no load is missed. Returns
// what ends it.
export function connectEmbed({ window, frame, onLoad, onMessage }) {
  let listen = null
  const stopListening = () => {
    clearInterval(listen)
    listen = null
  }
  const loaded = () => {
    stopListening()
    onLoad()
    const post = () => frame.contentWindow?.postMessage(listeningMessage(), EMBED_ORIGIN)
    post()
    listen = setInterval(post, LISTEN_EVERY_MS)
  }
  const received = (e) => {
    if (e.source !== frame.contentWindow || e.origin !== EMBED_ORIGIN) return
    const message = readEmbedMessage(e.data)
    if (!message) return
    stopListening()
    onMessage(message)
  }
  frame.addEventListener('load', loaded)
  window.addEventListener('message', received)
  return () => {
    stopListening()
    frame.removeEventListener('load', loaded)
    window.removeEventListener('message', received)
  }
}
