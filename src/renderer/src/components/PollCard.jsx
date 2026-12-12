/* eslint-disable react/prop-types -- The renderer does not use runtime PropTypes. */
import { useCallback, useEffect, useId, useMemo, useRef, useState } from 'react'
import { createPortal } from 'react-dom'
import { AnimatePresence, motion } from 'motion/react'
import {
  IconAlignLeft2,
  IconCheck,
  IconCircleCheck,
  IconClock,
  IconCornerDownLeft,
  IconHourglassLow,
  IconMoodPlus,
  IconPlus,
  IconScale,
  IconSpy,
  IconTrash
} from '@tabler/icons-react'
import EmojiPopover from './EmojiPopover'
import { useMenuDismiss } from './useMenuDismiss'
import { useAnimationCategory } from '../context/SettingsContext'
import { getServerLimits } from '../lib/attachments'
import { useMenuPosition } from '../lib/menuPosition'
import { codePointLength } from '../lib/messageLength'
import { menuPop } from '../lib/motionPresets'
import { serverNow } from '../lib/serverClock'
import { formatHourMinute } from '../lib/timeFormat'
import { useNowBy } from '../lib/useNow'
import { addOptionErrorText, newOptionError, pollLimits, singleLine } from '../lib/polls/draft'
import { canAddOption, canManagePoll, myVotes, pollPercent, pollWinners } from '../lib/polls/model'
import { nextTickDelay, timeLeftLabel } from '../lib/polls/time'
import { addedByText, pollFooter, pollHint, resultsLabel, votesText } from '../lib/polls/text'
import { usePollClosed } from '../lib/polls/usePollClosed'
import './PollCard.css'

// Voter avatars on an option's results button. A narrow card shows fewer (CSS).
const AVATARS_MAX = 5
// Voters fetched per page in the voters popover.
const VOTERS_PAGE = 50
const POPOVER_WIDTH = 240

const wallClock = () => Date.now()

// The time-left pill, its own component so its ticks redraw only it. It
// redraws when its text changes: each second in the last minute, each minute
// below a day, each hour above.
function TimeLeftPill({ expiresAt }) {
  const delayFor = useCallback((now) => nextTickDelay(expiresAt - now), [expiresAt])
  const now = useNowBy(serverNow, delayFor)
  const { text, endsSoon } = timeLeftLabel(expiresAt - now)
  const Icon = endsSoon ? IconHourglassLow : IconClock
  return (
    <span className={`poll-pill poll-status${endsSoon ? ' ends-soon' : ''}`}>
      <Icon size={12} stroke={2} aria-hidden="true" />
      {text}
    </span>
  )
}

// The marker before an option: a ring to pick one, a square to pick several,
// filled when it is ours. A closed poll keeps our own mark and blanks the rest.
function Marker({ multi, mine, closed }) {
  if (closed && !mine) return <span className="poll-marker blank" aria-hidden="true" />
  if (multi) {
    return (
      <span className={`poll-marker check${mine ? ' on' : ''}`} aria-hidden="true">
        {mine && <IconCheck size={12} stroke={3} />}
      </span>
    )
  }
  return <span className={`poll-marker radio${mine ? ' on' : ''}`} aria-hidden="true" />
}

// Overlapping voter avatars. Each but the last has a cut where the next one
// overlaps it (a mask, CSS), so the gap shows whatever is behind: the fill or
// the bare well, with no colour to keep in step with them.
function AvatarStack({ ids, lookup }) {
  if (!ids.length) return null
  return (
    <span className="poll-avatars" aria-hidden="true">
      {ids.slice(0, AVATARS_MAX).map((id) => {
        const person = lookup(id)
        return (
          <span key={id} className="poll-avatar">
            {person.avatar ? <img src={person.avatar} alt="" /> : person.initial}
          </span>
        )
      })}
    </span>
  )
}

