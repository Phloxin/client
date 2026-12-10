/* eslint-disable react/prop-types -- The renderer does not use runtime PropTypes. */
import { useEffect, useId, useLayoutEffect, useRef, useState } from 'react'
import { motion } from 'motion/react'
import { IconFileText, IconLock, IconWorld } from '@tabler/icons-react'
import { useAnimationCategory } from '../context/SettingsContext'
import { overlayPop, scrimFade, spring } from '../lib/motionPresets'
import {
  attachmentDescriptionError,
  attachmentNameError,
  formatBytes,
  getServerLimits,
  previewKind,
  splitFileName
} from '../lib/attachments'
import './AttachmentEditModal.css'

// Enough text to recognise the file without reading a large one into memory.
const TEXT_PREVIEW_BYTES = 64 * 1024
// The description's counter shows from this share of the limit.
const COUNTER_FROM = 0.8

const VISIBILITY = [
  {
    public: false,
    label: 'Private',
    Icon: IconLock,
    help: 'Only people in this channel can open it.'
  },
  {
    public: true,
    label: 'Public',
    Icon: IconWorld,
    help: 'Anyone with the link can open it, no account needed.'
  }
]

// What the file is, for the line under the preview.
function typeLabel(file) {
  if (file.type) return file.type
  const ext = splitFileName(file.name).ext.slice(1)
  return ext ? `${ext.toUpperCase()} file` : 'Unknown type'
}

// The start of a text file, read from the File itself. A character cut at the
// limit is left out rather than shown as a replacement glyph.
function TextPreview({ file }) {
  const [state, setState] = useState(null)
  useEffect(() => {
    let current = true
    const truncated = file.size > TEXT_PREVIEW_BYTES
    file
      .slice(0, TEXT_PREVIEW_BYTES)
      .arrayBuffer()
      .then((buffer) => {
        const text = new TextDecoder().decode(buffer, { stream: truncated })
        if (current) setState({ text, truncated })
      })
      .catch(() => current && setState({ text: null, truncated: false }))
    return () => {
      current = false
    }
  }, [file])

  if (!state) return <pre className="attachment-edit-text" aria-hidden="true" />
  if (state.text == null) {
    return <div className="attachment-edit-status">This file could not be read.</div>
  }
  return (
    <div className="attachment-edit-text-wrap">
      <pre className="attachment-edit-text" tabIndex={0} aria-label="File contents">
        {state.text || ' '}
      </pre>
      {state.truncated && <div className="attachment-edit-note">Showing the first 64 KB</div>}
    </div>
  )
}

function Preview({ attachment }) {
  const { file, kind, url } = attachment
  if (kind === 'image') return <img className="attachment-edit-image" src={url} alt="" />
  if (kind === 'video') return <video className="attachment-edit-video" src={url} controls />
  if (previewKind(file.name, file.type) != null) return <TextPreview file={file} />
  return (
    <div className="attachment-edit-file">
      <IconFileText size={44} stroke={1.25} />
      <span className="attachment-edit-file-type">{typeLabel(file)}</span>
      <span className="attachment-edit-file-size">{formatBytes(file.size)}</span>
    </div>
  )
}

