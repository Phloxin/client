// The create dialog's poll before it is sent: its limits, its checks and its
// wire form. Pure. The server checks all of this again; checking here keeps
// the dialog open on a mistake instead of losing the poll to a refused send.

import { codePointLength } from '../messageLength.js'

const HOUR = 60 * 60 * 1000
const DAY = 24 * HOUR

const LIMIT_KEYS = {
  questionChars: 'poll_question_chars',
  answerChars: 'poll_answer_chars',
  minAnswers: 'poll_min_answers',
  maxAnswers: 'poll_max_answers',
  minDurationMs: 'poll_min_duration_ms',
  maxDurationMs: 'poll_max_duration_ms'
}

// The poll limits from GET /server's `limits`, or null for a server without
// polls, which gets no Poll item. A server with polls sends every one of
// them, so one missing or not a positive number counts as no polls too.
export function pollLimits(serverLimits) {
  if (!serverLimits) return null
  const limits = {}
  for (const [name, key] of Object.entries(LIMIT_KEYS)) {
    const value = serverLimits[key]
    if (!(Number.isFinite(value) && value > 0)) return null
    limits[name] = value
  }
  return limits
}

// The durations the dialog offers, `label` on the button, `full` for screen
// readers and the help line.
export const DURATION_PRESETS = [
  { label: '1 h', full: '1 hour', ms: HOUR },
  { label: '4 h', full: '4 hours', ms: 4 * HOUR },
  { label: '8 h', full: '8 hours', ms: 8 * HOUR },
  { label: '24 h', full: '24 hours', ms: 24 * HOUR },
  { label: '3 d', full: '3 days', ms: 3 * DAY },
  { label: '7 d', full: '1 week', ms: 7 * DAY },
  { label: '14 d', full: '2 weeks', ms: 14 * DAY }
]

export const DEFAULT_DURATION_MS = 24 * HOUR

// The presets the server accepts. Should it accept none of them, its longest
// duration is offered alone.
export function durationChoices(limits) {
  const fits = DURATION_PRESETS.filter(
    (p) => p.ms >= limits.minDurationMs && p.ms <= limits.maxDurationMs
  )
  if (fits.length) return fits
  const ms = limits.maxDurationMs
  const hours = ms / HOUR
  const label = Number.isInteger(hours) ? `${hours} h` : `${Math.round(ms / 60_000)} min`
  return [{ label, full: label, ms }]
}

// The default duration, or the nearest one the server takes.
export function defaultDuration(choices) {
  if (choices.some((c) => c.ms === DEFAULT_DURATION_MS)) return DEFAULT_DURATION_MS
  return choices.reduce((best, c) =>
    Math.abs(c.ms - DEFAULT_DURATION_MS) < Math.abs(best.ms - DEFAULT_DURATION_MS) ? c : best
  ).ms
}

let nextKey = 0
// A row of the options list. `key` keeps a row's input across removals above it.
export const emptyOption = () => ({ key: `o${++nextKey}`, text: '', emoji: null })

// A new poll: no question, the fewest options the server takes (at least two
// rows, so a poll looks like one), the default duration, every setting off.
export function newDraft(limits, choices = durationChoices(limits)) {
  const rows = Math.max(2, Math.min(limits.minAnswers, limits.maxAnswers))
  return {
    question: '',
    options: Array.from({ length: rows }, emptyOption),
    durationMs: defaultDuration(choices),
    allowMulti: false,
    allowCustom: false,
    anonymous: false
  }
}

const clean = (text) => text.trim()
const sameText = (text) => clean(text).toLowerCase()

// The options that would be sent: the filled-in rows.
export const filledOptions = (draft) => draft.options.filter((o) => clean(o.text))

// Every problem with `draft`, by field:
//   question     the question's error, or null
//   options      Map of row key -> that row's error
//   optionsError the list's own error (too few different options), or null
//   valid        nothing to fix
export function validateDraft(draft, limits) {
  const question = clean(draft.question)
  let questionError = null
  if (!question) questionError = 'The poll needs a question.'
  else if (codePointLength(question) > limits.questionChars) {
    questionError = `The question can be at most ${limits.questionChars} characters.`
  }

  const options = new Map()
  const firstRow = new Map()
  draft.options.forEach((o, index) => {
    const text = clean(o.text)
    if (!text) return
    if (codePointLength(text) > limits.answerChars) {
      options.set(o.key, `Options can be at most ${limits.answerChars} characters.`)
      return
    }
    const same = sameText(text)
    if (firstRow.has(same)) options.set(o.key, `Same as option ${firstRow.get(same) + 1}.`)
    else firstRow.set(same, index)
  })

  let optionsError = null
  const min = Math.max(2, limits.minAnswers)
  if (firstRow.size < min) optionsError = `The poll needs at least ${min} different options.`
  else if (filledOptions(draft).length > limits.maxAnswers) {
    optionsError = `A poll can have at most ${limits.maxAnswers} options.`
  }

  return {
    question: questionError,
    options,
    optionsError,
    valid: !questionError && !options.size && !optionsError
  }
}

// The `interactable` a message sends the poll as. Only `anonymous` or
// `allowCustom` can be on: the dialog keeps them apart, and the server refuses both.
export function draftToWire(draft) {
  return {
    type: 'poll',
    question: clean(draft.question),
    answers: filledOptions(draft).map((o) => ({
      text: clean(o.text),
      ...(o.emoji ? { emoji: o.emoji } : {})
    })),
    duration_ms: draft.durationMs,
    allow_multi_answer: !!draft.allowMulti,
    allow_custom_answers: !!draft.allowCustom && !draft.anonymous,
    anonymous: !!draft.anonymous
  }
}

// A question or option as typed into a single-line field: line breaks become spaces.
export const singleLine = (text) => text.replace(/\r?\n/g, ' ')

export const DUPLICATE_OPTION_TEXT = 'That option is already on the poll.'
export const OPTION_LIMIT_TEXT = 'This poll has the most options it can take.'

// What is wrong with adding `text` to a poll that has `answers`, or null. A
// blank text is not an error: there is just nothing to add.
export function newOptionError(text, answers, limits) {
  const value = clean(text)
  if (!value) return null
  if (codePointLength(value) > limits.answerChars) {
    return `Options can be at most ${limits.answerChars} characters.`
  }
  if (answers.some((a) => sameText(a.text) === sameText(value))) return DUPLICATE_OPTION_TEXT
  return null
}

// The inline message for a refused option, by the server's error code; null
// for a refusal the card does not explain itself.
export function addOptionErrorText(code) {
  if (code === 'duplicate_poll_option') return DUPLICATE_OPTION_TEXT
  if (code === 'poll_option_limit') return OPTION_LIMIT_TEXT
  return null
}
