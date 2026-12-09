/* eslint-disable react/prop-types -- The renderer does not use runtime PropTypes. */
import { useCallback, useEffect, useId, useLayoutEffect, useRef, useState } from 'react'
import { AnimatePresence } from 'motion/react'
import './ClientProfile.css'
import {
  IconBroadcast,
  IconCheck,
  IconChevronDown,
  IconClock,
  IconDots,
  IconHandFinger,
  IconHeadphonesOff,
  IconMessage2,
  IconMicrophoneOff,
  IconMoodSilence,
  IconPencil,
  IconPhone,
  IconPhotoUp,
  IconPlus,
  IconScreenShare,
  IconTrash,
  IconUsersGroup,
  IconVolume,
  IconVolume2,
  IconVolume4,
  IconVolumeOff,
  IconX,
  IconZoomIn
} from '@tabler/icons-react'
import { RoleIcon } from '../lib/roleIcon'
import { useClientActions } from '../context/ClientActionsContext'
import { STATUSES, STATUS_MESSAGE_MAX, statusLabel } from '../lib/presence'
import { useMenuPosition } from '../lib/menuPosition'
import { renderInlineMarkdown, renderMarkdown } from '../lib/markdown'
import { useImageColors, bannerGradient } from '../lib/imageColors'
import { measureCell, pylonStill } from '../lib/pylonArt'
import { fileToAvatarDataUrl } from '../lib/avatarFile'
import { getServerLimits } from '../lib/attachments'
import { activityType } from '../lib/activities/activityTypes'
import { useWheelSlider } from '../lib/useWheelSlider'
import { useClientVolume } from '../lib/useClientVolume'
import {
  CLEARS_IN_REFRESH_MS,
  LAST_SEEN_REFRESH_MS,
  aboutCounter,
  clearAfterChoices,
  editableRoleIds,
  clearsInText,
  versionLine,
  formatMemberSince,
  lastSeenOf,
  lastSeenText,
  mainAction,
  memberForText,
  memberSinceMs,
  presenceLine,
  rightNowRows,
  showCallAction,
  statusCounter,
  statusPatch,
  voiceChannelOf,
  volumeLevel
} from '../lib/clientProfile'
import { useClientMenu } from './ClientContextMenu'
import { GroupChoices, RoleChoices } from './RoleGroupChoices'
import ImageViewer from './ImageViewer'

// The glyph on the voice row's chip, as the sidebar row draws the same states.
const CHIP_ICONS = {
  server_mute: IconMoodSilence,
  server_deaf: IconHeadphonesOff,
  self_deaf: IconHeadphonesOff,
  self_mute: IconMicrophoneOff
}

const VOLUME_ICONS = {
  off: IconVolumeOff,
  low: IconVolume4,
  mid: IconVolume2,
  full: IconVolume
}

// Where the tower stands along the banner, as a share of its width: right of
// centre, clear of the avatar that overlaps the banner's lower left.
const BANNER_TOWER_AT = 0.74

// The idle screen's tower and its rings, as one still frame across the banner.
// The character grid is sized to the banner, so it is redrawn when the banner's
// width changes by a whole column. Decorative.
function BannerArt() {
  const ref = useRef(null)

  useLayoutEffect(() => {
    const pre = ref.current
    const banner = pre?.parentElement
    if (!banner) return

    // The cell is measured on the first draw that finds the banner laid out: a
    // profile mounted while its tab is hidden has no size to measure yet.
    let cell = null
    let drawn = null
    const draw = () => {
      const { width, height } = banner.getBoundingClientRect()
      if (!width || !height) return
      cell ??= measureCell(pre)
      const { charW, lineH } = cell
      if (!charW || !lineH) {
        cell = null
        return
      }
      const cols = Math.ceil(width / charW)
      const rows = Math.ceil(height / lineH)
      const size = `${cols}x${rows}`
      if (!cols || !rows || size === drawn) return
      drawn = size
      const tipCol = Math.round((width * BANNER_TOWER_AT) / charW)
      const { html, tipX, tipY } = pylonStill({ cols, rows, charW, lineH, tipCol })
      pre.innerHTML = html
      // Where the glow behind the beacon is centred (ClientProfile.css).
      pre.style.setProperty('--pylon-x', `${tipX}px`)
      pre.style.setProperty('--pylon-y', `${tipY}px`)
    }

    draw()
    const ro = new ResizeObserver(draw)
    ro.observe(banner)
    return () => ro.disconnect()
  }, [])

  return <pre ref={ref} className="client-profile-banner-art" aria-hidden="true" />
}

// A menu fixed to the window at `pos`: { x, y } for one opened at the pointer,
// with `flipY` for one hung under its button. Closes on an outside press or
// Escape. Escape is marked handled so the app-level Escape (Main.jsx) doesn't
// also close the tab underneath.
function ProfileMenu({ className, pos, onClose, children }) {
  const ref = useRef(null)
  const style = useMenuPosition(ref, pos)

  useEffect(() => {
    const close = (e) => {
      if (ref.current && !ref.current.contains(e.target)) onClose()
    }
    const onKey = (e) => {
      if (e.key === 'Escape' && !e.defaultPrevented) {
        e.preventDefault()
        onClose()
      }
    }
    document.addEventListener('mousedown', close)
    document.addEventListener('keydown', onKey)
    return () => {
      document.removeEventListener('mousedown', close)
      document.removeEventListener('keydown', onKey)
    }
  }, [onClose])

  return (
    <div className={className} ref={ref} style={style}>
      {children}
    </div>
  )
}