// Who voted for one option, a page at a time as the list is scrolled. Fixed
// in a body portal under (or above) its results button, closed by a press
// outside, Escape, or the chat scrolling under it.
function VotersPopover({ answer, anchor, lookup, selfId, loadPage, onClose }) {
  const anim = useAnimationCategory('overlays')
  const ref = useRef(null)
  const listRef = useRef(null)
  const [state, setState] = useState({ ids: [], loading: true, error: false, done: false })
  const requestRef = useRef(0)
  useMenuDismiss(ref, onClose)

  // Its right edge under the button's, below it or flipped above.
  // useMenuPosition measures the popover once per position object, so a new
  // one is made whenever its content changes height ("Loading…" giving way to
  // the list, another page, an error): placed at its loading height only, the
  // list could run past the window's bottom or grow over its button.
  const { loading, error } = state
  const shown = state.ids.length
  const pos = useMemo(
    () => ({
      x: Math.max(8, anchor.right - POPOVER_WIDTH),
      y: anchor.bottom + 6,
      flipY: anchor.top - 6
    }),
    // eslint-disable-next-line react-hooks/exhaustive-deps -- A change of content asks for a new measure.
    [anchor, loading, error, shown]
  )
  const style = useMenuPosition(ref, pos)

  const load = useCallback(
    (after) => {
      const request = ++requestRef.current
      setState((s) => ({ ...s, loading: true, error: false }))
      loadPage(after)
        .then((ids) => {
          if (request !== requestRef.current) return
          setState((s) => {
            const known = new Set(s.ids)
            const all = [...s.ids, ...ids.filter((id) => !known.has(id))]
            return {
              ids: all,
              loading: false,
              error: false,
              done: ids.length < VOTERS_PAGE || all.length >= answer.count
            }
          })
        })
        .catch(() => {
          if (request === requestRef.current)
            setState((s) => ({ ...s, loading: false, error: true }))
        })
    },
    [loadPage, answer.count]
  )

  // The first page, once.
  const loadedRef = useRef(false)
  useEffect(() => {
    if (loadedRef.current) return
    loadedRef.current = true
    load(null)
  }, [load])

  // Focus comes here so a screen reader lands in the list; it goes back to
  // the results button when the popover closes (PollCardBody).
  useEffect(() => {
    ref.current?.focus({ preventScroll: true })
  }, [])

  // The chat scrolling would leave the popover pointing at nothing.
  useEffect(() => {
    const onScroll = (e) => {
      if (!ref.current?.contains(e.target)) onClose()
    }
    document.addEventListener('scroll', onScroll, true)
    return () => document.removeEventListener('scroll', onScroll, true)
  }, [onClose])

  const more = () => {
    const el = listRef.current
    if (!el || state.loading || state.done || state.error) return
    if (el.scrollHeight - el.scrollTop - el.clientHeight < 40) load(state.ids.at(-1) ?? null)
  }

  return createPortal(
    <motion.div
      ref={ref}
      className="poll-voters"
      role="dialog"
      aria-label={`Who voted for ${answer.text}`}
      tabIndex={-1}
      style={style}
      onKeyDown={(e) => {
        if (e.key !== 'Escape') return
        // Kept from the app's own Escape handling, which would act on the view.
        e.preventDefault()
        e.stopPropagation()
        onClose(true)
      }}
      {...menuPop(anim)}
    >
      <div className="poll-voters-header">
        <span className="poll-voters-title">
          {answer.emoji ? `${answer.emoji} ${answer.text}` : answer.text}
        </span>
        <span className="poll-voters-count">{votesText(answer.count)}</span>
      </div>
      <div className="poll-voters-list" ref={listRef} onScroll={more}>
        {state.ids.map((id) => {
          const person = lookup(id)
          const self = selfId != null && String(id) === String(selfId)
          return (
            <div key={id} className="poll-voter">
              <span className="poll-voter-avatar" aria-hidden="true">
                {person.avatar ? <img src={person.avatar} alt="" /> : person.initial}
              </span>
              <span className="poll-voter-name">{self ? `${person.name} (you)` : person.name}</span>
            </div>
          )
        })}
        {state.loading && <div className="poll-voters-note">Loading…</div>}
        {state.error && (
          <div className="poll-voters-note">
            Couldn&apos;t load who voted.
            <button
              type="button"
              className="poll-voters-retry"
              onClick={() => load(state.ids.at(-1) ?? null)}
            >
              Try again
            </button>
          </div>
        )}
        {!state.loading && !state.error && !state.ids.length && (
          <div className="poll-voters-note">Nobody has voted for this yet.</div>
        )}
      </div>
    </motion.div>,
    document.body
  )
}