// Name, description and visibility of one pending attachment. It edits a
// draft: Save hands it to onSave(id, { name, description, public }), and
// Cancel, Escape or a click on the backdrop drop it. Both close.
export default function AttachmentEditModal({ attachment, onSave, onClose }) {
  const anim = useAnimationCategory('overlays')
  const ids = useId()
  const dialogRef = useRef(null)
  const nameRef = useRef(null)
  const radiosRef = useRef([])
  // A backdrop click closes, but not one whose press began in the dialog (a
  // text selection dragged past its edge).
  const pressedScrimRef = useRef(false)
  const [draft, setDraft] = useState(() => ({
    name: attachment.name,
    description: attachment.description,
    public: attachment.public
  }))

  const nameError = attachmentNameError(draft.name)
  const descriptionError = attachmentDescriptionError(draft.description)
  const valid = !nameError && !descriptionError
  const maxDescription = getServerLimits().attachment_description_chars
  const descriptionLength = [...draft.description].length
  const visibility = VISIBILITY.find((v) => v.public === draft.public)

  // Ready to rename: the name without its extension is selected.
  useLayoutEffect(() => {
    const input = nameRef.current
    input.focus({ preventScroll: true })
    input.setSelectionRange(0, splitFileName(input.value).base.length)
  }, [])

  const save = () => {
    if (!valid) return
    onSave(attachment.id, {
      name: draft.name.trim(),
      description: draft.description,
      public: draft.public
    })
    onClose()
  }

  const submitOnEnter = (e) => {
    if (e.key !== 'Enter' || e.nativeEvent.isComposing) return
    e.preventDefault()
    save()
  }

  // Tab and Shift+Tab wrap around inside the dialog.
  const trapTab = (e) => {
    const focusable = [
      ...dialogRef.current.querySelectorAll(
        'input:not(:disabled), button:not(:disabled), video[controls], [tabindex]'
      )
    ].filter((el) => el.tabIndex >= 0)
    if (!focusable.length) return
    const first = focusable[0]
    const last = focusable[focusable.length - 1]
    const active = document.activeElement
    if (e.shiftKey && (active === first || active === dialogRef.current)) {
      e.preventDefault()
      last.focus()
    } else if (!e.shiftKey && (active === last || active === dialogRef.current)) {
      e.preventDefault()
      first.focus()
    }
  }

  const handleKeyDown = (e) => {
    if (e.key === 'Escape') {
      // Claimed, so the app's own Escape handling leaves the view underneath.
      e.preventDefault()
      onClose()
    } else if (e.key === 'Tab') {
      trapTab(e)
    }
  }

  const choose = (index) => {
    setDraft((d) => ({ ...d, public: VISIBILITY[index].public }))
    radiosRef.current[index]?.focus()
  }

  const radioKeys = (e, index) => {
    const step = { ArrowLeft: -1, ArrowUp: -1, ArrowRight: 1, ArrowDown: 1 }[e.key]
    if (!step) return
    e.preventDefault()
    choose((index + step + VISIBILITY.length) % VISIBILITY.length)
  }

  return (
    <motion.div
      className="chat-confirm-overlay"
      role="presentation"
      onPointerDown={(e) => {
        pressedScrimRef.current = e.target === e.currentTarget
      }}
      onClick={(e) => {
        if (e.target === e.currentTarget && pressedScrimRef.current) onClose()
      }}
      {...scrimFade(anim)}
    >
      <motion.div
        ref={dialogRef}
        className="chat-confirm-modal attachment-edit"
        role="dialog"
        aria-modal="true"
        aria-labelledby={`${ids}-title`}
        tabIndex={-1}
        onKeyDown={handleKeyDown}
        {...overlayPop(anim)}
      >
        <div className="attachment-edit-scroll">
          <h2 className="attachment-edit-title" id={`${ids}-title`}>
            Edit attachment
          </h2>
          <div className="attachment-edit-preview">
            <Preview attachment={attachment} />
          </div>
          <div className="attachment-edit-meta">
            {formatBytes(attachment.file.size)} · {typeLabel(attachment.file)}
          </div>

          <div className="attachment-edit-field">
            <label className="attachment-edit-label" htmlFor={`${ids}-name`}>
              Name
            </label>
            <input
              ref={nameRef}
              id={`${ids}-name`}
              className="attachment-edit-input"
              value={draft.name}
              spellCheck={false}
              aria-invalid={!!nameError}
              aria-describedby={nameError ? `${ids}-name-error` : undefined}
              onChange={(e) => setDraft((d) => ({ ...d, name: e.target.value }))}
              onKeyDown={submitOnEnter}
            />
            {nameError && (
              <div className="attachment-edit-error" id={`${ids}-name-error`} role="alert">
                {nameError}
              </div>
            )}
          </div>

          <div className="attachment-edit-field">
            <div className="attachment-edit-label-row">
              <label className="attachment-edit-label" htmlFor={`${ids}-description`}>
                Description
              </label>
              {descriptionLength >= maxDescription * COUNTER_FROM && (
                <span
                  className={`attachment-edit-counter${descriptionError ? ' over' : ''}`}
                  aria-hidden="true"
                >
                  {descriptionLength}/{maxDescription}
                </span>
              )}
            </div>
            <input
              id={`${ids}-description`}
              className="attachment-edit-input"
              value={draft.description}
              placeholder="Describe this file (alt text)"
              aria-invalid={!!descriptionError}
              aria-describedby={descriptionError ? `${ids}-description-error` : undefined}
              onChange={(e) => setDraft((d) => ({ ...d, description: e.target.value }))}
              onKeyDown={submitOnEnter}
            />
            {descriptionError && (
              <div className="attachment-edit-error" id={`${ids}-description-error`} role="alert">
                {descriptionError}
              </div>
            )}
          </div>

          <div className="attachment-edit-field">
            <span className="attachment-edit-label" id={`${ids}-visibility`}>
              Visibility
            </span>
            <div
              className="seg-tabs attachment-edit-visibility"
              role="radiogroup"
              aria-labelledby={`${ids}-visibility`}
            >
              {VISIBILITY.map((v, index) => {
                const checked = v.public === draft.public
                return (
                  <button
                    key={v.label}
                    ref={(el) => {
                      radiosRef.current[index] = el
                    }}
                    type="button"
                    role="radio"
                    aria-checked={checked}
                    tabIndex={checked ? 0 : -1}
                    className={`seg-tab${checked ? ' active' : ''}`}
                    onClick={() => choose(index)}
                    onKeyDown={(e) => radioKeys(e, index)}
                  >
                    {checked && (
                      <motion.span
                        layoutId={`${ids}-visibility-pill`}
                        className="seg-pill"
                        transition={anim ? spring : { duration: 0 }}
                        aria-hidden="true"
                      />
                    )}
                    <span className="seg-tab-label">
                      <v.Icon size={14} stroke={2} />
                      {v.label}
                    </span>
                  </button>
                )
              })}
            </div>
            <div className="attachment-edit-help">{visibility.help}</div>
          </div>
        </div>

        <div className="chat-confirm-footer">
          <button type="button" className="chat-confirm-btn secondary" onClick={onClose}>
            Cancel
          </button>
          <button
            type="button"
            className="chat-confirm-btn primary"
            disabled={!valid}
            onClick={save}
          >
            Save
          </button>
        </div>
      </motion.div>
    </motion.div>
  )
}