// The time now, read again every `intervalMs` while mounted. It is held by the
// small components that word a server time against it, so a tick re-renders
// only them. Each is keyed by the time it words, so a new one is worded against
// a fresh reading rather than one up to an interval old. The clock is this
// machine's, uncorrected.
function useNow(intervalMs) {
  const [now, setNow] = useState(() => Date.now())
  useEffect(() => {
    const timer = setInterval(() => setNow(Date.now()), intervalMs)
    return () => clearInterval(timer)
  }, [intervalMs])
  return now
}

// "Last seen 3 h ago" on the presence line of someone offline.
function LastSeen({ at }) {
  const now = useNow(LAST_SEEN_REFRESH_MS)
  return lastSeenText(at, now)
}

// "Clears in 48 min" at the end of the status box, for a message set to clear
// itself. Gone once that time has passed; the server clears the message itself
// a few seconds later.
function ClearsIn({ at }) {
  const now = useNow(CLEARS_IN_REFRESH_MS)
  const text = clearsInText(at, now)
  if (!text) return null
  return (
    <span className="client-profile-status-clears">
      <IconClock size={14} aria-hidden="true" />
      {text}
    </span>
  )
}

// A one-line editor swapped in for the text it edits: Enter saves, Escape
// cancels, and the hint under it offers both to the mouse. `aside` (or
// `renderAside(value)`) goes at the other end of the hint's line. Escape is
// marked handled for the same reason as a menu's.
function InlineInput({
  className,
  initialText,
  label,
  maxLength,
  canSave,
  isInvalid,
  onSave,
  onCancel,
  aside,
  renderAside
}) {
  const [value, setValue] = useState(initialText)
  const ref = useRef(null)
  const saveDisabled = canSave ? !canSave(value) : false
  const invalid = isInvalid ? isInvalid(value) : false

  useLayoutEffect(() => {
    const el = ref.current
    el.focus({ preventScroll: true })
    el.setSelectionRange(el.value.length, el.value.length)
  }, [])

  const submit = () => {
    if (!saveDisabled) onSave(value)
  }

  return (
    <div className="client-profile-edit">
      <input
        ref={ref}
        className={className}
        value={value}
        maxLength={maxLength}
        placeholder={label}
        aria-label={label}
        aria-invalid={invalid || undefined}
        onChange={(e) => setValue(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === 'Enter') {
            e.preventDefault()
            submit()
          } else if (e.key === 'Escape') {
            e.preventDefault()
            onCancel()
          }
        }}
      />
      <div className="client-profile-edit-foot">
        <div className="client-profile-edit-hint">
          Enter to{' '}
          <button type="button" disabled={saveDisabled} onClick={submit}>
            save
          </button>
          {' · '}Esc to{' '}
          <button type="button" onClick={onCancel}>
            cancel
          </button>
        </div>
        {renderAside ? renderAside(value) : aside}
      </div>
    </div>
  )
}

// The status message's editor: the one-line editor, and beside its hint the
// choice of when the message clears itself plus a live code-point counter so
// an over-limit draft cannot be lost on submit. A message that already has a
// clear time opens on keeping it. `onSave` gets the text, the choice, and the
// choice the editor opened on.
function StatusEditor({ message, expiresAt, onSave, onCancel }) {
  const [choices] = useState(() => clearAfterChoices(expiresAt, Date.now()))
  const [choice, setChoice] = useState(choices[0].value)

  return (
    <InlineInput
      className="client-profile-status-input"
      initialText={message ?? ''}
      label="Status message"
      maxLength={STATUS_MESSAGE_MAX * 2}
      isInvalid={(text) => statusCounter(text).over}
      canSave={(text) => !statusCounter(text).over}
      onSave={(text) => onSave(text, choice, choices[0].value)}
      onCancel={onCancel}
      renderAside={(text) => {
        const counter = statusCounter(text)
        return (
          <div className="client-profile-status-aside">
            <label className="client-profile-clear-after">
              Clear after
              <select
                value={choice}
                onChange={(e) => setChoice(e.target.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Escape') {
                    e.preventDefault()
                    onCancel()
                  }
                }}
              >
                {choices.map((c) => (
                  <option key={c.value} value={c.value}>
                    {c.label}
                  </option>
                ))}
              </select>
            </label>
            <span className={`client-profile-char-count${counter.over ? ' over' : ''}`}>
              {counter.label}
            </span>
          </div>
        )
      }}
    />
  )
}

// An About me as it is read: the chat's markdown, minus diagrams, with the line
// breaks they typed, cut off at six lines' height (ClientProfile.css) with a
// toggle for the rest. The toggle shows only when the cut-off box holds more
// than it shows, which has to be measured: where the lines break depends on the
// pane's width. On our own profile `onEdit` makes the text the way into its
// editor, as the status box is into its own.
function AboutText({ text, resolveMention, onEdit }) {
  const [expanded, setExpanded] = useState(false)
  const [cut, setCut] = useState(false)
  const ref = useRef(null)

  // Only the cut-off box can tell; opened up, it is as tall as its text. A new
  // observer reports once straight away, which is the first measurement.
  useEffect(() => {
    if (expanded) return
    const el = ref.current
    const observer = new ResizeObserver(() => setCut(el.scrollHeight > el.clientHeight + 1))
    observer.observe(el)
    return () => observer.disconnect()
  }, [expanded])

  return (
    <div className="client-profile-about">
      <div className={`client-profile-about-body${onEdit ? ' editable' : ''}`}>
        <div
          ref={ref}
          className={`chat-message-text client-profile-about-text${expanded ? ' expanded' : cut ? ' cut' : ''}`}
        >
          {renderMarkdown(text, resolveMention, undefined, { diagrams: false })}
        </div>
        {/* Laid over the text, under its links and scrolling blocks, like the
            status box's. */}
        {onEdit && (
          <button
            type="button"
            className="client-profile-about-edit"
            title="Edit about"
            aria-label="Edit about"
            onClick={onEdit}
          />
        )}
      </div>
      {(cut || expanded) && (
        <button
          type="button"
          className="client-profile-about-toggle"
          aria-expanded={expanded}
          onClick={() => setExpanded((open) => !open)}
        >
          {expanded ? 'Show less' : 'Show more'}
        </button>
      )}
    </div>
  )
}

