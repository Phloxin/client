/* eslint-disable react/prop-types -- The renderer does not use runtime PropTypes. */
import { AnimatePresence, motion } from 'motion/react'
import {
  IconAlignLeft2,
  IconCheckbox,
  IconPencil,
  IconPlus,
  IconSpy,
  IconX
} from '@tabler/icons-react'
import { useAnimationCategory } from '../context/SettingsContext'
import { collapseSection } from '../lib/motionPresets'
import { filledOptions } from '../lib/polls/draft'
import { pendingPollSummary } from '../lib/polls/text'
import './ComposerPoll.css'

// The poll waiting to go with the next message, inside the message box above
// the text, where pending files sit. Edit reopens the dialog; Remove drops it.
// While `sending`, both wait for the send to finish.
export default function ComposerPoll({ draft, durationLabel, sending, onEdit, onRemove }) {
  const anim = useAnimationCategory('overlays')

  return (
    // initial={false}: a poll still waiting when the composer mounts again (a
    // tab switch remounts it) is shown at once, without sliding in.
    <AnimatePresence initial={false}>
      {draft && (
        <motion.div key="poll" className="composer-poll" {...collapseSection(anim)}>
          <div className="composer-poll-inner">
            <div
              className={`composer-poll-card${sending ? ' is-sending' : ''}`}
              role="group"
              aria-label="Poll to send with this message"
              aria-busy={sending || undefined}
            >
              <span className="composer-poll-tile" aria-hidden="true">
                <IconAlignLeft2 size={22} stroke={1.8} />
              </span>
              <div className="composer-poll-text">
                <span className="composer-poll-question" data-tooltip={draft.question.trim()}>
                  {draft.question.trim()}
                </span>
                <span className="composer-poll-meta">
                  <span>
                    {sending
                      ? 'Sending…'
                      : pendingPollSummary(filledOptions(draft).length, durationLabel)}
                  </span>
                  {draft.allowMulti && (
                    <span className="composer-poll-pill">
                      <IconCheckbox size={12} stroke={2} aria-hidden="true" />
                      Multiple options
                    </span>
                  )}
                  {draft.allowCustom && !draft.anonymous && (
                    <span className="composer-poll-pill">
                      <IconPlus size={12} stroke={2} aria-hidden="true" />
                      People can add options
                    </span>
                  )}
                  {draft.anonymous && (
                    <span className="composer-poll-pill">
                      <IconSpy size={12} stroke={2} aria-hidden="true" />
                      Anonymous
                    </span>
                  )}
                </span>
              </div>
              <div className="composer-poll-actions">
                <button
                  type="button"
                  className="composer-poll-action"
                  aria-label="Edit poll"
                  data-tooltip="Edit poll"
                  disabled={sending}
                  onClick={onEdit}
                >
                  <IconPencil size={16} stroke={2} aria-hidden="true" />
                </button>
                <button
                  type="button"
                  className="composer-poll-action"
                  aria-label="Remove poll"
                  data-tooltip="Remove poll"
                  disabled={sending}
                  onClick={onRemove}
                >
                  <IconX size={16} stroke={2} aria-hidden="true" />
                </button>
              </div>
            </div>
          </div>
        </motion.div>
      )}
    </AnimatePresence>
  )
}
