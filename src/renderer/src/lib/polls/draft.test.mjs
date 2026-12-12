import { test } from 'node:test'
import assert from 'node:assert/strict'
import {
  DEFAULT_DURATION_MS,
  DURATION_PRESETS,
  addOptionErrorText,
  draftToWire,
  durationChoices,
  emptyOption,
  filledOptions,
  newDraft,
  newOptionError,
  pollLimits,
  singleLine,
  validateDraft
} from './draft.js'

const HOUR = 3_600_000
const DAY = 24 * HOUR

const server = {
  message_content_chars: 4000,
  poll_question_chars: 300,
  poll_answer_chars: 100,
  poll_min_answers: 2,
  poll_max_answers: 20,
  poll_min_duration_ms: 60_000,
  poll_max_duration_ms: 30 * DAY
}
const limits = pollLimits(server)

const draftWith = (texts, extra = {}) => ({
  ...newDraft(limits),
  question: 'Lunch?',
  options: texts.map((text) => ({ ...emptyOption(), text })),
  ...extra
})

test('limits come from GET /server, and a server naming none has no polls', () => {
  assert.deepEqual(limits, {
    questionChars: 300,
    answerChars: 100,
    minAnswers: 2,
    maxAnswers: 20,
    minDurationMs: 60_000,
    maxDurationMs: 30 * DAY
  })
  assert.equal(pollLimits({ message_content_chars: 4000 }), null)
  assert.equal(pollLimits(null), null)
})

test('a server missing a poll limit, or sending one that is not a positive number, has no polls', () => {
  for (const key of Object.keys(server).filter((k) => k.startsWith('poll_'))) {
    const missing = { ...server }
    delete missing[key]
    assert.equal(pollLimits(missing), null, `${key} missing`)
    for (const bad of [0, -1, '300', null, NaN, Infinity]) {
      assert.equal(pollLimits({ ...server, [key]: bad }), null, `${key} = ${String(bad)}`)
    }
  }
  assert.equal(pollLimits({ poll_max_answers: 10 }), null)
})

test('durations are the presets the server accepts, 24 hours by default', () => {
  assert.deepEqual(
    durationChoices(limits).map((c) => c.label),
    ['1 h', '4 h', '8 h', '24 h', '3 d', '7 d', '14 d']
  )
  const short = { ...limits, maxDurationMs: 8 * HOUR }
  assert.deepEqual(
    durationChoices(short).map((c) => c.label),
    ['1 h', '4 h', '8 h']
  )
  assert.equal(newDraft(limits).durationMs, DEFAULT_DURATION_MS)
  assert.equal(newDraft(short).durationMs, 8 * HOUR)
  const long = { ...limits, minDurationMs: 2 * DAY }
  assert.equal(newDraft(long).durationMs, 3 * DAY)
})

test('a server that takes none of the presets offers its longest duration', () => {
  const tiny = { ...limits, maxDurationMs: 30 * 60_000 }
  const choices = durationChoices(tiny)
  assert.equal(choices.length, 1)
  assert.equal(choices[0].ms, 30 * 60_000)
  assert.equal(choices[0].label, '30 min')
  assert.equal(DURATION_PRESETS.length, 7)
})

test('a new poll starts with two empty options and every setting off', () => {
  const draft = newDraft(limits)
  assert.equal(draft.question, '')
  assert.equal(draft.options.length, 2)
  assert.notEqual(draft.options[0].key, draft.options[1].key)
  assert.equal(draft.allowMulti || draft.allowCustom || draft.anonymous, false)
  assert.equal(newDraft({ ...limits, minAnswers: 3 }).options.length, 3)
})

test('a complete poll is valid', () => {
  const result = validateDraft(draftWith(['Pizza', 'Soup', '']), limits)
  assert.equal(result.valid, true)
  assert.equal(result.question, null)
  assert.equal(result.optionsError, null)
  assert.equal(result.options.size, 0)
})