// Our own About me, edited where it is read: Enter saves, Shift+Enter breaks
// the line, Escape cancels. The line under the box says so, and counts the
// text against the limit the server advertises. Past the limit the count takes
// the danger colour and nothing saves. Escape is marked handled for the same
// reason as a menu's.
function AboutEditor({ initialText, onSave, onCancel }) {
  const [value, setValue] = useState(initialText)
  const [limit] = useState(() => getServerLimits().about_chars)
  const ref = useRef(null)
  const counter = aboutCounter(value, limit)

  useLayoutEffect(() => {
    const el = ref.current
    el.focus({ preventScroll: true })
    el.setSelectionRange(el.value.length, el.value.length)
  }, [])

  const save = () => {
    if (!counter.over) onSave(value)
  }

  return (
    <>
      <textarea
        ref={ref}
        className="client-profile-about-input"
        rows={5}
        value={value}
        aria-label="About"
        aria-invalid={counter.over}
        onChange={(e) => setValue(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === 'Enter' && !e.shiftKey) {
            e.preventDefault()
            save()
          } else if (e.key === 'Escape') {
            e.preventDefault()
            onCancel()
          }
        }}
      />
      <div className="client-profile-edit-foot">
        <span className="client-profile-edit-hint">
          Enter to{' '}
          <button type="button" disabled={counter.over} onClick={save}>
            save
          </button>
          {' · '}Shift+Enter for a new line{' · '}Esc to{' '}
          <button type="button" onClick={onCancel}>
            cancel
          </button>
        </span>
        <span className={`client-profile-char-count${counter.over ? ' over' : ''}`}>
          {counter.label}
        </span>
      </div>
    </>
  )
}

// The optional note sent with a poke, in place of the Poke button, like the
// client menu's: Enter or the button sends, Escape puts the Poke button back.
function PokeNote({ onSend, onCancel }) {
  const [text, setText] = useState('')
  return (
    <div className="client-profile-poke">
      <input
        className="client-profile-poke-input"
        value={text}
        autoFocus
        placeholder="Add a message (optional)"
        aria-label="Poke message"
        onChange={(e) => setText(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === 'Enter') {
            e.preventDefault()
            onSend(text)
          } else if (e.key === 'Escape') {
            e.preventDefault()
            onCancel()
          }
        }}
      />
      <button
        type="button"
        className="client-profile-poke-send"
        title="Send poke"
        aria-label="Send poke"
        onClick={() => onSend(text)}
      >
        <IconHandFinger size={16} aria-hidden="true" />
      </button>
    </div>
  )
}

// Our own volume for this person's mic: the same level, mute and gestures as the
// sidebar row's menu (wheel to nudge, double-click back to 100%), from the one
// store both read.
function VolumeRow({ clientId }) {
  const volume = useClientVolume(clientId)
  const wheelRef = useWheelSlider(volume.onChange)
  const sliderId = useId()
  const shown = volume.muted ? 0 : volume.value
  const Icon = VOLUME_ICONS[volumeLevel(volume.value, volume.muted)]
  const muteLabel = volume.muted ? 'Unmute for me' : 'Mute for me'
  const modified = shown !== 100 || volume.muted

  return (
    <div className="client-profile-row">
      <button
        type="button"
        className="client-profile-row-icon client-profile-volume-toggle"
        title={muteLabel}
        aria-label={muteLabel}
        aria-pressed={volume.muted}
        onClick={volume.onToggleMute}
      >
        <Icon size={18} aria-hidden="true" />
      </button>
      <label className="client-profile-volume-label" htmlFor={sliderId}>
        Their volume
      </label>
      <div className="client-profile-volume-slider-wrap">
        <span className="client-profile-volume-center-tick" aria-hidden="true" />
        <input
          id={sliderId}
          ref={wheelRef}
          type="range"
          className="client-profile-volume-slider"
          min={0}
          max={200}
          value={shown}
          onChange={volume.onChange}
          onDoubleClick={volume.onReset}
          title="Volume — 100% is normal, drag right to boost (double-click to reset)"
        />
      </div>
      {modified ? (
        <button
          type="button"
          className="client-profile-volume-value client-profile-volume-reset"
          title="Reset volume to 100%"
          aria-label={`Volume ${shown}%, reset to 100%`}
          onClick={volume.onReset}
        >
          {shown}%
        </button>
      ) : (
        <span className="client-profile-volume-value">{shown}%</span>
      )}
    </div>
  )
}

