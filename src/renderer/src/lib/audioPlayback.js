// Inline audio attachments: time and meta text, the shared volume setting, and
// the one player allowed to sound at a time (starting one pauses the other, in
// any pane).
import { formatBytes } from './attachments.js'

export const AUDIO_VOLUME_KEY = 'attachments.audio.volume'
export const DEFAULT_AUDIO_VOLUME = Object.freeze({ volume: 100, muted: false })
// Left / Right on the scrub bar.
export const SEEK_STEP_S = 5

// "0:42", "3:15", "1:00:00"; empty for a time that is not known.
export function formatClock(seconds) {
  if (!Number.isFinite(seconds) || seconds < 0) return ''
  const total = Math.floor(seconds)
  const h = Math.floor(total / 3600)
  const m = Math.floor((total % 3600) / 60)
  const s = String(total % 60).padStart(2, '0')
  return h ? `${h}:${String(m).padStart(2, '0')}:${s}` : `${m}:${s}`
}

export const knownDuration = (d) => Number.isFinite(d) && d > 0

// An audio type this Chromium says it may decode ('maybe' / 'probably').
export function isPlayableAudio(contentType, canPlayType) {
  if (typeof contentType !== 'string' || !contentType.startsWith('audio/')) return false
  return canPlayType(contentType) !== ''
}

export function parseVolume(raw) {
  try {
    const saved = JSON.parse(raw)
    if (Number.isFinite(saved?.volume) && saved.volume >= 0 && saved.volume <= 100) {
      return { volume: saved.volume, muted: saved.muted === true }
    }
  } catch {
    // Unreadable: the default.
  }
  return { ...DEFAULT_AUDIO_VOLUME }
}

export function readVolume(storage) {
  try {
    return parseVolume(storage.getItem(AUDIO_VOLUME_KEY))
  } catch {
    return { ...DEFAULT_AUDIO_VOLUME }
  }
}

export function writeVolume(storage, { volume, muted }) {
  try {
    storage.setItem(AUDIO_VOLUME_KEY, JSON.stringify({ volume, muted }))
  } catch {
    // Not kept; it still applies to the players now.
  }
}

// The line under the file name: before playing, the length and size (size
// alone until the length is known); once started, elapsed over total (elapsed
// alone when the total is unknown).
export function metaLine({ started, currentTime, duration, size }) {
  const total = knownDuration(duration) ? formatClock(duration) : ''
  if (started) return total ? `${formatClock(currentTime)} / ${total}` : formatClock(currentTime)
  const bytes = Number.isFinite(size) ? formatBytes(size) : ''
  return [total, bytes].filter(Boolean).join(' · ')
}

export function seekLabel(currentTime, duration) {
  const total = knownDuration(duration) ? formatClock(duration) : ''
  return total ? `${formatClock(currentTime)} of ${total}` : formatClock(currentTime)
}

// Played and buffered shares of the bar, 0..100. `ranges` are [start, end]
// pairs; the buffered part is the range the play position is in.
export function barFill(currentTime, duration, ranges = []) {
  if (!knownDuration(duration)) return { played: 0, buffered: 0 }
  const pct = (t) => Math.min(100, Math.max(0, (t / duration) * 100))
  const t = Number.isFinite(currentTime) ? currentTime : 0
  const around = ranges.find(([start, end]) => start <= t + 0.01 && t <= end)
  return { played: pct(t), buffered: Math.max(pct(t), around ? pct(around[1]) : 0) }
}

// The current player. `claim` pauses whichever other one was sounding;
// `release` from a player that is not current changes nothing.
export function createPlaybackOwner() {
  let current = null
  return {
    claim(player) {
      if (current && current !== player) current.pause()
      current = player
    },
    release(player) {
      if (current === player) current = null
    },
    current: () => current
  }
}

const owner = createPlaybackOwner()
export const claimPlayback = owner.claim
export const releasePlayback = owner.release

// Every mounted card hears a volume or mute change made on any card.
// `subscribe` returns the unsubscribe.
export function createVolumeChannel() {
  const listeners = new Set()
  return {
    subscribe(listener) {
      listeners.add(listener)
      return () => listeners.delete(listener)
    },
    publish(next) {
      for (const listener of listeners) listener(next)
    }
  }
}

const volumeChannel = createVolumeChannel()
export const subscribeVolume = volumeChannel.subscribe
export const publishVolume = volumeChannel.publish