// The row that adds an option: a dashed button, then an inline field. Enter
// adds it (the server votes for it too), Escape or leaving it empty cancels.
function AddOption({ poll, limits, multi, onAdd }) {
  const ids = useId()
  const [open, setOpen] = useState(false)
  const [text, setText] = useState('')
  const [emoji, setEmoji] = useState(null)
  const [error, setError] = useState(null)
  const [sending, setSending] = useState(false)
  const [picking, setPicking] = useState(null)
  const inputRef = useRef(null)
  const openRef = useRef(null)
  const emojiRef = useRef(null)
  const rowRef = useRef(null)

  useEffect(() => {
    if (open) inputRef.current?.focus()
  }, [open])

  // `refocus`: the dashed button comes back in the field's place with the
  // focus, after Escape. Left by a click or Tab, the focus stays where that
  // put it.
  const cancel = (refocus) => {
    setOpen(false)
    setText('')
    setEmoji(null)
    setError(null)
    setPicking(null)
    if (refocus) requestAnimationFrame(() => openRef.current?.focus())
  }

  const submit = () => {
    if (sending) return
    const problem = newOptionError(text, poll.answers, limits)
    if (problem) return setError(problem)
    if (!text.trim()) return
    setSending(true)
    onAdd(text.trim(), emoji)
      .then(() => {
        setSending(false)
        setOpen(false)
        setText('')
        setEmoji(null)
        setError(null)
        // Ready for another, if the poll still takes one.
        requestAnimationFrame(() => openRef.current?.focus())
      })
      .catch((err) => {
        setSending(false)
        setError(addOptionErrorText(err?.code))
        inputRef.current?.focus()
      })
  }

  if (!open) {
    return (
      <button ref={openRef} type="button" className="poll-add-open" onClick={() => setOpen(true)}>
        <IconPlus size={16} stroke={2} aria-hidden="true" />
        Add an option
      </button>
    )
  }

  const length = codePointLength(text.trim())
  return (
    <div className="poll-add">
      <div
        ref={rowRef}
        className={`poll-add-row${error ? ' invalid' : ''}`}
        aria-busy={sending || undefined}
        onBlur={(e) => {
          // Left empty: the row folds back into its button.
          if (!rowRef.current?.contains(e.relatedTarget) && !text.trim() && !emoji && !picking) {
            cancel(false)
          }
        }}
      >
        <Marker multi={multi} mine={false} closed={false} />
        <button
          ref={emojiRef}
          type="button"
          className="poll-add-emoji"
          aria-label={
            emoji ? 'Change the emoji for the new option' : 'Add an emoji to the new option'
          }
          aria-haspopup="dialog"
          aria-expanded={!!picking}
          onMouseDown={(e) => {
            if (picking) e.stopPropagation()
          }}
          onClick={(e) => {
            if (picking) return setPicking(null)
            setPicking(e.currentTarget.getBoundingClientRect())
          }}
        >
          {emoji ? (
            <span className="poll-add-emoji-glyph">{emoji}</span>
          ) : (
            <IconMoodPlus size={16} stroke={2} aria-hidden="true" />
          )}
        </button>
        <input
          ref={inputRef}
          className="poll-add-input"
          aria-label="New option"
          aria-describedby={`${ids}-help`}
          aria-invalid={!!error}
          placeholder="Add an option"
          value={text}
          readOnly={sending}
          onChange={(e) => {
            setText(singleLine(e.target.value))
            setError(null)
          }}
          onKeyDown={(e) => {
            if (e.nativeEvent.isComposing) return
            if (e.key === 'Enter') {
              e.preventDefault()
              submit()
            } else if (e.key === 'Escape') {
              e.preventDefault()
              e.stopPropagation()
              cancel(true)
            }
          }}
        />
        <span
          className={`poll-add-counter${length > limits.answerChars ? ' over' : ''}`}
          aria-hidden="true"
        >
          {length}/{limits.answerChars}
        </span>
        <span className="poll-add-key" aria-hidden="true">
          <IconCornerDownLeft size={12} stroke={2} />
          Enter
        </span>
      </div>
      <div
        id={`${ids}-help`}
        className={`poll-add-help${error ? ' error' : ''}`}
        role={error ? 'alert' : undefined}
      >
        {error ?? 'Enter adds it and votes for it. Esc cancels.'}
      </div>
      <AnimatePresence>
        {picking && (
          <EmojiPopover
            anchor={picking}
            onSelect={(value) => {
              setEmoji(value)
              setPicking(null)
              inputRef.current?.focus()
            }}
            onClear={
              emoji
                ? () => {
                    setEmoji(null)
                    setPicking(null)
                    inputRef.current?.focus()
                  }
                : undefined
            }
            onClose={() => {
              setPicking(null)
              emojiRef.current?.focus()
            }}
          />
        )}
      </AnimatePresence>
    </div>
  )
}