// One "Right now" row that is not the volume: a glyph in a disc, two lines of
// text (with clickable channel and participant links), then the voice row's
// mute chip or the row's button.
function RightNowRow({ row, icon: Icon, onAction, onOpenChannel, onOpenClient }) {
  const ChipIcon = row.chip ? CHIP_ICONS[row.chip.kind] : null
  const channelLink = (channelId, name) =>
    channelId != null && onOpenChannel ? (
      <button
        type="button"
        className="client-profile-inline-link"
        onClick={() => onOpenChannel(channelId)}
      >
        {name}
      </button>
    ) : (
      name
    )

  const titleContent =
    row.kind === 'voice' && row.channelName ? (
      <>
        {row.call ? 'In a call · ' : 'In voice · '}
        {channelLink(row.channelId, row.channelName)}
      </>
    ) : (
      row.title
    )

  let detailContent = row.detail
  if (row.kind === 'voice' && row.participants) {
    const { named, rest } = row.participants
    detailContent = (
      <>
        {'With '}
        {named.map((person, i) => (
          <span key={person.id}>
            {i > 0 && (rest.length > 0 ? ', ' : ' and ')}
            {!person.self && onOpenClient ? (
              <button
                type="button"
                className="client-profile-inline-link"
                onClick={() => onOpenClient(person.id)}
              >
                {person.name}
              </button>
            ) : (
              person.name
            )}
          </span>
        ))}
        {rest.length > 0 && (
          <>
            {' and '}
            <span className="client-profile-with-rest" title={rest.map((p) => p.name).join(', ')}>
              {rest.length} {rest.length === 1 ? 'other' : 'others'}
            </span>
          </>
        )}
      </>
    )
  } else if (row.kind === 'stream' && row.channelName) {
    detailContent = (
      <>
        {'Live in '}
        {channelLink(row.channelId, row.channelName)}
      </>
    )
  } else if (row.kind === 'activity' && row.channelId != null && row.channelName) {
    detailContent = (
      <>
        {'Activity in '}
        {channelLink(row.channelId, row.channelName)}
      </>
    )
  }

  return (
    <div className="client-profile-row">
      <span className={`client-profile-row-icon ${row.kind}`} aria-hidden="true">
        <Icon size={18} />
      </span>
      <div className="client-profile-row-text">
        <span className="client-profile-row-title">{titleContent}</span>
        {detailContent && <span className="client-profile-row-detail">{detailContent}</span>}
      </div>
      {row.chip && (
        <span className="client-profile-chip">
          <ChipIcon size={14} aria-hidden="true" />
          {row.chip.label}
        </span>
      )}
      {row.action && (
        <button
          type="button"
          className="client-profile-btn small client-profile-row-action"
          onClick={() => onAction(row)}
        >
          {row.action.label}
        </button>
      )}
    </div>
  )
}

// The icon at the head of a role or group pill, in px.
const TAG_ICON_SIZE = 20

// The x on the corner of a role or group pill, shown while the pill is under the pointer or
// holds the focus.
function RemoveTag({ label, onRemove }) {
  return (
    <button
      type="button"
      className="client-profile-tag-remove"
      title={label}
      aria-label={label}
      onClick={onRemove}
    >
      <IconX size={12} aria-hidden="true" />
    </button>
  )
}

// The pill closing a list of roles or groups, which opens the list to add from.
function AddTag({ label, open, onMouseDown, onClick }) {
  return (
    <button
      type="button"
      className="client-profile-tag-add"
      aria-label={label}
      aria-expanded={open}
      onMouseDown={onMouseDown}
      onClick={onClick}
    >
      Add
      <IconPlus size={14} aria-hidden="true" />
    </button>
  )
}

