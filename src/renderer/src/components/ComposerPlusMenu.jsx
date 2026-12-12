/* eslint-disable react/prop-types -- The renderer does not use runtime PropTypes. */
import { useEffect, useId, useLayoutEffect, useRef, useState } from 'react'
import {
  IconAlignLeft2,
  IconChevronRight,
  IconDeviceGamepad2,
  IconPaperclip,
  IconPlus,
  IconUsers
} from '@tabler/icons-react'
import './ComposerPlusMenu.css'

// Gap kept between the menus and the window edge.
const MARGIN = 8

// "2 players", or "2 to 4 players" when the range is open. Nothing for an activity with no players
// (a max of 0, such as Watch Together).
function playerCount({ min, max } = {}) {
  if (min == null && max == null) return null
  if (max === 0) return null
  const lo = min ?? max
  const hi = max ?? min
  if (lo === hi) return `${lo} player${lo === 1 ? '' : 's'}`
  return `${lo} to ${hi} players`
}

// Keeps something mounted after `show` goes false until the leave animations under `ref` have
// finished. Returns whether to render it and whether it is on its way out. With animations off
// nothing runs under it, so it goes at once.
function useLeaveAnimation(show) {
  const [mounted, setMounted] = useState(show)
  const ref = useRef(null)
  if (show && !mounted) setMounted(true)
  const leaving = !show && mounted

  useLayoutEffect(() => {
    if (!leaving) return
    const anims = ref.current?.getAnimations({ subtree: true }) ?? []
    if (anims.length === 0) {
      setMounted(false)
      return
    }
    // Settled either way: finished, or cancelled because the element went with its parent.
    // Reopening clears `live` first, so a cancel from that keeps it mounted.
    let live = true
    const done = () => live && setMounted(false)
    Promise.all(anims.map((a) => a.finished)).then(done, done)
    return () => {
      live = false
    }
  }, [leaving])

  return [show || mounted, leaving, ref]
}

// A poll is sent without files and files without a poll, so each blocks the other's item.
const ATTACH_BLOCKED = "A poll can't be sent with files. Remove the poll to attach."
const POLL_BLOCKED = "A poll can't be sent with files. Remove the files to add one."
const POLL_FORBIDDEN = "You can't make polls here"