function PollCardBody({ entry, selfId, canModerate, disabled, lookup, onPoll, onConfirm, anim }) {
  const { poll } = entry
  const closed = usePollClosed(poll)
  const limits = pollLimits(getServerLimits())
  const manage = canManagePoll(entry, selfId, canModerate)
  const mine = myVotes(poll)
  // Our expected votes while a vote is on its way, shown on the markers only:
  // counts wait for the server, and this goes whatever the answer.
  const [pending, setPending] = useState(null)
  const [voters, setVoters] = useState(null)
  const resultButtons = useRef(new Map())
  const shownMine = pending ?? mine
  const winners = pollWinners(poll, closed)
  const winnerIds = new Set(winners.map((w) => w.id))
  const tie = winners.length > 1
  const WinnerIcon = tie ? IconScale : IconCircleCheck
  const busy = pending != null
  const canVote = !closed && !disabled
  const multi = poll.allowMulti

  const vote = (answer) => {
    if (!canVote || busy) return
    const had = shownMine.has(answer.id)
    const next = multi ? new Set(shownMine) : new Set()
    if (had) next.delete(answer.id)
    else next.add(answer.id)
    setPending(next)
    onPoll(entry.id, had ? 'unvote' : 'vote', { answerId: answer.id })
      // A refusal is explained where it is handled; the markers just go back.
      .catch(() => {})
      .finally(() => setPending(null))
  }

  const addOption = (text, emoji) => onPoll(entry.id, 'add', { text, emoji })

  const votersFor = voters?.answerId
  const loadVoters = useCallback(
    (after) => onPoll(entry.id, 'voters', { answerId: votersFor, after, limit: VOTERS_PAGE }),
    [onPoll, entry.id, votersFor]
  )
  // Escape and the button's own toggle give the focus back to the button; a
  // press elsewhere leaves it where the press put it.
  const closeVoters = (returnFocus) => {
    setVoters(null)
    if (returnFocus === true && votersFor != null) {
      resultButtons.current.get(votersFor)?.focus({ preventScroll: true })
    }
  }
  const votersAnswer = voters && poll.answers.find((a) => a.id === voters.answerId)

  const footer = pollFooter(poll, { closed, formatTime: formatHourMinute, localNow: wallClock() })
  const addable = canAddOption(poll, closed, limits?.maxAnswers ?? 0) && !disabled

  return (
    <div
      className={`poll-card${closed ? ' is-closed' : ''}${anim ? ' animated' : ''}`}
      role="group"
      aria-label={`Poll: ${poll.question}`}
    >
      <div className="poll-card-header">
        <span className="poll-card-kind">
          <IconAlignLeft2 size={14} stroke={2} aria-hidden="true" />
          Poll
        </span>
        {poll.anonymous && (
          <span className="poll-pill">
            <IconSpy size={12} stroke={2} aria-hidden="true" />
            Anonymous
          </span>
        )}
        <span className="poll-card-spacer" />
        {closed ? (
          <span className="poll-pill poll-status">Final results</span>
        ) : (
          <TimeLeftPill expiresAt={poll.expiresAt} />
        )}
      </div>

      <div className="poll-card-heading">
        <p className="poll-card-question">{poll.question}</p>
        <div className="poll-card-hint">
          {!closed && (
            <span className={`poll-hint-marker${multi ? ' check' : ''}`} aria-hidden="true" />
          )}
          {closed && winners.length > 0 && (
            <WinnerIcon size={16} stroke={2} className="poll-winner-check" aria-hidden="true" />
          )}
          <span>{pollHint(poll, { closed, winners })}</span>
        </div>
      </div>

      <div
        className="poll-card-options"
        role="group"
        aria-label="Options"
        aria-busy={busy || undefined}
      >
        {poll.answers.map((answer) => {
          const isMine = shownMine.has(answer.id)
          const winner = winnerIds.has(answer.id)
          const percent = pollPercent(answer.count, poll.totalVoters)
          const listable = !poll.anonymous && answer.count > 0
          const removable = manage && answer.isCustom && !closed && !disabled
          const votersOpen = voters?.answerId === answer.id
          const tooltip =
            canVote && isMine
              ? multi
                ? 'Click to remove this vote'
                : 'Click again to take back your vote'
              : undefined
          return (
            <div
              key={answer.id}
              className={`poll-option${isMine ? ' mine' : ''}${winner ? ' winner' : ''}${canVote ? ' can-vote' : ''}${answer.count ? '' : ' zero'}`}
              data-answer-id={answer.id}
            >
              <span
                className={`poll-option-fill${percent >= 100 ? ' full' : ''}`}
                style={{ width: `${percent}%` }}
                aria-hidden="true"
              />
              <button
                type="button"
                className="poll-option-vote"
                aria-pressed={isMine}
                disabled={!canVote}
                aria-disabled={canVote && busy ? true : undefined}
                data-tooltip={tooltip}
                onClick={() => vote(answer)}
              >
                <Marker multi={multi} mine={isMine} closed={closed} />
                <span className="poll-option-label">
                  {answer.emoji && (
                    <span className="poll-option-emoji" aria-hidden="true">
                      {answer.emoji}
                    </span>
                  )}
                  <span className="poll-option-text">
                    {answer.text}
                    {answer.isCustom && (
                      <span className="poll-option-added">
                        {addedByText(
                          answer.createdBy == null ? null : lookup(answer.createdBy).name
                        )}
                      </span>
                    )}
                  </span>
                </span>
              </button>
              {removable && (
                <button
                  type="button"
                  className="poll-option-remove"
                  aria-label={`Remove option ${answer.text}`}
                  data-tooltip="Remove option"
                  onClick={() =>
                    onConfirm({
                      kind: 'removeOption',
                      messageId: entry.id,
                      answerId: answer.id,
                      text: answer.text,
                      count: answer.count
                    })
                  }
                >
                  <IconTrash size={15} stroke={2} aria-hidden="true" />
                </button>
              )}
              {listable ? (
                <button
                  type="button"
                  ref={(el) => {
                    if (el) resultButtons.current.set(answer.id, el)
                    else resultButtons.current.delete(answer.id)
                  }}
                  className={`poll-option-results${votersOpen ? ' open' : ''}`}
                  aria-label={resultsLabel(answer, percent, { winner, tie })}
                  aria-haspopup="dialog"
                  aria-expanded={votersOpen}
                  onMouseDown={(e) => {
                    // Its own press would close the open list and reopen it.
                    if (votersOpen) e.stopPropagation()
                  }}
                  onClick={(e) => {
                    if (votersOpen) return closeVoters(true)
                    setVoters({
                      answerId: answer.id,
                      anchor: e.currentTarget.getBoundingClientRect()
                    })
                  }}
                >
                  <AvatarStack ids={answer.voterPreviewIds} lookup={lookup} />
                  <span className="poll-option-count" aria-hidden="true">
                    {answer.count}
                  </span>
                  {winner && (
                    <IconCircleCheck
                      size={17}
                      stroke={2}
                      className="poll-winner-check"
                      aria-hidden="true"
                    />
                  )}
                  <span className="poll-option-percent" aria-hidden="true">
                    {percent}%
                  </span>
                </button>
              ) : (
                <span
                  className="poll-option-results static"
                  role="img"
                  aria-label={resultsLabel(answer, percent, { winner, tie, canList: false })}
                >
                  <span className="poll-option-count" aria-hidden="true">
                    {answer.count}
                  </span>
                  {winner && (
                    <IconCircleCheck
                      size={17}
                      stroke={2}
                      className="poll-winner-check"
                      aria-hidden="true"
                    />
                  )}
                  <span className="poll-option-percent" aria-hidden="true">
                    {percent}%
                  </span>
                </span>
              )}
            </div>
          )
        })}
        {addable && <AddOption poll={poll} limits={limits} multi={multi} onAdd={addOption} />}
      </div>

      <div className="poll-card-footer">{footer}</div>

      <AnimatePresence>
        {votersAnswer && (
          <VotersPopover
            key={votersAnswer.id}
            answer={votersAnswer}
            anchor={voters.anchor}
            lookup={lookup}
            selfId={selfId}
            loadPage={loadVoters}
            onClose={closeVoters}
          />
        )}
      </AnimatePresence>
    </div>
  )
}

// A poll message in chat. One whose poll did not come with it (a delete racing
// the read) shows a quiet placeholder instead.
export default function PollCard(props) {
  if (!props.entry?.poll) {
    return (
      <div className="poll-card-missing">
        <IconAlignLeft2 size={14} stroke={2} aria-hidden="true" />
        Poll
      </div>
    )
  }
  return <PollCardBody {...props} />
}
