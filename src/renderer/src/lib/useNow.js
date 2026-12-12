import { useEffect, useState } from 'react'

// The time now, read again every `intervalMs` while mounted. The clock is this
// machine's, uncorrected.
export function useNow(intervalMs) {
  const [now, setNow] = useState(() => Date.now())
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), intervalMs)
    return () => clearInterval(timer)
  }, [intervalMs])
  return now
}

// The time by `clock`, read again after `delayFor(now)` ms each time, so a
// display that changes rarely is redrawn rarely. Pass a stable `delayFor`
// (useCallback): a new one restarts the timer. One timer at a time, cleared on
// unmount.
export function useNowBy(clock, delayFor) {
  const [now, setNow] = useState(clock)
  useEffect(() => {
    let timer = 0
    const schedule = (from) => {
      timer = setTimeout(() => {
        const next = clock()
        setNow(next)
        schedule(next)
      }, delayFor(from))
    }
    schedule(clock())
    return () => clearTimeout(timer)
  }, [clock, delayFor])
  return now
}
