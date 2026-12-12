/* eslint-disable react/prop-types -- The renderer does not use runtime PropTypes. */
import { useId, useLayoutEffect, useRef, useState } from 'react'
import { AnimatePresence, motion } from 'motion/react'
import { IconInfoCircle, IconMoodPlus, IconPlus, IconX } from '@tabler/icons-react'
import EmojiPopover from './EmojiPopover'
import { useAnimationCategory } from '../context/SettingsContext'
import { overlayPop, scrimFade, spring } from '../lib/motionPresets'
import { codePointLength } from '../lib/messageLength'
import { formatHourMinute } from '../lib/timeFormat'
import {
  durationChoices,
  emptyOption,
  newDraft,
  singleLine,
  validateDraft
} from '../lib/polls/draft'
import { closesAroundText } from '../lib/polls/time'
import './AttachmentEditModal.css'
import './PollCreateModal.css'

// One switch row of the settings box. `reason`, when set, is why the switch is
// off and fixed: it replaces the description and is read out with the switch.
function SettingRow({ id, label, help, reason, checked, onChange }) {
  const locked = !!reason
  return (
    <div className={`poll-create-setting${locked ? ' is-locked' : ''}`}>
      <div className="poll-create-setting-copy">
        <label htmlFor={id}>{label}</label>
        {locked ? (
          <span className="poll-create-setting-why" id={`${id}-why`}>
            <IconInfoCircle size={13} stroke={2} aria-hidden="true" />
            {reason}
          </span>
        ) : (
          <span className="poll-create-setting-help">{help}</span>
        )}
      </div>
      <label className="toggle-switch poll-create-switch">
        <input
          type="checkbox"
          id={id}
          checked={checked}
          disabled={locked}
          aria-describedby={locked ? `${id}-why` : undefined}
          onChange={(e) => onChange(e.target.checked)}
        />
        <span className="toggle-slider" />
      </label>
    </div>
  )
}

