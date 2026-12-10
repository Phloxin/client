import { useAnimationCategory } from '../context/SettingsContext'
import { useNotificationCenter } from './useNotificationCenter'
import {
  NotificationPanel,
  NotificationText,
  NotificationToast,
  UnreadBadge
} from './NotificationCenter'
import './NotificationBell.css'
import { IconInbox } from '@tabler/icons-react'

// DM inbox pinned in the title bar. Works like NotificationBell (and reuses its
// styling) but its entries are clickable: clicking one opens that DM via
// `onOpen`. `notifications` is newest-first, deduped per DM channel, and owned by
// the parent.
// `silent` (Do Not Disturb) suppresses the toast only — DMs are still recorded
// and still count toward the unread badge.
function Inbox({ notifications = [], onOpen, onClear, silent = false }) {
  const { ref, open, setOpen, toast, unread, setUnread, toggle } = useNotificationCenter(
    notifications,
    silent
  )
  const overlayAnim = useAnimationCategory('overlays')

  const handleOpen = (n) => {
    setOpen(false)
    setUnread(0)
    onOpen?.(n)
  }

  return (
    <div className="notif-center" ref={ref}>
      <button
        type="button"
        className="title-bar-btn notif-bell"
        onClick={toggle}
        data-tooltip="Direct Messages"
        aria-label="Direct Messages"
      >
        <IconInbox size={16} />
        <UnreadBadge count={unread} />
      </button>

      <NotificationToast toast={toast} hidden={open || silent} anim={overlayAnim} />

      <NotificationPanel
        open={open}
        title="Inbox"
        emptyText="No new messages"
        notifications={notifications}
        onClear={onClear}
        anim={overlayAnim}
        renderItem={(n) => (
          <button
            type="button"
            className="notif-item clickable"
            key={n.id}
            onClick={() => handleOpen(n)}
          >
            <NotificationText notification={n} />
          </button>
        )}
      />
    </div>
  )
}

export default Inbox
