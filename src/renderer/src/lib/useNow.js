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