// The profile shown in the main area when a client is clicked: a hero card
// (banner, avatar, name, presence, what you can do with them, their status
// message), then what they are doing right now and their About me beside their
// details. What each part shows is decided in lib/clientProfile.
//
// Our own profile has no actions; instead its name, avatar, status, status
// message and About me are edited in place. Other people's are view-only.
function ClientSummary({
  client,
  roles = [],
  vanity = [],
  isSelf = false,
  onSetAvatar,
  onSetAbout,
  appVersion,
  selfId,
  selfChannelId = null,
  channels = [],
  rooms = [],
  roomTabs,
  liveStreams,
  activityNameOf,
  onJoinChannel,
  onJoinDmCall,
  onJoinAndWatch,
  onJoinRoom,
  onOpenChannel
}) {
  const clientActions = useClientActions()
  const {
    clients = [],
    presences,
    onOpenDm,
    onCall,
    onPoke,
    onSetNickname,
    onSetPresence,
    onShowClientSummary,
    onWatchStream,
    onAssignRole,
    onRemoveRole,
    onToggleVanity,
    onOpenRolesGroups,
    canManageRoles = false
  } = clientActions

  const initial = client?.name?.charAt(0).toUpperCase() ?? '?'
  const hasAvatar = !!client?.avatar
  const canEditAvatar = isSelf && !!onSetAvatar
  const canEditName = isSelf && !!onSetNickname
  const canEditPresence = isSelf && !!onSetPresence
  const canEditAbout = isSelf && !!onSetAbout

  // Full-size avatar lightbox (clicking an existing avatar, like a chat image).
  const [viewerOpen, setViewerOpen] = useState(false)
  // The open menu on the page, one at a time:
  // { kind: 'avatar' | 'status' | 'roles' | 'groups', pos }.
  const [menu, setMenu] = useState(null)
  const closeMenu = useCallback(() => setMenu(null), [])
  const [editingName, setEditingName] = useState(false)
  const [editingStatus, setEditingStatus] = useState(false)
  const [editingAbout, setEditingAbout] = useState(false)
  const [pokeOpen, setPokeOpen] = useState(false)
  const avatarInputRef = useRef(null)

  // The rest of the client menu (moderation actions not already on the page).
  const { menu: moreMenu, openMenu, canOpen: canOpenMore } = useClientMenu(clientActions)

  // Banner gradient sampled from the avatar. Null (no avatar / unreadable
  // image) leaves the neutral banner.
  const bannerColors = useImageColors(client?.avatar)

  // Presence is user-level and lives in the shared map, not on the client record.
  const presence = presences?.[client?.id]
  const line = presenceLine(presence, isSelf)
  const lastSeen = lastSeenOf(presence, isSelf)
  const statusMessage = presence?.status_message || null
  const statusExpiresAt = presence?.status_expires_at ?? null
  const version = versionLine(presence, isSelf, appVersion)

  // Our own About me is always there, to be read or to be written.
  const about = client?.about || null
  const showAbout = !!about || canEditAbout

  const main = mainAction({ client, channels, clients, selfId, selfChannelId })
  const showCall = showCallAction({ client, channels, selfId })
  const moreOpts = {
    isSelf: false,
    profileMode: true,
    rosterMode: true,
    hasVisibleVoice: !!voiceChannelOf(client, channels),
    // Invisible reads as offline, but someone sitting in a channel is connected.
    isConnected: line.status !== 'offline' || client?.channel_id != null
  }
  const showMore = canOpenMore(client, moreOpts)
  const rows = rightNowRows({
    client,
    isSelf,
    selfId,
    selfChannelId,
    channels,
    clients,
    liveStreams,
    rooms,
    roomTabs,
    activityNameOf
  })
  const joinedMs = memberSinceMs(client?.id)
  const memberSince = formatMemberSince(joinedMs)
  const memberFor = memberForText(joinedMs)
  // A `<@id>` in their About me shows as the name, as it would in chat.
  const resolveMention = (id) => clients.find((c) => String(c.id) === id)?.name
  // The roles this client has explicitly been granted (role_ids), resolved to
  // names. 'everyone' is implicit and not in role_ids, so it won't appear here.
  const assignedRoles = roles.filter((r) => (client?.role_ids || []).includes(r.id))
  // Vanity groups this client is in (vanity_ids), resolved the same way.
  const assignedGroups = vanity.filter((g) => (client?.vanity_ids || []).includes(g.id))
  // What we may change here. Each list is shown, even empty, to whoever can
  // add to it.
  const editableRoles = editableRoleIds({
    viewer: clients.find((c) => c.id === selfId),
    client,
    roles,
    canManageRoles
  })
  const pickableRoles = roles.filter((r) => editableRoles.has(r.id))
  const canEditRoles = pickableRoles.length > 0 && !!onAssignRole && !!onRemoveRole
  const canEditGroups = !!client && canManageRoles && !!onToggleVanity
  const showRoles = assignedRoles.length > 0 || canEditRoles
  const showGroups = assignedGroups.length > 0 || canEditGroups

  // A menu hung under the button that opens it; a second press closes it.
  const toggleMenuUnder = (kind) => (e) => {
    const r = e.currentTarget.getBoundingClientRect()
    const pos = { x: r.left, y: r.bottom + 6, flipY: r.top - 6 }
    setMenu((open) => (open?.kind === kind ? null : { kind, pos }))
  }
  // Keeps the outside-press handler from closing the menu on mousedown only for
  // the click to open it again.
  const keepMenu = (e) => e.stopPropagation()

  // Same downscale/re-encode pipeline as everywhere else (lib/avatarFile).
  const handleAvatarFile = (e) => {
    const file = e.target.files?.[0]
    e.target.value = ''
    if (!file) return
    fileToAvatarDataUrl(file, onSetAvatar)
  }

  // Avatar present → view it full size; absent → (self only) pick a file to set one.
  const handleAvatarClick = () => {
    if (hasAvatar) setViewerOpen(true)
    else if (canEditAvatar) avatarInputRef.current?.click()
  }

  const handleAvatarContextMenu = (e) => {
    if (!canEditAvatar) return
    e.preventDefault()
    setMenu({ kind: 'avatar', pos: { x: e.clientX, y: e.clientY } })
  }

  const replaceAvatar = () => {
    closeMenu()
    avatarInputRef.current?.click()
  }

  const removeAvatar = () => {
    closeMenu()
    onSetAvatar?.(null)
  }

  // A blank name is not one: the editor stays open on it.
  const saveName = (text) => {
    const name = text.trim()
    if (!name) return
    setEditingName(false)
    if (name !== client?.name) onSetNickname(name)
  }

  // Sends what the editor changed, if anything: the message, with the time it
  // clears itself after (statusPatch). An over-limit draft stays open so the
  // user can trim it instead of losing what they typed.
  const saveStatusMessage = (text, choice, openedOn) => {
    if (statusCounter(text).over) return
    setEditingStatus(false)
    const patch = statusPatch({
      text,
      choice,
      openedOn,
      message: statusMessage,
      expiresAt: statusExpiresAt,
      now: Date.now()
    })
    if (patch) onSetPresence(patch)
  }

  const clearStatusMessage = () => {
    onSetPresence({ status_message: null })
  }

  // Blank is rejected by the server, so an emptied box removes the About me
  // (null) rather than sending something we know will bounce.
  const saveAbout = (text) => {
    const next = text.trim() || null
    setEditingAbout(false)
    if (next !== about) onSetAbout(next)
  }

  const pickStatus = (status) => {
    closeMenu()
    onSetPresence({ status })
  }

  // The same join as double-clicking the channel in the sidebar; a DM's call
  // goes through the call's own join.
  const joinVoice = () => {
    if (!main.isDm) onJoinChannel?.(main.channelId)
    else onJoinDmCall?.(channels.find((c) => c.id === main.channelId))
  }

  const sendPoke = (text) => {
    setPokeOpen(false)
    onPoke?.(client.id, text)
  }

  // Hung under the button rather than opened at the pointer, so a press from
  // the keyboard (which has no pointer position) lands it in the same place.
  const openMore = (e) => {
    const r = e.currentTarget.getBoundingClientRect()
    const at = {
      clientX: r.left,
      clientY: r.bottom + 6,
      preventDefault: () => e.preventDefault(),
      stopPropagation: () => e.stopPropagation()
    }
    openMenu(at, client, moreOpts)
  }

  const handleRowAction = (row) => {
    if (row.action.kind === 'watch') onWatchStream?.(client.id)
    else if (row.action.kind === 'join-watch') onJoinAndWatch?.(row.action.channelId, client.id)
    else if (row.action.kind === 'room') onJoinRoom?.(row.roomId)
  }

  // The frame is interactive when there's an image to expand or (for self) an
  // avatar to set. Otherwise it's a plain, non-clickable initial.
  const avatarInteractive = hasAvatar || canEditAvatar
  const avatarTitle = hasAvatar
    ? canEditAvatar
      ? 'View avatar (right-click for options)'
      : 'View avatar'
    : 'Set avatar'
  const avatarContent = hasAvatar ? (
    <img className="client-profile-avatar-img" src={client.avatar} alt="" />
  ) : (
    initial
  )
  const hasSide = !!memberSince || !!version || showRoles || showGroups

  return (
    <div className={`client-profile${isSelf ? ' is-self' : ''}`}>
      <div className="client-profile-column">
        <section className="client-profile-hero">
          <div
            className={`client-profile-banner${bannerColors ? ' tinted' : ''}`}
            style={bannerGradient(bannerColors)}
          >
            <BannerArt />
          </div>

          <div className="client-profile-identity">
            <div className="client-profile-avatar-wrap">
              {avatarInteractive ? (
                <button
                  type="button"
                  className="client-profile-avatar client-profile-avatar-btn"
                  title={avatarTitle}
                  aria-label={avatarTitle}
                  onClick={handleAvatarClick}
                  onContextMenu={handleAvatarContextMenu}
                >
                  {avatarContent}
                  <span className="client-profile-avatar-overlay" aria-hidden="true">
                    {hasAvatar ? <IconZoomIn size={28} /> : <IconPhotoUp size={28} />}
                  </span>
                </button>
              ) : (
                <span className="client-profile-avatar" aria-hidden="true">
                  {avatarContent}
                </span>
              )}
              {canEditAvatar && (
                <button
                  type="button"
                  className="client-profile-avatar-edit"
                  title="Change avatar"
                  aria-label="Change avatar"
                  aria-expanded={menu?.kind === 'avatar'}
                  onMouseDown={keepMenu}
                  onClick={toggleMenuUnder('avatar')}
                >
                  <IconPhotoUp size={16} aria-hidden="true" />
                </button>
              )}
              <span
                className={`client-profile-dot presence-${line.status}`}
                role="img"
                title={line.label}
                aria-label={line.label}
              />
            </div>

            <div className="client-profile-heading">
              <div className="client-profile-name-row">
                {editingName ? (
                  <InlineInput
                    className="client-profile-name-input"
                    initialText={client?.name ?? ''}
                    label="Display name"
                    canSave={(text) => text.trim().length > 0}
                    onSave={saveName}
                    onCancel={() => setEditingName(false)}
                  />
                ) : (
                  <>
                    <h1 className="client-profile-name">{client?.name ?? 'Unknown user'}</h1>
                    {canEditName && (
                      <button
                        type="button"
                        className="client-profile-name-edit"
                        title="Edit display name"
                        aria-label="Edit display name"
                        onClick={() => setEditingName(true)}
                      >
                        <IconPencil size={16} aria-hidden="true" />
                      </button>
                    )}
                  </>
                )}
              </div>
              {canEditPresence ? (
                <div className="client-profile-presence">
                  <button
                    type="button"
                    className="client-profile-status-pill"
                    aria-label={`Change status, currently ${line.label}`}
                    aria-expanded={menu?.kind === 'status'}
                    onMouseDown={keepMenu}
                    onClick={toggleMenuUnder('status')}
                  >
                    <span
                      className={`client-profile-status-pill-dot presence-${line.status}`}
                      aria-hidden="true"
                    />
                    {line.label}
                    <IconChevronDown size={12} aria-hidden="true" />
                  </button>
                </div>
              ) : (
                <div className="client-profile-presence">
                  {line.label}
                  {lastSeen !== null && (
                    <>
                      {' · '}
                      <LastSeen key={lastSeen} at={lastSeen} />
                    </>
                  )}
                </div>
              )}
            </div>

            {client && !isSelf && (
              <div className="client-profile-actions">
                {main.kind === 'join' && (
                  <button type="button" className="client-profile-btn primary" onClick={joinVoice}>
                    {main.isDm ? (
                      <IconPhone size={16} aria-hidden="true" />
                    ) : (
                      <IconBroadcast size={16} aria-hidden="true" />
                    )}
                    <span className="client-profile-btn-label">{main.label}</span>
                  </button>
                )}
                <button
                  type="button"
                  className={`client-profile-btn${main.kind === 'message' ? ' primary' : ''}`}
                  onClick={() => onOpenDm?.(client.id)}
                >
                  <IconMessage2 size={16} aria-hidden="true" />
                  Message
                </button>
                {showCall && (
                  <button
                    type="button"
                    className="client-profile-btn"
                    onClick={() => onCall?.(client.id)}
                  >
                    <IconPhone size={16} aria-hidden="true" />
                    Call
                  </button>
                )}
                {pokeOpen ? (
                  <PokeNote onSend={sendPoke} onCancel={() => setPokeOpen(false)} />
                ) : (
                  <button
                    type="button"
                    className="client-profile-btn"
                    onClick={() => setPokeOpen(true)}
                  >
                    <IconHandFinger size={16} aria-hidden="true" />
                    Poke
                  </button>
                )}
                {showMore && (
                  <button
                    type="button"
                    className="client-profile-btn icon"
                    title="More actions"
                    aria-label="More actions"
                    onClick={openMore}
                  >
                    <IconDots size={16} aria-hidden="true" />
                  </button>
                )}
              </div>
            )}
          </div>

          {/* The status message: shown to everyone when set. On our own profile
              it is also where one is set, changed or cleared. */}
          {(statusMessage || canEditPresence) && (
            <div className="client-profile-status">
              {editingStatus ? (
                <StatusEditor
                  message={statusMessage}
                  expiresAt={statusExpiresAt}
                  onSave={saveStatusMessage}
                  onCancel={() => setEditingStatus(false)}
                />
              ) : statusMessage ? (
                <div className={`client-profile-status-box${canEditPresence ? ' editable' : ''}`}>
                  <p className="client-profile-status-text">
                    {renderInlineMarkdown(statusMessage)}
                  </p>
                  {statusExpiresAt !== null && (
                    <ClearsIn key={statusExpiresAt} at={statusExpiresAt} />
                  )}
                  {canEditPresence && (
                    <div className="client-profile-status-actions">
                      <button
                        type="button"
                        className="client-profile-status-action"
                        title="Edit status message"
                        aria-label="Edit status message"
                        onClick={() => setEditingStatus(true)}
                      >
                        <IconPencil size={15} aria-hidden="true" />
                      </button>
                      <button
                        type="button"
                        className="client-profile-status-action danger"
                        title="Clear status message"
                        aria-label="Clear status message"
                        onClick={clearStatusMessage}
                      >
                        <IconX size={15} aria-hidden="true" />
                      </button>
                    </div>
                  )}
                  {/* Laid over the whole box, under its links and buttons, so a
                      press anywhere else on it edits. */}
                  {canEditPresence && (
                    <button
                      type="button"
                      className="client-profile-status-edit"
                      title="Edit status message"
                      aria-label="Edit status message"
                      onClick={() => setEditingStatus(true)}
                    />
                  )}
                </div>
              ) : (
                <button
                  type="button"
                  className="client-profile-status-set"
                  onClick={() => setEditingStatus(true)}
                >
                  <IconPlus size={14} aria-hidden="true" />
                  Set a status
                </button>
              )}
            </div>
          )}
        </section>

        {(rows.length > 0 || showAbout || hasSide) && (
          <div className="client-profile-body">
            {(rows.length > 0 || showAbout) && (
              <div className="client-profile-main">
                {rows.length > 0 && (
                  <section className="client-profile-section">
                    <h2 className="client-profile-section-title">Right Now</h2>
                    <div className="client-profile-rows">
                      {rows.map((row) =>
                        row.kind === 'volume' ? (
                          <VolumeRow key={row.key} clientId={client.id} />
                        ) : (
                          <RightNowRow
                            key={row.key}
                            row={row}
                            icon={
                              row.kind === 'voice'
                                ? row.call
                                  ? IconPhone
                                  : IconBroadcast
                                : row.kind === 'stream'
                                  ? IconScreenShare
                                  : activityType(row.activityId).icon
                            }
                            onAction={handleRowAction}
                            onOpenChannel={onOpenChannel}
                            onOpenClient={onShowClientSummary}
                          />
                        )
                      )}
                    </div>
                  </section>
                )}

                {/* Their About me: shown to everyone when set. On our own
                    profile it is also where one is written, changed or
                    removed. */}
                {showAbout && (
                  <section className="client-profile-section">
                    <div className="client-profile-section-head">
                      <h2 className="client-profile-section-title">About</h2>
                      {canEditAbout && about && !editingAbout && (
                        <button
                          type="button"
                          className="client-profile-section-edit"
                          title="Edit about"
                          aria-label="Edit about"
                          onClick={() => setEditingAbout(true)}
                        >
                          <IconPencil size={15} aria-hidden="true" />
                        </button>
                      )}
                    </div>
                    {editingAbout ? (
                      <AboutEditor
                        initialText={about ?? ''}
                        onSave={saveAbout}
                        onCancel={() => setEditingAbout(false)}
                      />
                    ) : about ? (
                      <AboutText
                        key={about}
                        text={about}
                        resolveMention={resolveMention}
                        onEdit={canEditAbout ? () => setEditingAbout(true) : undefined}
                      />
                    ) : (
                      <button
                        type="button"
                        className="client-profile-about-set"
                        onClick={() => setEditingAbout(true)}
                      >
                        <IconPlus size={14} aria-hidden="true" />
                        Add about
                      </button>
                    )}
                  </section>
                )}
              </div>
            )}

            {hasSide && (
              <div className="client-profile-side">
                {memberSince && (
                  <section className="client-profile-section">
                    <h2 className="client-profile-section-title">Client Joined</h2>
                    <p className="client-profile-joined">
                      {memberSince}
                      {memberFor && <span className="client-profile-joined-age">{memberFor}</span>}
                    </p>
                  </section>
                )}

                {/* Roles and groups, each a wrap of pills. Whoever may change
                    one gets an x on the pill under the pointer and an Add pill
                    at the end of the list. */}
                {showRoles && (
                  <section className="client-profile-section">
                    <h2 className="client-profile-section-title">Server Roles</h2>
                    <ul className="client-profile-tags">
                      {assignedRoles.map((r) => (
                        <li key={r.id} className="client-profile-tag">
                          <span className="client-profile-tag-glyph" aria-hidden="true">
                            <RoleIcon role={r} size={TAG_ICON_SIZE} />
                          </span>
                          {r.name}
                          {canEditRoles && editableRoles.has(r.id) && (
                            <RemoveTag
                              label={`Remove the ${r.name} role`}
                              onRemove={() => onRemoveRole(client.id, r.id)}
                            />
                          )}
                        </li>
                      ))}
                      {canEditRoles && (
                        <li>
                          <AddTag
                            label="Add a server role"
                            open={menu?.kind === 'roles'}
                            onMouseDown={keepMenu}
                            onClick={toggleMenuUnder('roles')}
                          />
                        </li>
                      )}
                    </ul>
                  </section>
                )}

                {showGroups && (
                  <section className="client-profile-section">
                    <h2 className="client-profile-section-title">Server Groups</h2>
                    <ul className="client-profile-tags">
                      {assignedGroups.map((g) => (
                        <li key={g.id} className="client-profile-tag">
                          <span className="client-profile-tag-glyph" aria-hidden="true">
                            {g.avatar ? (
                              <img src={g.avatar} alt="" className="client-profile-tag-img" />
                            ) : (
                              <IconUsersGroup size={TAG_ICON_SIZE} />
                            )}
                          </span>
                          {g.name}
                          {canEditGroups && (
                            <RemoveTag
                              label={`Remove from the ${g.name} group`}
                              onRemove={() => onToggleVanity(client.id, g.id, false)}
                            />
                          )}
                        </li>
                      ))}
                      {canEditGroups && (
                        <li>
                          <AddTag
                            label="Add a server group"
                            open={menu?.kind === 'groups'}
                            onMouseDown={keepMenu}
                            onClick={toggleMenuUnder('groups')}
                          />
                        </li>
                      )}
                    </ul>
                  </section>
                )}

                {/* The build they are connected with, from the Identify
                    handshake (carried on presence); on our own profile, this
                    app's. */}
                {version && (
                  <section className="client-profile-section">
                    <h2 className="client-profile-section-title">Pylon Version</h2>
                    <p className="client-profile-version">{version}</p>
                  </section>
                )}
              </div>
            )}
          </div>
        )}
      </div>

      {canEditAvatar && (
        <input
          ref={avatarInputRef}
          type="file"
          accept="image/*"
          style={{ display: 'none' }}
          onChange={handleAvatarFile}
        />
      )}

      <AnimatePresence>
        {viewerOpen && hasAvatar && (
          <ImageViewer
            src={client.avatar}
            name={`${client?.name ?? 'User'} avatar`}
            onClose={() => setViewerOpen(false)}
          />
        )}
      </AnimatePresence>

      {menu?.kind === 'avatar' && (
        <ProfileMenu className="channel-context-menu" pos={menu.pos} onClose={closeMenu}>
          <button type="button" className="channel-context-item" onClick={replaceAvatar}>
            <IconPhotoUp size={16} aria-hidden="true" /> Replace Avatar
          </button>
          {hasAvatar && (
            <button type="button" className="channel-context-item danger" onClick={removeAvatar}>
              <IconTrash size={16} aria-hidden="true" /> Remove Avatar
            </button>
          )}
        </ProfileMenu>
      )}

      {menu?.kind === 'status' && (
        <ProfileMenu
          className="client-context-menu client-profile-status-menu"
          pos={menu.pos}
          onClose={closeMenu}
        >
          {STATUSES.map((s) => (
            <button
              key={s}
              type="button"
              className="client-context-menu-item"
              aria-current={line.status === s}
              onClick={() => pickStatus(s)}
            >
              <span className={`presence-dot presence-${s}`} aria-hidden="true" />
              {statusLabel(s, true)}
              {line.status === s && (
                <IconCheck size={16} className="client-context-menu-trailing" aria-hidden="true" />
              )}
            </button>
          ))}
        </ProfileMenu>
      )}

      {/* The lists stay open after a press, so several can be given in one go;
          each row ticks once the server has agreed. */}
      {menu?.kind === 'roles' && canEditRoles && (
        <ProfileMenu
          className="client-context-menu client-profile-pick-menu"
          pos={menu.pos}
          onClose={closeMenu}
        >
          <RoleChoices
            client={client}
            roles={pickableRoles}
            onAssignRole={onAssignRole}
            onRemoveRole={onRemoveRole}
          />
        </ProfileMenu>
      )}

      {menu?.kind === 'groups' && canEditGroups && (
        <ProfileMenu
          className="client-context-menu client-profile-pick-menu"
          pos={menu.pos}
          onClose={closeMenu}
        >
          <GroupChoices
            client={client}
            vanity={vanity}
            onToggleVanity={onToggleVanity}
            onCreateGroup={() => {
              closeMenu()
              onOpenRolesGroups?.()
            }}
          />
        </ProfileMenu>
      )}

      {moreMenu}
    </div>
  )
}

export default ClientSummary
