import { useEffect, useState } from 'react'
import { serverNow } from '../serverClock.js'
import { isPollClosed } from './model.js'
import { closeCheckDelay } from './time.js'

// Whether `poll` is closed, turning true by itself the moment it expires by
// the server's clock, without waiting for the server to say so. One timer per
// open poll on screen, none for a closed one, cleared on unmount. The timer
// looks at the clock at least once a minute (closeCheckDelay), so a machine
// that slept past the expiry shows the poll closed within a minute of waking.
export function usePollClosed(poll) {
  const [, setExpiredAt] = useState(0)
  const open = !!poll && poll.closedAt == null
  const expiresAt = poll?.expiresAt ?? 0
  useEffect(() => {
    if (!open) return undefined
    let timer = 0
    const wait = () => {
      const left = expiresAt - serverNow()
      if (left <= 0) return false
      timer = setTimeout(() => {
        if (!wait()) setExpiredAt(expiresAt)
      }, closeCheckDelay(left))
      return true
    }
    wait()
    return () => clearTimeout(timer)
  }, [open, expiresAt])
  return isPollClosed(poll, serverNow())
}
