import { useState, useRef, useEffect, useLayoutEffect, useId } from 'react'
import { AnimatePresence } from 'motion/react'
import './ClientSummary.css'
import { IconVolume, IconPencil, IconTrash, IconPhotoUp, IconZoomIn } from '@tabler/icons-react'
import ChannelPermissions from './ChannelPermissions'
import ImageViewer from './ImageViewer'
import { getServerLimits } from '../lib/attachments'
import {
  channelNameCounter,
  checkChannelName,
  checkUserLimit,
  userLimitNote
} from '../lib/channelEdit'
import { assetUrl } from '../lib/serverConfig'
import { fileToAvatarDataUrl } from '../lib/avatarFile'
import { useImageColors, bannerGradient } from '../lib/imageColors'
import { useMenuPosition } from '../lib/menuPosition'
import { renderInlineMarkdown } from '../lib/markdown'

// Inline editor for the channel description. Mirrors ChatPanel's MessageEditor:
// auto-grows, Enter saves, Shift+Enter newlines, Escape cancels. Empty is allowed
// (clears the description).
function DescriptionEditor({ initialText, onSave, onCancel }) {
  const [value, setValue] = useState(initialText)
  const ref = useRef(null)

  useLayoutEffect(() => {
    const el = ref.current
    if (!el) return
    el.focus({ preventScroll: true })
    el.setSelectionRange(el.value.length, el.value.length)
    el.parentElement.scrollIntoView({ block: 'nearest' })
  }, [])

  const submit = () => {
    const trimmed = value.trim()
    if (trimmed === initialText.trim()) onCancel()
    else onSave(trimmed)
  }

  const handleKeyDown = (e) => {
    if (e.key === 'Enter' && !e.shiftKey) {
      e.preventDefault()
      submit()
    } else if (e.key === 'Escape') {
      e.preventDefault()
      onCancel()
    }
  }

  return (
    <div className="client-summary-edit">
      <textarea
        ref={ref}
        className="client-summary-edit-input"
        rows={1}
        value={value}
        placeholder="Add a channel description…"
        onChange={(e) => setValue(e.target.value)}
        onKeyDown={handleKeyDown}
      />
      <div className="client-summary-edit-hint">
        escape to{' '}
        <button type="button" onClick={onCancel}>
          cancel
        </button>
        {' • '}enter to{' '}
        <button type="button" onClick={submit}>
          save
        </button>
      </div>
    </div>
  )
}

// Keeps the caret in the editor when one of its hint links is clicked.
const keepFocus = (e) => e.preventDefault()

// Single-line inline editor for a channel setting. Enter saves, Escape cancels,
// losing focus does nothing. `check` turns the text into { error },
// { unchanged } or { value }; `onSave(value)` resolves true once the server
// took it, and only then does the editor close. The text stays as typed
// whatever happens to the channel meanwhile. `prefix` sits on the input's line,
// `notes(text)` under it.
function LineEditor({
  initialText,
  label,
  check,
  onSave,
  onClose,
  className = '',
  inputClassName = '',
  inputMode,
  counter,
  prefix,
  notes
}) {
  const [text, setText] = useState(initialText)
  const [error, setError] = useState(null)
  const [saving, setSaving] = useState(false)
  const inputRef = useRef(null)
  const mountedRef = useRef(false)
  const errorId = useId()

  useLayoutEffect(() => {
    const el = inputRef.current
    el.focus({ preventScroll: true })
    el.select()
    el.scrollIntoView({ block: 'nearest' })
  }, [])

  useEffect(() => {
    mountedRef.current = true
    return () => {
      mountedRef.current = false
    }
  }, [])

  const submit = async () => {
    if (saving) return
    const result = check(text)
    if (result.error) {
      setError(result.error)
      inputRef.current?.focus()
      return
    }
    if (result.unchanged) {
      onClose()
      return
    }
    setSaving(true)
    const saved = await onSave(result.value)
    if (!mountedRef.current) return
    if (saved) {
      onClose()
      return
    }
    setSaving(false)
    inputRef.current?.focus()
  }

  const handleKeyDown = (e) => {
    if (e.nativeEvent.isComposing || e.keyCode === 229) return
    if (e.key === 'Enter') {
      e.preventDefault()
      submit()
    } else if (e.key === 'Escape') {
      // Claimed even while saving, so the app's Escape doesn't act underneath.
      e.preventDefault()
      if (!saving) onClose()
    }
  }

  const count = counter?.(text)
  const input = (
    <input
      ref={inputRef}
      type="text"
      inputMode={inputMode}
      className={`client-summary-edit-input ${inputClassName}${error ? ' invalid' : ''}${saving ? ' saving' : ''}`}
      value={text}
      readOnly={saving}
      aria-label={label}
      aria-invalid={error ? true : undefined}
      aria-describedby={error ? errorId : undefined}
      spellCheck={false}
      onChange={(e) => {
        setText(e.target.value)
        setError(null)
      }}
      onKeyDown={handleKeyDown}
    />
  )

  return (
    <div className={`client-summary-edit client-summary-line-edit ${className}`}>
      {prefix ? (
        <div className="client-summary-edit-line">
          {prefix}
          {input}
        </div>
      ) : (
        input
      )}
      {error && (
        <div className="client-summary-edit-error" id={errorId} role="alert">
          {error}
        </div>
      )}
      {notes?.(text)}
      <div className="client-summary-edit-hint">
        {count && (
          <span className={`client-summary-edit-counter${count.over ? ' over' : ''}`}>
            {count.text}
          </span>
        )}
        {saving ? (
          'Saving…'
        ) : (
          <>
            escape to{' '}
            <button type="button" onMouseDown={keepFocus} onClick={onClose}>
              cancel
            </button>
            {' • '}enter to{' '}
            <button type="button" onMouseDown={keepFocus} onClick={submit}>
              save
            </button>
          </>
        )}
      </div>
    </div>
  )
}

