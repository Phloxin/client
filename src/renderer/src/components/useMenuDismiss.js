import { useEffect } from 'react'

// Closes a menu on a press outside `ref` or on Escape. Escape is marked
// handled so the app-level Escape (Main.jsx's cascade, the popout's unfocus)
// doesn't also act on the view underneath, and one already handled (an inline
// editor's in the menu) is left alone.
export function useMenuDismiss(ref, onClose) {
  useEffect(() => {
    const onDown = (e) => {
      if (ref.current && !ref.current.contains(e.target)) onClose()
    }
    const onKey = (e) => {
      if (e.key === 'Escape' && !e.defaultPrevented) {
        e.preventDefault()
        onClose()
      }
    }
    document.addEventListener('mousedown', onDown)
    document.addEventListener('keydown', onKey)
    return () => {
      document.removeEventListener('mousedown', onDown)
      document.removeEventListener('keydown', onKey)
    }
  }, [ref, onClose])
}