test('the question is required and counted in code points after trimming', () => {
  assert.equal(
    validateDraft(draftWith(['a', 'b'], { question: '   ' }), limits).question,
    'The poll needs a question.'
  )
  const emoji = '😀'.repeat(300)
  assert.equal(
    validateDraft(draftWith(['a', 'b'], { question: ` ${emoji} ` }), limits).question,
    null
  )
  assert.equal(
    validateDraft(draftWith(['a', 'b'], { question: `${emoji}x` }), limits).question,
    'The question can be at most 300 characters.'
  )
})

test('too few different options is the list’s error', () => {
  const result = validateDraft(draftWith(['Pizza', '', '  ']), limits)
  assert.equal(result.optionsError, 'The poll needs at least 2 different options.')
  assert.equal(result.valid, false)
})

test('a duplicate, ignoring case and spaces, flags the later row', () => {
  const draft = draftWith(['Pizza', ' pizza ', ''])
  const result = validateDraft(draft, limits)
  assert.equal(result.options.get(draft.options[1].key), 'Same as option 1.')
  assert.equal(result.options.has(draft.options[0].key), false)
  assert.equal(result.optionsError, 'The poll needs at least 2 different options.')
})

test('the duplicate names the row it repeats, counting empty rows', () => {
  const draft = draftWith(['', 'Soup', 'Tea', 'SOUP'])
  assert.equal(validateDraft(draft, limits).options.get(draft.options[3].key), 'Same as option 2.')
})

test('an option over the limit is flagged on its row', () => {
  const draft = draftWith(['x'.repeat(101), 'Soup', 'Tea'])
  const result = validateDraft(draft, limits)
  assert.equal(result.options.get(draft.options[0].key), 'Options can be at most 100 characters.')
  assert.equal(result.valid, false)
  assert.equal(validateDraft(draftWith(['🍕'.repeat(100), 'Soup']), limits).valid, true)
})

test('more filled options than the server takes is an error', () => {
  const texts = Array.from({ length: 21 }, (_, i) => `Option ${i}`)
  assert.equal(
    validateDraft(draftWith(texts), limits).optionsError,
    'A poll can have at most 20 options.'
  )
})

test('the wire form trims, drops empty rows, and sends an emoji only when set', () => {
  const draft = draftWith([' Pizza ', '', 'Soup'], {
    question: '  Lunch? ',
    durationMs: 4 * HOUR,
    allowMulti: true
  })
  draft.options[0].emoji = '🍕'
  assert.deepEqual(draftToWire(draft), {
    type: 'poll',
    question: 'Lunch?',
    answers: [{ text: 'Pizza', emoji: '🍕' }, { text: 'Soup' }],
    duration_ms: 4 * HOUR,
    allow_multi_answer: true,
    allow_custom_answers: false,
    anonymous: false
  })
  assert.equal(filledOptions(draft).length, 2)
})

test('anonymous wins over added options on the wire, which the server would refuse together', () => {
  const wire = draftToWire(draftWith(['a', 'b'], { anonymous: true, allowCustom: true }))
  assert.equal(wire.anonymous, true)
  assert.equal(wire.allow_custom_answers, false)
})

test('line breaks in a pasted question become spaces', () => {
  assert.equal(singleLine('Where\nshould\r\nwe go'), 'Where should we go')
})

test('an option added from the card is checked against the poll it joins', () => {
  const answers = [{ text: 'Friday' }, { text: 'Sunday afternoon' }]
  assert.equal(newOptionError('  ', answers, limits), null)
  assert.equal(newOptionError('Saturday', answers, limits), null)
  assert.equal(newOptionError(' friday ', answers, limits), 'That option is already on the poll.')
  assert.equal(
    newOptionError('x'.repeat(101), answers, limits),
    'Options can be at most 100 characters.'
  )
})

test('a refused option explains itself inline for the two codes that need it', () => {
  assert.equal(addOptionErrorText('duplicate_poll_option'), 'That option is already on the poll.')
  assert.equal(
    addOptionErrorText('poll_option_limit'),
    'This poll has the most options it can take.'
  )
  assert.equal(addOptionErrorText('poll_closed'), null)
  assert.equal(addOptionErrorText(undefined), null)
})
