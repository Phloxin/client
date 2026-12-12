import { useEffect, useState } from 'react'
import './TitleBar.css'
import { IconMinus, IconSquare, IconCopy, IconX } from '@tabler/icons-react'
import NotificationBell from './NotificationBell'
import Inbox from './Inbox'

// Discord-style custom title bar for the frameless main window. The left side
// hosts the notification bell (pinned far-left) plus a drag region; the center
// shows an app icon + title (both configurable via props); the right side hosts
// the minimize / maximize-restore / close controls. Drag regions use
// -webkit-app-region: drag in CSS; the buttons opt out.
//
// controlsOnly drops the bell/inbox and the icon+title, leaving a bare drag
// strip plus the window controls — used by the frameless stream popout.
//
// On Linux under a window manager (sway, Hyprland, i3, …) minimize + maximize do
// nothing useful, so only close shows; the preload decides (see desktopSession.js,
// including the PYLON_WINDOW_BUTTONS override). Windows and macOS show all three.
function TitleBar({
  controlsOnly = false,
  title,
  icon: Icon,
  notifications = [],
  onClearNotifications,
  onOpenNotification,
  dmNotifications = [],
  silentNotifications = false,
  onOpenDmNotification,
  onClearDmNotifications
}) {
  const ipc = window.electron?.ipcRenderer
  const [maximized, setMaximized] = useState(false)

  useEffect(() => {
    if (!ipc) return
    ipc.invoke('window-is-maximized').then((v) => setMaximized(!!v))
    const handler = (_e, value) => setMaximized(!!value)
    ipc.on('window-maximized-change', handler)
    return () => ipc.removeAllListeners('window-maximized-change')
  }, [ipc])

  const showMinMax = window.api?.showMinMaxButtons !== false
  // On the full bar the controls keep their width so the title stays centered;
  // the space left by the hidden buttons becomes drag area.
  const controlsClass =
    !showMinMax && !controlsOnly
      ? 'title-bar-controls title-bar-controls-close-only'
      : 'title-bar-controls'

  return (
    <div className={controlsOnly ? 'title-bar title-bar-bare' : 'title-bar'}>
      {/* Left region mirrors the controls' width so the centered title stays
          window-centered: the bell is pinned far-left, the rest is drag space. */}
      {!controlsOnly && (
        <div className="title-bar-controls-left">
          <NotificationBell
            notifications={notifications}
            onClear={onClearNotifications}
            onOpen={onOpenNotification}
            silent={silentNotifications}
          />
          <Inbox
            notifications={dmNotifications}
            onOpen={onOpenDmNotification}
            onClear={onClearDmNotifications}
            silent={silentNotifications}
          />
          <div className="title-bar-left-fill" aria-hidden="true" />
        </div>
      )}
      <div className="title-bar-drag">
        {!controlsOnly && (
          <>
            {Icon && <Icon size={16} className="title-bar-icon" stroke={2} />}
            <span className="title-bar-text">{title}</span>
          </>
        )}
      </div>
      <div className={controlsClass}>
        {showMinMax && (
          <>
            <button
              type="button"
              className="title-bar-btn"
              onClick={() => ipc?.send('window-minimize')}
              aria-label="Minimize"
            >
              <IconMinus size={16} />
            </button>
            <button
              type="button"
              className="title-bar-btn"
              onClick={() => ipc?.send('window-maximize-toggle')}
              aria-label={maximized ? 'Restore' : 'Maximize'}
            >
              {maximized ? <IconCopy size={14} /> : <IconSquare size={14} />}
            </button>
          </>
        )}
        <button
          type="button"
          className="title-bar-btn title-bar-close"
          onClick={() => ipc?.send('window-close')}
          aria-label="Close"
        >
          <IconX size={16} />
        </button>
      </div>
    </div>
  )
}

export default TitleBar
