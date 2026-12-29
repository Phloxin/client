// The workings of the video surface a bundle with the `player` capability drives, apart from the
// page: the embed's state, the commands waiting for it to be ready, the viewer's volume and
// subtitles, and the `status` throttle.

import {
  EMBED_ORIGIN,
  SUBSCRIBE,
  captionCommands,
  captionsShowing,
  commandsFor,
  initialPlayer,
  nextPlayer,
  statusOf
} from './youtube.js'

// At most this often while only the position moves.
const STATUS_GAP_MS = 250

// `choice` is what the viewer last chose for every player: { volume, muted, captions }. `view` is
// the page's side: frame() for the embed's window, mount(videoId) for a new embed element,
// place(rect), emit(event) for the bundle, audible(on), and volumeChosen({ volume, muted }) and
// captionsChosen(on) when the viewer chooses otherwise.
export function createSurface({ choice, view }) {
  let audible = false
  let player = initialPlayer()
  let mounted = false
  // The video the last load asked for.
  let loadedVideo = null
  let waiting = []
  let volume = { volume: choice.volume, muted: choice.muted }
  let captions = choice.captions
  const sent = { key: null, at: 0, timer: null }

  const send = (messages) => {
    if (!player.ready) {
      waiting.push(...messages)
      return
    }
    for (const m of messages) view.frame()?.postMessage(m, EMBED_ORIGIN)
  }
  const volumeCommands = () => commandsFor({ op: 'volume', ...volume })
  const showCaptions = () => send(captionCommands(player, captions, navigator.language))
  // Playing with sound, for the tab's speaker; told when it changes.
  const tellAudible = () => {
    const now = statusOf(player).state === 'playing' && !volume.muted && volume.volume > 0
    if (now === audible) return
    audible = now
    view.audible(now)
  }

  // `status` on every change, and while only the position moves at most every 250 ms.
  const emitStatus = () => {
    const status = statusOf(player)
    const key = JSON.stringify({ ...status, positionMs: null })
    clearTimeout(sent.timer)
    const wait = STATUS_GAP_MS - (Date.now() - sent.at)
    if (key === sent.key && wait > 0) {
      sent.timer = setTimeout(emitStatus, wait)
      return
    }
    sent.key = key
    sent.at = Date.now()
    view.emit({ event: 'status', ...status })
    tellAudible()
  }

  const update = (event) => {
    const before = player
    player = nextPlayer(before, event)
    if (!before.ready && player.ready) {
      const queued = waiting
      waiting = []
      send([...SUBSCRIBE, ...volumeCommands(), ...queued])
    }
    if (player.error != null && player.error !== before.error) {
      view.emit({ event: 'error', code: player.error })
    }
    // The embed can turn subtitles on with each video it loads; the viewer's choice stands.
    if (
      event.type === 'embed' &&
      event.message.event === 'apiInfoDelivery' &&
      player.loaded &&
      captionsShowing(player) !== captions
    ) {
      showCaptions()
    }
    emitStatus()
  }

  const unload = () => {
    if (player.loaded) send(commandsFor({ op: 'unload' }))
    update({ type: 'unload' })
  }

  return {
    // An op readPlayerOp passed. `describe` is not the surface's.
    command(op) {
      switch (op.op) {
        case 'place':
          view.place(op.rect)
          return
        case 'volume': {
          const changed = op.volume !== volume.volume || op.muted !== volume.muted
          volume = { volume: op.volume, muted: op.muted }
          tellAudible()
          if (changed) view.volumeChosen(volume)
          send(commandsFor(op))
          return
        }
        case 'captions': {
          const changed = op.on !== captions
          captions = op.on
          if (changed) view.captionsChosen(captions)
          if (player.loaded) showCaptions()
          return
        }
        case 'load': {
          // A load of the video already loaded is a reload, and gets a new embed
          // element; the command waits for that embed to be ready.
          const again = player.loaded && loadedVideo === op.videoId
          loadedVideo = op.videoId
          if (again || !mounted) {
            mounted = true
            player = initialPlayer()
            waiting = []
            view.mount(op.videoId)
          }
          update({ type: 'load' })
          send([...commandsFor(op), ...volumeCommands()])
          return
        }
        case 'unload':
          unload()
          return
        default:
          if (player.loaded) send(commandsFor(op))
      }
    },
    readyEvent: () => ({ event: 'ready', ...volume, captions }),
    // A new bundle instance starts from an empty screen.
    reset() {
      view.place(null)
      unload()
    },
    unload,
    // The embed's messages, already checked to be from its frame and origin.
    message: (message) => update({ type: 'embed', message }),
    // A new embed document: nothing it was told before stands.
    embedLoaded() {
      if (!player.ready) return
      player = { ...player, ready: false }
    }
  }
}
