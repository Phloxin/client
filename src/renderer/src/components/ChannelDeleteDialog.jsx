import { useEffect, useId, useLayoutEffect, useRef, useState } from 'react'
import { motion, useIsPresent } from 'motion/react'
import { IconAlertTriangle } from '@tabler/icons-react'
import { useAnimationCategory } from '../context/SettingsContext'
import { channelDeleteText } from '../lib/channelEdit'
import { overlayPop, scrimFade } from '../lib/motionPresets'
import './ChannelDeleteDialog.css'

// Asks before a channel is deleted. Rendered inside AnimatePresence with the
// live channel and roster, so a rename or someone joining shows while it is open.
function ChannelDeleteDialog({ channel, clients, selfId, onCancel, onConfirm }) {
  const anim = useAnimationCategory('overlays')
  // False while the exit animation plays: the dialog is closed by then, so it
  // takes no more clicks or keys and has already handed focus back.
  const isPresent = useIsPresent()
  const titleId = useId()
  const bodyId = useId()
  const cancelRef = useRef(null)
  const deleteRef = useRef(null)
  const pressedOnScrim = useRef(false)
  const [opener] = useState(() => document.activeElement)
  const { title, body, presence } = channelDeleteText(channel, clients, selfId)

  // Cancel first, so an Enter pressed out of habit keeps the channel.
  useLayoutEffect(() => {
    cancelRef.current?.focus({ preventScroll: true })
  }, [])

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
        const buttons = [cancelRef.current, deleteRef.current]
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
    if (isPresent) onConfirm(channel.id)
  }

  return (
    <motion.div
      className="channel-delete-overlay"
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
        className="channel-delete-modal"
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        aria-describedby={bodyId}
        {...overlayPop(anim)}
      >
        <h2 className="channel-delete-title" id={titleId}>
          {title}
        </h2>
        <div className="channel-delete-body" id={bodyId}>
          <p>{body}</p>
          {presence && (
            <p className="channel-delete-presence">
              <IconAlertTriangle size={16} stroke={2} aria-hidden="true" />
              <span>{presence}</span>
            </p>
          )}
        </div>
        <div className="channel-delete-footer">
          <button
            ref={cancelRef}
            type="button"
            className="channel-delete-btn secondary"
            onClick={cancel}
          >
            Cancel
          </button>
          <button
            ref={deleteRef}
            type="button"
            className="channel-delete-btn danger"
            onClick={confirm}
          >
            Delete Channel
          </button>
        </div>
      </motion.div>
    </motion.div>
  )
}

export default ChannelDeleteDialog