// Channel details shown in the main area when "Channel Details" is picked from a
// channel's right-click menu. Reuses the ClientSummary.css layout so the two
// summary views match. The description is editable (hover → pencil).
function ChannelSummary({
  channel,
  memberCount = 0,
  onSaveDescription,
  onSetIcon,
  roles,
  clients,
  canManagePermissions,
  onSetOverwrite,
  onDeleteOverwrite,
  canEdit,
  onRename,
  onSetUserLimit
}) {
  const limit = channel?.user_limit || 0
  const [editing, setEditing] = useState(false)
  // Renaming and the user limit need MANAGE_CHANNELS; losing it (or a DM)
  // closes their editors.
  const editable = !!canEdit && channel?.type !== 'dm'
  const [editingName, setEditingName] = useState(false)
  if (editingName && !editable) setEditingName(false)
  const [editingLimit, setEditingLimit] = useState(false)
  if (editingLimit && !editable) setEditingLimit(false)
  const nameEditBtnRef = useRef(null)
  const limitEditBtnRef = useRef(null)
  // The pencil to focus once its editor has closed and the pencil is back.
  const focusPencilRef = useRef(null)
  useEffect(() => {
    if (!focusPencilRef.current) return
    focusPencilRef.current.current?.focus({ preventScroll: true })
    focusPencilRef.current = null
  })
  const closeNameEditor = () => {
    focusPencilRef.current = nameEditBtnRef
    setEditingName(false)
  }
  const closeLimitEditor = () => {
    focusPencilRef.current = limitEditBtnRef
    setEditingLimit(false)
  }
  const nameLimit = getServerLimits()?.channel_name_chars
  // Full-size icon lightbox (clicking an existing icon, like a chat image).
  const [viewerOpen, setViewerOpen] = useState(false)
  // Right-click context menu on an existing icon: { x, y } or null when closed.
  const [iconMenu, setIconMenu] = useState(null)
  const iconMenuRef = useRef(null)
  const iconInputRef = useRef(null)
  const iconMenuStyle = useMenuPosition(iconMenuRef, iconMenu)
  const hasIcon = !!channel?.channel_icon
  // Banner colors sampled from the icon ({ average, vibrant } or null). Null
  // (no icon / unreadable image) renders the plain card with no banner.
  const bannerColors = useImageColors(hasIcon ? assetUrl(channel.channel_icon) : null)

  // Close the icon context menu on an outside click.
  useEffect(() => {
    if (!iconMenu) return
    const close = (e) => {
      if (iconMenuRef.current && !iconMenuRef.current.contains(e.target)) setIconMenu(null)
    }
    document.addEventListener('mousedown', close)
    return () => document.removeEventListener('mousedown', close)
  }, [iconMenu])

  // Same downscale/re-encode pipeline as client avatars (lib/avatarFile).
  const handleIconFile = (e) => {
    const file = e.target.files?.[0]
    e.target.value = ''
    if (!file || channel?.id == null) return
    fileToAvatarDataUrl(file, (dataUrl) => onSetIcon?.(channel.id, dataUrl))
  }

  // Icon present → view it full size; absent → pick a file to set one.
  const handleIconClick = () => {
    if (hasIcon) setViewerOpen(true)
    else iconInputRef.current?.click()
  }

  const handleIconContextMenu = (e) => {
    if (!hasIcon) return
    e.preventDefault()
    setIconMenu({ x: e.clientX, y: e.clientY })
  }

  const deleteIcon = () => {
    setIconMenu(null)
    // null clears the icon server-side.
    if (channel?.id != null) onSetIcon?.(channel.id, null)
  }

  const replaceIcon = () => {
    setIconMenu(null)
    iconInputRef.current?.click()
  }
  // Local copy so an edit shows immediately. Seeded from props; the view is keyed
  // on channel id in Main, so switching channels remounts and re-seeds.
  const [description, setDescription] = useState(channel?.description || '')

  const saveDescription = (text) => {
    setDescription(text)
    setEditing(false)
    if (channel?.id != null) onSaveDescription?.(channel.id, text)
  }

  return (
    <div className="client-summary">
      <div
        className={`client-summary-card${bannerColors ? ' channel-summary-banner' : ''}`}
        style={bannerGradient(bannerColors)}
      >
        <button
          type="button"
          className="client-summary-avatar channel-summary-avatar-btn"
          data-tooltip={hasIcon ? 'View channel icon (right-click for options)' : 'Set channel icon'}
          onClick={handleIconClick}
          onContextMenu={handleIconContextMenu}
        >
          {hasIcon ? (
            <img
              className="client-summary-avatar-img"
              src={assetUrl(channel.channel_icon)}
              alt=""
            />
          ) : (
            <IconVolume size={28} stroke={2} />
          )}
          <span className="channel-summary-avatar-overlay" aria-hidden="true">
            {hasIcon ? <IconZoomIn size={20} /> : <IconPhotoUp size={20} />}
          </span>
        </button>
        <input
          ref={iconInputRef}
          type="file"
          accept="image/*"
          style={{ display: 'none' }}
          onChange={handleIconFile}
        />
        <div className="client-summary-name-row">
          {editingName && editable ? (
            <LineEditor
              initialText={channel.name}
              label="Channel name"
              inputClassName="client-summary-name-input"
              check={(text) => checkChannelName(text, channel.name, nameLimit)}
              counter={(text) => channelNameCounter(text, nameLimit)}
              onSave={async (name) => (await onRename?.(channel.id, name)) === true}
              onClose={closeNameEditor}
            />
          ) : (
            <>
              <span className="client-summary-name">{channel?.name ?? 'Channel'}</span>
              {editable && (
                <button
                  ref={nameEditBtnRef}
                  type="button"
                  className="client-summary-edit-btn"
                  data-tooltip="Rename channel"
                  aria-label="Rename channel"
                  onClick={() => setEditingName(true)}
                >
                  <IconPencil size={16} />
                </button>
              )}
            </>
          )}
        </div>
      </div>

      <section className="client-summary-section">
        <div className="client-summary-heading-row">
          <h3 className="client-summary-heading">Description</h3>
          {!editing && (
            <button
              type="button"
              className="client-summary-edit-btn"
              aria-label="Edit description"
              onClick={() => setEditing(true)}
            >
              <IconPencil size={14} />
            </button>
          )}
        </div>
        {editing ? (
          <DescriptionEditor
            initialText={description}
            onSave={saveDescription}
            onCancel={() => setEditing(false)}
          />
        ) : description ? (
          <p className="client-summary-value">{renderInlineMarkdown(description)}</p>
        ) : (
          <p className="client-summary-placeholder">No description set.</p>
        )}
      </section>

      <section className="client-summary-section">
        <div className="client-summary-heading-row">
          <h3 className="client-summary-heading">Users</h3>
          {editable && !editingLimit && (
            <button
              ref={limitEditBtnRef}
              type="button"
              className="client-summary-edit-btn"
              data-tooltip="Edit user limit"
              aria-label="Edit user limit"
              onClick={() => setEditingLimit(true)}
            >
              <IconPencil size={14} />
            </button>
          )}
        </div>
        {editingLimit && editable ? (
          <LineEditor
            initialText={String(limit)}
            label="User limit"
            inputClassName="client-summary-limit-input"
            inputMode="numeric"
            prefix={<span className="client-summary-value">{memberCount} /</span>}
            check={(text) => checkUserLimit(text, channel.user_limit)}
            notes={(text) => {
              const note = userLimitNote(text, memberCount)
              return (
                <>
                  {note && <div className="client-summary-edit-note">{note}</div>}
                  <div className="client-summary-edit-help">0 means unlimited.</div>
                </>
              )
            }}
            onSave={async (value) => (await onSetUserLimit?.(channel.id, value)) === true}
            onClose={closeLimitEditor}
          />
        ) : (
          <p className="client-summary-value">
            {memberCount} / {limit === 0 ? '∞' : limit}
          </p>
        )}
      </section>

      {/* DMs are not impacted by server roles/overwrites*/}
      {channel?.type !== 'dm' && (
        <ChannelPermissions
          channel={channel}
          roles={roles}
          clients={clients}
          canManage={canManagePermissions}
          onSet={onSetOverwrite}
          onDelete={onDeleteOverwrite}
        />
      )}

      <AnimatePresence>
        {viewerOpen && hasIcon && (
          <ImageViewer
            src={assetUrl(channel.channel_icon)}
            name={`${channel?.name ?? 'Channel'} icon`}
            onClose={() => setViewerOpen(false)}
          />
        )}
      </AnimatePresence>

      {iconMenu && (
        <div className="channel-context-menu" ref={iconMenuRef} style={iconMenuStyle}>
          <button type="button" className="channel-context-item" onClick={replaceIcon}>
            <IconPhotoUp size={16} /> Replace Icon
          </button>
          <button type="button" className="channel-context-item danger" onClick={deleteIcon}>
            <IconTrash size={16} /> Remove Icon
          </button>
        </div>
      )}
    </div>
  )
}

export default ChannelSummary