// Making a poll, or changing the one waiting in the composer (`initial`). It
// edits a draft: "Add poll" (or "Save") hands it to onSave(draft), and Cancel,
// Escape or a click on the backdrop drop it. Both close. Mistakes show once a
// field is left or a save is tried, and a save with mistakes only shows them.
// `limits` are the server's (lib/polls/draft pollLimits).
export default function PollCreateModal({ initial, limits, onSave, onClose }) {
  const anim = useAnimationCategory('overlays')
  const ids = useId()
  const dialogRef = useRef(null)
  const questionRef = useRef(null)
  const optionRefs = useRef(new Map())
  const durationRefs = useRef([])
  const pressedScrimRef = useRef(false)
  // The option row to focus once it has rendered (a new row, or the one that
  // took a removed row's place).
  const focusKeyRef = useRef(null)
  const [choices] = useState(() => durationChoices(limits))
  const [draft, setDraft] = useState(() => initial ?? newDraft(limits, choices))
  const [touched, setTouched] = useState(() => new Set())
  const [attempted, setAttempted] = useState(false)
  // The option whose emoji is being picked: { key, anchor } or null.
  const [picking, setPicking] = useState(null)
  // When the dialog opened, for the help line's "around 4:12 PM".
  const [openedAt] = useState(() => Date.now())

  const editing = !!initial
  const result = validateDraft(draft, limits)
  const shows = (field) => attempted || touched.has(field)
  const questionError = shows('question') ? result.question : null
  const optionError = (key) => (shows(key) ? (result.options.get(key) ?? null) : null)
  // The list's own error waits for a save, or until enough rows were left to judge it.
  const optionsTouched = draft.options.filter((o) => touched.has(o.key)).length
  const optionsError =
    attempted || optionsTouched >= Math.max(2, limits.minAnswers) ? result.optionsError : null
  const showingErrors = !!(
    questionError ||
    optionsError ||
    draft.options.some((o) => optionError(o.key))
  )
  const canAddRow = draft.options.length < limits.maxAnswers
  const canRemoveRow = draft.options.length > Math.max(2, limits.minAnswers)
  const questionLength = codePointLength(draft.question.trim())
  const duration = choices.find((c) => c.ms === draft.durationMs) ?? choices[0]

  useLayoutEffect(() => {
    const input = questionRef.current
    input.focus({ preventScroll: true })
    input.setSelectionRange(input.value.length, input.value.length)
  }, [])

  // A row asked to take the focus gets it once it is on screen.
  useLayoutEffect(() => {
    const key = focusKeyRef.current
    if (key == null) return
    focusKeyRef.current = null
    optionRefs.current.get(key)?.focus()
  })

  const touch = (field) => setTouched((prev) => (prev.has(field) ? prev : new Set(prev).add(field)))

  const setOption = (key, patch) =>
    setDraft((d) => ({
      ...d,
      options: d.options.map((o) => (o.key === key ? { ...o, ...patch } : o))
    }))

  const addRow = () => {
    if (!canAddRow) return
    const row = emptyOption()
    focusKeyRef.current = row.key
    setDraft((d) => ({ ...d, options: [...d.options, row] }))
  }

  const removeRow = (key) => {
    const index = draft.options.findIndex((o) => o.key === key)
    const neighbour = draft.options[index + 1] ?? draft.options[index - 1]
    focusKeyRef.current = neighbour?.key ?? null
    setDraft((d) => ({ ...d, options: d.options.filter((o) => o.key !== key) }))
  }

  const setSetting = (name, value) => setDraft((d) => ({ ...d, [name]: value }))

  const save = () => {
    if (!result.valid) {
      setAttempted(true)
      // The first thing to fix takes the focus.
      if (result.question) questionRef.current?.focus()
      else {
        const bad =
          draft.options.find((o) => result.options.has(o.key)) ??
          draft.options.find((o) => !o.text.trim())
        if (bad) optionRefs.current.get(bad.key)?.focus()
      }
      return
    }
    onSave(draft)
    onClose()
  }

  // Enter moves on rather than breaking a line: from the question to the first
  // option, from an option to the next, and from the last filled option to a
  // new row. Enter on an empty last row, or when no row can be added, saves.
  const questionKeys = (e) => {
    if (e.key !== 'Enter' || e.nativeEvent.isComposing) return
    e.preventDefault()
    optionRefs.current.get(draft.options[0]?.key)?.focus()
  }

  const optionKeys = (e, index) => {
    if (e.key !== 'Enter' || e.nativeEvent.isComposing) return
    e.preventDefault()
    const next = draft.options[index + 1]
    if (next) optionRefs.current.get(next.key)?.focus()
    else if (draft.options[index].text.trim() && canAddRow) addRow()
    else save()
  }

  // Tab and Shift+Tab wrap around inside the dialog.
  const trapTab = (e) => {
    const focusable = [
      ...dialogRef.current.querySelectorAll(
        'input:not(:disabled), textarea, button:not(:disabled), [tabindex]'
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

  // The durations are one radio group: arrows move the choice.
  const chooseDuration = (index) => {
    setSetting('durationMs', choices[index].ms)
    durationRefs.current[index]?.focus()
  }
  const durationKeys = (e, index) => {
    const step = { ArrowLeft: -1, ArrowUp: -1, ArrowRight: 1, ArrowDown: 1 }[e.key]
    if (!step) return
    e.preventDefault()
    chooseDuration((index + step + choices.length) % choices.length)
  }

  const pickingOption = picking && draft.options.find((o) => o.key === picking.key)
  const closePicker = () => {
    const key = picking?.key
    setPicking(null)
    // Back to the button the picker was opened from.
    if (key) dialogRef.current?.querySelector(`[data-emoji-for="${key}"]`)?.focus()
  }

  return (
    <motion.div
      className="chat-confirm-overlay"
      role="presentation"
      onPointerDown={(e) => {
        // A press on the backdrop while the emoji popover is open closes
        // only the popover (its own outside-press handling), not the dialog.
        pressedScrimRef.current = e.target === e.currentTarget && !picking
      }}
      onClick={(e) => {
        if (e.target === e.currentTarget && pressedScrimRef.current) onClose()
      }}
      {...scrimFade(anim)}
    >
      <motion.div
        ref={dialogRef}
        className="chat-confirm-modal attachment-edit poll-create"
        role="dialog"
        aria-modal="true"
        aria-labelledby={`${ids}-title`}
        tabIndex={-1}
        onKeyDown={handleKeyDown}
        {...overlayPop(anim)}
      >
        <div className="attachment-edit-scroll">
          <h2 className="attachment-edit-title" id={`${ids}-title`}>
            {editing ? 'Edit poll' : 'Create a poll'}
          </h2>

          <div className="attachment-edit-field poll-create-first">
            <div className="attachment-edit-label-row">
              <label className="attachment-edit-label" htmlFor={`${ids}-question`}>
                Question
              </label>
              <span
                className={`attachment-edit-counter${questionLength > limits.questionChars ? ' over' : ''}`}
                aria-hidden="true"
              >
                {questionLength}/{limits.questionChars}
              </span>
            </div>
            <textarea
              ref={questionRef}
              id={`${ids}-question`}
              className="attachment-edit-input poll-create-question"
              rows={2}
              value={draft.question}
              placeholder="Ask a question"
              aria-invalid={!!questionError}
              aria-describedby={questionError ? `${ids}-question-error` : undefined}
              onChange={(e) => setSetting('question', singleLine(e.target.value))}
              onBlur={() => touch('question')}
              onKeyDown={questionKeys}
            />
            {questionError && (
              <div className="attachment-edit-error" id={`${ids}-question-error`} role="alert">
                {questionError}
              </div>
            )}
          </div>

          <div className="attachment-edit-field">
            <div className="attachment-edit-label-row">
              <span className="attachment-edit-label" id={`${ids}-options`}>
                Options
              </span>
              <span className="attachment-edit-counter">
                {draft.options.length}/{limits.maxAnswers}
              </span>
            </div>
            <div
              className="poll-create-options"
              role="group"
              aria-labelledby={`${ids}-options`}
              aria-describedby={optionsError ? `${ids}-options-error` : undefined}
            >
              {draft.options.map((option, index) => {
                const error = optionError(option.key)
                const n = index + 1
                return (
                  <div key={option.key} className="poll-create-option">
                    <div className="poll-create-option-row">
                      <div className={`poll-create-option-box${error ? ' invalid' : ''}`}>
                        <button
                          type="button"
                          className="poll-create-emoji"
                          data-emoji-for={option.key}
                          aria-label={
                            option.emoji
                              ? `Change the emoji for option ${n}`
                              : `Add an emoji to option ${n}`
                          }
                          aria-haspopup="dialog"
                          aria-expanded={picking?.key === option.key}
                          onMouseDown={(e) => {
                            // Its own press would close the open picker and reopen it.
                            if (picking?.key === option.key) e.stopPropagation()
                          }}
                          onClick={(e) => {
                            if (picking?.key === option.key) return closePicker()
                            setPicking({
                              key: option.key,
                              anchor: e.currentTarget.getBoundingClientRect()
                            })
                          }}
                        >
                          {option.emoji ? (
                            <span className="poll-create-emoji-glyph">{option.emoji}</span>
                          ) : (
                            <IconMoodPlus size={16} stroke={2} aria-hidden="true" />
                          )}
                        </button>
                        <input
                          ref={(el) => {
                            if (el) optionRefs.current.set(option.key, el)
                            else optionRefs.current.delete(option.key)
                          }}
                          className="poll-create-option-input"
                          aria-label={`Option ${n}`}
                          placeholder={`Option ${n}`}
                          value={option.text}
                          aria-invalid={!!error}
                          aria-describedby={error ? `${ids}-${option.key}-error` : undefined}
                          onChange={(e) =>
                            setOption(option.key, { text: singleLine(e.target.value) })
                          }
                          onBlur={() => touch(option.key)}
                          onKeyDown={(e) => optionKeys(e, index)}
                        />
                      </div>
                      {canRemoveRow ? (
                        <button
                          type="button"
                          className="poll-create-remove"
                          aria-label={`Remove option ${n}`}
                          data-tooltip="Remove option"
                          onClick={() => removeRow(option.key)}
                        >
                          <IconX size={16} stroke={2} aria-hidden="true" />
                        </button>
                      ) : (
                        <span className="poll-create-remove-spacer" aria-hidden="true" />
                      )}
                    </div>
                    {error && (
                      <div
                        className="attachment-edit-error"
                        id={`${ids}-${option.key}-error`}
                        role="alert"
                      >
                        {error}
                      </div>
                    )}
                  </div>
                )
              })}
              {canAddRow && (
                <div className="poll-create-option-row">
                  <button type="button" className="poll-create-add" onClick={addRow}>
                    <IconPlus size={16} stroke={2} aria-hidden="true" />
                    Add an option
                  </button>
                  <span className="poll-create-remove-spacer" aria-hidden="true" />
                </div>
              )}
            </div>
            {optionsError && (
              <div className="attachment-edit-error" id={`${ids}-options-error`} role="alert">
                {optionsError}
              </div>
            )}
          </div>

          <div className="attachment-edit-field">
            <span className="attachment-edit-label" id={`${ids}-duration`}>
              Duration
            </span>
            <div
              className="seg-tabs poll-create-durations"
              role="radiogroup"
              aria-labelledby={`${ids}-duration`}
            >
              {choices.map((choice, index) => {
                const checked = choice.ms === duration.ms
                return (
                  <button
                    key={choice.ms}
                    ref={(el) => {
                      durationRefs.current[index] = el
                    }}
                    type="button"
                    role="radio"
                    aria-checked={checked}
                    aria-label={choice.full}
                    tabIndex={checked ? 0 : -1}
                    className={`seg-tab${checked ? ' active' : ''}`}
                    onClick={() => chooseDuration(index)}
                    onKeyDown={(e) => durationKeys(e, index)}
                  >
                    {checked && (
                      <motion.span
                        layoutId={`${ids}-duration-pill`}
                        className="seg-pill"
                        transition={anim ? spring : { duration: 0 }}
                        aria-hidden="true"
                      />
                    )}
                    <span className="seg-tab-label">{choice.label}</span>
                  </button>
                )
              })}
            </div>
            <div className="attachment-edit-help">
              {closesAroundText(duration.ms, openedAt, formatHourMinute)}
            </div>
          </div>

          <div className="attachment-edit-field">
            <span className="attachment-edit-label">Settings</span>
            <div className="poll-create-settings">
              <SettingRow
                id={`${ids}-multi`}
                label="Allow multiple options"
                help="People can pick more than one option."
                checked={draft.allowMulti}
                onChange={(on) => setSetting('allowMulti', on)}
              />
              <div className="poll-create-divider" aria-hidden="true" />
              <SettingRow
                id={`${ids}-add`}
                label="Let people add options"
                help="Anyone can add an option while the poll is open. Shows who added it."
                reason={
                  draft.anonymous ? 'Turn off “Anonymous votes” to let people add options.' : null
                }
                checked={draft.allowCustom && !draft.anonymous}
                onChange={(on) => setSetting('allowCustom', on)}
              />
              <div className="poll-create-divider" aria-hidden="true" />
              <SettingRow
                id={`${ids}-anon`}
                label="Anonymous votes"
                help="Nobody sees who voted for what. Totals stay visible."
                reason={
                  draft.allowCustom ? 'Turn off “Let people add options” to hide who voted.' : null
                }
                checked={draft.anonymous && !draft.allowCustom}
                onChange={(on) => setSetting('anonymous', on)}
              />
            </div>
          </div>
        </div>

        <div className="chat-confirm-footer">
          <button type="button" className="chat-confirm-btn secondary" onClick={onClose}>
            Cancel
          </button>
          <button
            type="button"
            className={`chat-confirm-btn primary${showingErrors && !result.valid ? ' is-blocked' : ''}`}
            aria-disabled={showingErrors && !result.valid ? true : undefined}
            onClick={save}
          >
            {editing ? 'Save' : 'Add poll'}
          </button>
        </div>

        <AnimatePresence>
          {pickingOption && (
            <EmojiPopover
              key={picking.key}
              anchor={picking.anchor}
              onSelect={(emoji) => {
                setOption(picking.key, { emoji })
                closePicker()
              }}
              onClear={
                pickingOption.emoji
                  ? () => {
                      setOption(picking.key, { emoji: null })
                      closePicker()
                    }
                  : undefined
              }
              onClose={closePicker}
            />
          )}
        </AnimatePresence>
      </motion.div>
    </motion.div>
  )
}
