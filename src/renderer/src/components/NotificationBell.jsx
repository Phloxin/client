import { useAnimationCategory } from '../context/SettingsContext'
import { useNotificationCenter } from './useNotificationCenter'
import {
  NotificationPanel,
  NotificationText,
  NotificationToast,
  UnreadBadge
} from './NotificationCenter'
import './NotificationBell.css'
import { IconBell } from '@tabler/icons-react'

// Notification center pinned to the left of the title bar. Shows a bell with an
// unread badge; clicking it opens a dropdown listing recent notifications. When
// a new notification arrives it also bounces a transient toast out to the right
// of the bell. `notifications` is newest-first and owned by the parent.
// `silent` (Do Not Disturb) suppresses the toast and the bell jingle only — the
// notification is still recorded and still counts toward the unread badge, so
// nothing is lost, it just doesn't interrupt.
function NotificationBell({ notifications = [], onClear, onOpen, silent = false }) {
  const { ref, open, setOpen, toast, unread, jingle, toggle } = useNotificationCenter(
    notifications,
    silent
  )
  const overlayAnim = useAnimationCategory('overlays')

  return (
    <div className="notif-center" ref={ref}>
      <button
        type="button"
        className="title-bar-btn notif-bell"
        onClick={toggle}
        data-tooltip="Notifications"
      >
        {/* Keyed on `jingle` so each bump remounts the icon and replays the jingle. */}
        <IconBell
          size={16}
          key={jingle}
          className={jingle > 0 ? 'notif-bell-icon jingle' : 'notif-bell-icon'}
        />
        <UnreadBadge count={unread} />
      </button>

      <NotificationToast toast={toast} hidden={open || silent} anim={overlayAnim} />

      <NotificationPanel
        open={open}
        title="Notifications"
        emptyText="Nothing yet"
        notifications={notifications}
        onClear={onClear}
        anim={overlayAnim}
        renderItem={(n) =>
          // Entries pointing at a channel (e.g. mentions) are clickable
          // and navigate there, like DM inbox alerts.
          n.channelId != null ? (
            <button
              type="button"
              className="notif-item clickable"
              key={n.id}
              onClick={() => {
                setOpen(false)
                onOpen?.(n)
              }}
            >
              <NotificationText notification={n} />
            </button>
          ) : (
            <div className="notif-item" key={n.id}>
              <NotificationText notification={n} />
            </div>
          )
        }
      />
    </div>
  )
}

export default NotificationBell
