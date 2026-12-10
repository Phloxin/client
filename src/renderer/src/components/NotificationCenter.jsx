/* eslint-disable react/prop-types -- The renderer does not use runtime PropTypes. */
import { motion, AnimatePresence } from 'motion/react'
import { IconTrash } from '@tabler/icons-react'
import { menuPop, spring } from '../lib/motionPresets'

// The pieces NotificationBell and Inbox share, styled by NotificationBell.css.

const formatTime = (ts) =>
  new Date(ts).toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })

export function UnreadBadge({ count }) {
  return count > 0 ? <span className="notif-badge">{count > 9 ? '9+' : count}</span> : null
}

// The toast bounced out beside the button. `hidden` also retracts one already
// on screen (the panel opened, or DND switched on mid-display) rather than
// leaving it to time out.
export function NotificationToast({ toast, hidden, anim }) {
  return (
    <AnimatePresence>
      {toast && !hidden && (
        <motion.div
          className="notif-toast"
          key={toast.id}
          {...(anim
            ? {
                initial: { opacity: 0, x: -12, scale: 0.9 },
                animate: { opacity: 1, x: 0, scale: 1, transition: spring },
                exit: { opacity: 0, transition: { duration: 0.18 } }
              }
            : { initial: false })}
        >
          {toast.message}
        </motion.div>
      )}
    </AnimatePresence>
  )
}

// The dropdown: a header with Clear all, then `renderItem` for each entry.
export function NotificationPanel({
  open,
  title,
  emptyText,
  notifications,
  onClear,
  anim,
  renderItem
}) {
  return (
    <AnimatePresence>
      {open && (
        <motion.div className="notif-panel" {...menuPop(anim)}>
          <div className="notif-panel-header">
            <span>{title}</span>
            {notifications.length > 0 && (
              <button
                type="button"
                className="notif-clear-btn"
                onClick={() => onClear?.()}
                title="Clear all"
              >
                <IconTrash size={14} />
                Clear all
              </button>
            )}
          </div>
          {notifications.length === 0 ? (
            <div className="notif-empty">{emptyText}</div>
          ) : (
            <div className="notif-list">{notifications.map(renderItem)}</div>
          )}
        </motion.div>
      )}
    </AnimatePresence>
  )
}

// An entry's message and time, inside its row.
export function NotificationText({ notification }) {
  return (
    <>
      <span className="notif-item-msg">{notification.message}</span>
      <span className="notif-item-time">{formatTime(notification.timestamp)}</span>
    </>
  )
}
