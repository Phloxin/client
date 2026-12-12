import { useEffect, useRef, useState } from 'react'

// How long the bounce-out toast stays on screen (matches the CSS animation).
const TOAST_MS = 4000

// The state behind a title-bar dropdown of notifications (NotificationBell,
// Inbox): the open panel, the unread badge, and the toast bounced out for each
// new entry. `notifications` is newest-first and owned by the parent. `silent`
// (Do Not Disturb) suppresses the toast only: a new entry is still recorded and
// still counts toward the badge. `jingle` is bumped on each toast and on each
// press of the button; it starts at 0, so a keyed icon replays its animation on
// those and not on first mount.
export function useNotificationCenter(notifications, silent) {
  const [open, setOpen] = useState(false)
  const [toast, setToast] = useState(null)
  const [unread, setUnread] = useState(0)
  const [jingle, setJingle] = useState(0)
  const ref = useRef(null)
  // Id of the newest notification we've already reacted to, so we only toast
  // (and bump the unread count) on genuinely new ones.
  const lastIdRef = useRef(notifications[0]?.id ?? null)
  const toastTimerRef = useRef(null)

  // A newly-arrived notification bounces a toast and, if the panel is closed,
  // bumps the unread badge.
  useEffect(() => {
    const newest = notifications[0]
    const newestId = newest?.id ?? null
    if (newestId === lastIdRef.current) return
    lastIdRef.current = newestId
    if (!newest) return

    // The badge is bumped regardless of DND — only the interruption is silenced.
    // eslint-disable-next-line react-hooks/set-state-in-effect -- An arrival is an event, not derived state.
    if (!open) setUnread((n) => n + 1)
    if (silent) return

    setToast(newest)
    setJingle((c) => c + 1)
    if (toastTimerRef.current) clearTimeout(toastTimerRef.current)
    toastTimerRef.current = setTimeout(() => setToast(null), TOAST_MS)
  }, [notifications, open, silent])

  useEffect(
    () => () => {
      if (toastTimerRef.current) clearTimeout(toastTimerRef.current)
    },
    []
  )

  // Close the dropdown on an outside click.
  useEffect(() => {
    if (!open) return
    const onClick = (e) => {
      if (ref.current && !ref.current.contains(e.target)) setOpen(false)
    }
    document.addEventListener('mousedown', onClick)
    return () => document.removeEventListener('mousedown', onClick)
  }, [open])

  const toggle = () => {
    setToast(null)
    setJingle((c) => c + 1)
    setOpen((o) => {
      if (!o) setUnread(0) // opening clears the unread badge
      return !o
    })
  }

  return { ref, open, setOpen, toast, unread, setUnread, jingle, toggle }
}
