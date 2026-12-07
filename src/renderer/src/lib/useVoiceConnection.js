import { useEffect, useState } from 'react'
import { startVoiceConnectionStats } from './soup'

const POLL_MS = 2000

// The voice connection's transport-level stats, polled on a light timer while
// mounted. `serverUrl` is the voice server this session is on (null without
// one). `live` is the latest sample, or null while voice is reconnecting or
// failed: numbers from before a drop would read as a healthy link.
export function useVoiceConnection(mediaState) {
  const [sample, setSample] = useState(null)

  useEffect(() => startVoiceConnectionStats(setSample, POLL_MS), [])

  const down = mediaState === 'reconnecting' || mediaState === 'failed'
  return { serverUrl: sample?.serverUrl ?? null, live: down ? null : sample }
}

// The ping readout for a live sample, null until there is a round trip time.
export function pingLabel(live) {
  return live?.rttMs != null ? `${Math.round(live.rttMs)} ms` : null
}
