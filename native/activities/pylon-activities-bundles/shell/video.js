// The page a chat's YouTube video plays in: the embed over the whole page, with YouTube's own
// controls. The native side hears its state as it changes, and its errors.

import { connectEmbed } from './embed.js'
import { postToHost } from './envelope.js'
import { EMBED_ORIGIN, SUBSCRIBE, initialPlayer, nextPlayer, statusOf } from './youtube.js'

export const videoUrl = (videoId) =>
  `${EMBED_ORIGIN}/embed/${videoId}?autoplay=1&enablejsapi=1&rel=0&playsinline=1&fs=0`

// Follows the one video of an embed that has it from its URL. `send(messages)` posts to the embed,
// `tell(message)` to the native side.
export function followVideo({ send, tell }) {
  // The video is the embed's first, so everything it says is about it.
  let player = { ...initialPlayer(), loaded: true, fresh: true }
  let state = null
  return {
    message(message) {
      const before = player
      player = nextPlayer(before, { type: 'embed', message })
      if (!before.ready && player.ready) send(SUBSCRIBE)
      if (player.error != null && player.error !== before.error) {
        tell({ type: 'error', code: player.error })
      }
      const now = statusOf(player).state
      if (now === state) return
      state = now
      tell({ type: 'state', state })
    },
    // A new embed document has subscribed to nothing.
    embedLoaded() {
      player = { ...player, ready: false }
    }
  }
}

// `start` is { videoId }.
export function mountVideo({ window, document, host, start }) {
  const frame = document.getElementById('video')
  const video = followVideo({
    send: (messages) => {
      for (const m of messages) frame.contentWindow?.postMessage(m, EMBED_ORIGIN)
    },
    tell: (message) => postToHost(host, 'shell', message)
  })
  connectEmbed({ window, frame, onLoad: video.embedLoaded, onMessage: video.message })
  frame.src = videoUrl(start.videoId)
}
