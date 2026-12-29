/* eslint-disable react/prop-types -- The renderer does not use runtime PropTypes. */
import { useEffect, useId, useLayoutEffect, useRef, useState } from 'react'
import { motion, useIsPresent } from 'motion/react'
import { useAnimationCategory } from '../context/SettingsContext'
import { overlayPop, scrimFade } from '../lib/motionPresets'
import './ConfirmDialog.css'

// A confirmation over the whole window: a title, a body (`children`), Cancel
// and one action. `danger` is for what can't be undone: a red action, and the
// focus starts on Cancel so an Enter pressed out of habit changes nothing.
// Render it inside AnimatePresence.
function ConfirmDialog({ title, children, confirmLabel, danger = false, onCancel, onConfirm }) {
  const anim = useAnimationCategory('overlays')
  // False while the exit animation plays: the dialog is closed by then, so it
  // takes no more clicks or keys and has already handed focus back.
  const isPresent = useIsPresent()
  const titleId = useId()
  const bodyId = useId()
  const cancelRef = useRef(null)
  const confirmRef = useRef(null)
  const pressedOnScrim = useRef(false)
  const [opener] = useState(() => document.activeElement)

  useLayoutEffect(() => {
    const first = danger ? cancelRef : confirmRef
    first.current?.focus({ preventScroll: true })
  }, [danger])

  useEffect(() => {
    if (isPresent) return
    if (opener?.isConnected && opener !== document.body) opener.focus({ preventScroll: true })
  }, [isPresent, opener])

  // On the window's capture phase, ahead of the app's own Escape handling, so
  // nothing underneath also reacts. Tab cycles between the two buttons only.
  useEffect(() => {
    if (!isPresent) return
    const onKeyDown = (e) => {
      if (e.key === 'Escape') {
        e.preventDefault()
        e.stopPropagation()
        onCancel()
      } else if (e.key === 'Tab') {
        e.preventDefault()
        e.stopPropagation()
        const buttons = [cancelRef.current, confirmRef.current]
        const at = buttons.indexOf(document.activeElement)
        const next = at === -1 ? (e.shiftKey ? 1 : 0) : 1 - at
        buttons[next]?.focus()
      }
    }
    window.addEventListener('keydown', onKeyDown, true)
    return () => window.removeEventListener('keydown', onKeyDown, true)
  }, [isPresent, onCancel])

  const cancel = () => {
    if (isPresent) onCancel()
  }
  const confirm = () => {
    if (isPresent) onConfirm()
  }

  return (
    <motion.div
      className="confirm-dialog-overlay"
      role="presentation"
      // Only a click that starts and ends on the scrim closes: a drag out of
      // the panel must not cancel.
      onMouseDown={(e) => {
        pressedOnScrim.current = e.target === e.currentTarget
      }}
      onClick={(e) => {
        if (pressedOnScrim.current && e.target === e.currentTarget) cancel()
      }}
      {...scrimFade(anim)}
    >
      <motion.div
        className="confirm-dialog"
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        aria-describedby={bodyId}
        {...overlayPop(anim)}
      >
        <h2 className="confirm-dialog-title" id={titleId}>
          {title}
        </h2>
        <div className="confirm-dialog-body" id={bodyId}>
          {children}
        </div>
        <div className="confirm-dialog-footer">
          <button
            ref={cancelRef}
            type="button"
            className="confirm-dialog-btn secondary"
            onClick={cancel}
          >
            Cancel
          </button>
          <button
            ref={confirmRef}
            type="button"
            className={`confirm-dialog-btn ${danger ? 'danger' : 'primary'}`}
            onClick={confirm}
          >
            {confirmLabel}
          </button>
        </div>
      </motion.div>
    </motion.div>
  )
}

export default ConfirmDialog