// The composer's + button: Attach, Poll, and Activities with the channel's open rooms and what
// can be started. `access` is 'ok', 'unsupported' (the server has no room protocol this client
// speaks: Activities is disabled) or 'forbidden' (no CREATE_ACTIVITY: rooms can be joined,
// nothing started). `pollAccess` is the same for polls, except that a server without polls gets
// no Poll item at all. `pollPending` and `filesPending` say what the message already carries.
function ComposerPlusMenu({
  disabled,
  onAttach,
  catalog = [],
  rooms = [],
  roomTabs,
  access = 'ok',
  nameOf,
  onStartActivity,
  onJoinRoom,
  pollAccess = 'unsupported',
  pollPending = false,
  filesPending = false,
  onPoll
}) {
  const [open, setOpen] = useState(false)
  const [sub, setSub] = useState(false)
  const [anchor, setAnchor] = useState(null)
  const [left, setLeft] = useState(null)
  const rootRef = useRef(null)
  const buttonRef = useRef(null)
  const ids = useId()

  const close = () => {
    setOpen(false)
    setSub(false)
  }

  // A disabled composer shows no menu.
  const shown = open && !disabled
  const unsupported = access === 'unsupported'
  const [menusMounted, menusLeaving, menusRef] = useLeaveAnimation(shown && !!anchor)
  const [subMounted, subLeaving, subRef] = useLeaveAnimation(shown && sub && !unsupported)

  useEffect(() => {
    if (!shown) return
    const onDown = (e) => {
      if (rootRef.current?.contains(e.target)) return
      setOpen(false)
      setSub(false)
    }
    // Before the app's own Escape handling, which would otherwise close a preview tab.
    const onKey = (e) => {
      if (e.key !== 'Escape') return
      e.preventDefault()
      setOpen(false)
      setSub(false)
    }
    document.addEventListener('mousedown', onDown)
    document.addEventListener('keydown', onKey)
    return () => {
      document.removeEventListener('mousedown', onDown)
      document.removeEventListener('keydown', onKey)
    }
  }, [shown])

  // Above the button, pulled back inside the window when the submenu makes it wide. Keyed on
  // the submenu being mounted rather than open, so the width is taken again once it has left.
  useLayoutEffect(() => {
    const el = menusRef.current
    if (!shown || !anchor || !el) return
    const width = el.offsetWidth
    setLeft(Math.max(MARGIN, Math.min(anchor.left, window.innerWidth - width - MARGIN)))
  }, [shown, subMounted, anchor, rooms.length, catalog.length, menusRef])

  const toggle = () => {
    if (shown) return close()
    setAnchor(buttonRef.current?.getBoundingClientRect() ?? null)
    setLeft(null)
    setOpen(true)
  }

  const forbidden = access === 'forbidden'
  const pollShown = pollAccess !== 'unsupported'
  const attachBlocked = pollPending ? ATTACH_BLOCKED : null
  const pollBlocked = filesPending
    ? POLL_BLOCKED
    : pollAccess === 'forbidden' && !pollPending
      ? POLL_FORBIDDEN
      : null
  const buttonLabel = pollShown ? 'Attach, poll or activity' : 'Attach or start an activity'

  return (
    <div className="composer-plus" ref={rootRef}>
      <button
        type="button"
        ref={buttonRef}
        className={`chat-icon-btn${shown ? ' active' : ''}`}
        data-tooltip={buttonLabel}
        aria-label={buttonLabel}
        onClick={toggle}
        disabled={disabled}
        aria-haspopup="menu"
        aria-expanded={shown}
      >
        <IconPlus size={20} />
      </button>
      {menusMounted && anchor && (
        <div
          className={`composer-plus-menus${menusLeaving ? ' leaving' : ''}`}
          ref={menusRef}
          style={{
            left: left ?? anchor.left,
            bottom: window.innerHeight - anchor.top + 6,
            visibility: left == null ? 'hidden' : undefined
          }}
        >
          <div className="client-context-menu composer-plus-menu" role="menu">
            {/* aria-disabled rather than disabled, so the reason shows on hover;
                the hidden spans give it to screen readers as the description. */}
            <button
              type="button"
              className="client-context-menu-item"
              role="menuitem"
              aria-disabled={attachBlocked ? true : undefined}
              aria-describedby={attachBlocked ? `${ids}-attach-why` : undefined}
              data-tooltip={attachBlocked ?? undefined}
              onClick={() => {
                if (attachBlocked) return
                close()
                onAttach?.()
              }}
            >
              <IconPaperclip size={16} />
              Attach
            </button>
            {attachBlocked && (
              <span id={`${ids}-attach-why`} hidden>
                {attachBlocked}
              </span>
            )}
            {pollShown && (
              <button
                type="button"
                className="client-context-menu-item composer-poll-item"
                role="menuitem"
                aria-haspopup="dialog"
                aria-disabled={pollBlocked ? true : undefined}
                aria-describedby={pollBlocked ? `${ids}-poll-why` : undefined}
                data-tooltip={pollBlocked ?? undefined}
                data-tooltip-side="right"
                onClick={() => {
                  if (pollBlocked) return
                  close()
                  onPoll?.()
                }}
              >
                <IconAlignLeft2 size={16} />
                {pollPending ? 'Edit poll' : 'Poll'}
              </button>
            )}
            {pollShown && pollBlocked && (
              <span id={`${ids}-poll-why`} hidden>
                {pollBlocked}
              </span>
            )}
            <button
              type="button"
              className={`client-context-menu-item${sub ? ' active' : ''}`}
              role="menuitem"
              aria-haspopup="menu"
              aria-expanded={sub}
              disabled={unsupported}
              title={unsupported ? 'This server does not support activities' : undefined}
              onClick={() => setSub((s) => !s)}
            >
              <IconDeviceGamepad2 size={16} />
              Activities
              <IconChevronRight size={14} className="client-context-menu-trailing" />
            </button>
          </div>
          {subMounted && (
            <div
              ref={subRef}
              className={`client-context-menu composer-activities-menu${subLeaving ? ' leaving' : ''}`}
              role="menu"
            >
              {rooms.length > 0 && (
                <>
                  <div className="composer-menu-heading">In this channel</div>
                  {rooms.map((room) => {
                    const activity = catalog.find((a) => a.id === room.activity_id)
                    return (
                      <div key={room.id} className="composer-room-row">
                        <div className="composer-room-text">
                          <span className="composer-room-name">
                            {activity?.name ?? room.activity_id}
                          </span>
                          <span className="composer-room-meta">
                            <span className="composer-room-creator">
                              {nameOf?.(room.creator) || 'Unknown'}
                            </span>
                            <span className="composer-room-count">
                              <IconUsers size={12} />
                              {room.clients.length}
                            </span>
                          </span>
                        </div>
                        <button
                          type="button"
                          className="composer-room-join"
                          onClick={() => {
                            close()
                            onJoinRoom?.(room.id)
                          }}
                        >
                          {roomTabs?.has(room.id) ? 'Open' : 'Join'}
                        </button>
                      </div>
                    )
                  })}
                  <div className="client-context-menu-divider" aria-hidden="true" />
                </>
              )}
              <div className="composer-menu-heading">Start an activity</div>
              {catalog.map((activity) => (
                <button
                  key={activity.id}
                  type="button"
                  className="client-context-menu-item composer-activity-item"
                  role="menuitem"
                  disabled={forbidden}
                  title={forbidden ? "You can't start activities here" : undefined}
                  onClick={() => {
                    close()
                    onStartActivity?.(activity.id)
                  }}
                >
                  <span className="composer-activity-name">{activity.name}</span>
                  <span className="composer-activity-players">
                    {playerCount(activity.required_clients)}
                  </span>
                </button>
              ))}
            </div>
          )}
        </div>
      )}
    </div>
  )
}

export default ComposerPlusMenu
