import { test } from 'node:test'
import assert from 'node:assert/strict'
import {
  addedByText,
  pendingPollSummary,
  pollActionErrorText,
  pollAlertText,
  pollSendErrorText,
  pollFooter,
  pollHint,
  pollLabel,
  removeOptionPrompt,
  resultsLabel,
  votesText
} from './text.js'

const poll = (extra = {}) => ({
  question: 'Where should we eat?',
  answers: [],
  allowMulti: false,
  anonymous: false,
  totalVoters: 18,
  expiresAt: new Date(2026, 11, 12, 18, 0).getTime(),
  closedAt: null,
  ...extra
})
const opt = (text, count) => ({ id: text, text, count })
const clock = (t) => new Date(t).toTimeString().slice(0, 5)
const localNow = new Date(2026, 11, 12, 20, 0).getTime()

test('a poll reads as its question, or as Poll when it is not loaded', () => {
  assert.equal(pollLabel(poll()), 'Poll: Where should we eat?')
  assert.equal(pollLabel(poll({ question: ' Line\none ' })), 'Poll: Line one')
  assert.equal(pollLabel(null), 'Poll')
  assert.equal(pollLabel(poll({ question: '' })), 'Poll')
  assert.equal(pollAlertText('Alice'), 'Alice sent a poll')
})

test('an open poll says how to answer', () => {
  assert.equal(pollHint(poll(), { closed: false, winners: [] }), 'Select one')
  assert.equal(
    pollHint(poll({ allowMulti: true }), { closed: false, winners: [] }),
    'Select one or more'
  )
})

test('a closed poll names its winner out of the votes cast', () => {
  assert.equal(
    pollHint(poll(), { closed: true, winners: [opt('Tower Top', 9)] }),
    'Tower Top won with 9 of 18 votes'
  )
  assert.equal(
    pollHint(poll({ totalVoters: 1 }), { closed: true, winners: [opt('Yes', 1)] }),
    'Yes won with 1 of 1 vote'
  )
})

test('on a poll that takes several options the winner is counted in voters', () => {
  assert.equal(
    pollHint(poll({ allowMulti: true, totalVoters: 11 }), {
      closed: true,
      winners: [opt('Friday', 8)]
    }),
    'Friday won with 8 of 11 voters'
  )
})

test('ties list every tied option, and no votes means no winner', () => {
  assert.equal(
    pollHint(poll(), { closed: true, winners: [opt('Pizza', 7), opt('Tacos', 7)] }),
    'Tie: Pizza and Tacos, 7 votes each'
  )
  assert.equal(
    pollHint(poll(), { closed: true, winners: [opt('A', 1), opt('B', 1), opt('C', 1)] }),
    'Tie: A, B, and C, 1 vote each'
  )
  assert.equal(
    pollHint(poll({ totalVoters: 0 }), { closed: true, winners: [] }),
    'No votes were cast, so there is no winner'
  )
})

test('the open footer counts voters', () => {
  assert.equal(pollFooter(poll(), { closed: false, formatTime: clock, localNow }), '18 voters')
  assert.equal(
    pollFooter(poll({ totalVoters: 1 }), { closed: false, formatTime: clock, localNow }),
    '1 voter'
  )
  assert.equal(
    pollFooter(poll({ totalVoters: 0 }), { closed: false, formatTime: clock, localNow }),
    'No votes yet'
  )
  assert.equal(
    pollFooter(poll({ anonymous: true, totalVoters: 15 }), {
      closed: false,
      formatTime: clock,
      localNow
    }),
    '15 voters · Nobody can see who voted for what'
  )
})

test('the closed footer says when it ended, and an early close without a name', () => {
  assert.equal(
    pollFooter(poll({ closedAt: poll().expiresAt }), { closed: true, formatTime: clock, localNow }),
    '18 voters · Ended today at 18:00'
  )
  // Expired by the clock before the server's closing snapshot came in.
  assert.equal(
    pollFooter(poll(), { closed: true, formatTime: clock, localNow }),
    '18 voters · Ended today at 18:00'
  )
  const early = new Date(2026, 11, 11, 14, 41).getTime()
  assert.equal(
    pollFooter(poll({ closedAt: early }), { closed: true, formatTime: clock, localNow }),
    '18 voters · Closed early yesterday at 14:41'
  )
  assert.equal(
    pollFooter(poll({ totalVoters: 0, closedAt: poll().expiresAt }), {
      closed: true,
      formatTime: clock,
      localNow
    }),
    'No voters · Ended today at 18:00'
  )
})

test('the results button names its count, share and place', () => {
  assert.equal(resultsLabel(opt('A', 1), 7), '1 vote, 7 percent. Show who voted')
  assert.equal(
    resultsLabel(opt('A', 9), 50, { winner: true }),
    '9 votes, 50 percent, winner. Show who voted'
  )
  assert.equal(
    resultsLabel(opt('A', 7), 41, { winner: true, tie: true }),
    '7 votes, 41 percent, tied for first. Show who voted'
  )
  assert.equal(resultsLabel(opt('A', 0), 0, { canList: false }), '0 votes, 0 percent')
  assert.equal(votesText(1), '1 vote')
  assert.equal(votesText(8), '8 votes')
})

test('the remove confirmation counts the votes that go with the option', () => {
  assert.deepEqual(removeOptionPrompt(0), { before: 'Remove option', after: '?' })
  assert.equal(removeOptionPrompt(1).after, '? Its 1 vote is removed too.')
  assert.equal(removeOptionPrompt(2).after, '? Its 2 votes are removed too.')
})

test('who added an option, or that they have left', () => {
  assert.equal(addedByText('Theo'), 'added by Theo')
  assert.equal(addedByText(null), 'added by a former member')
})

test('a refused poll send reads plainly', () => {
  assert.equal(
    pollSendErrorText({ code: 'duplicate_poll_option', message: 'Poll options must differ' }),
    'Two of the poll’s options are the same. Change one and send it again.'
  )
  assert.equal(
    pollSendErrorText({ code: 'missing_permission', status: 403 }),
    "You can't send polls here."
  )
  assert.equal(
    pollSendErrorText({ code: 'invalid_request', message: 'A poll needs 2 to 20 options' }),
    "Couldn't send the poll: A poll needs 2 to 20 options"
  )
})

test('a refused poll action names what failed', () => {
  assert.equal(pollActionErrorText('vote', { message: 'Boom' }), "Couldn't vote: Boom")
  assert.equal(
    pollActionErrorText('unvote', { message: 'Boom' }),
    "Couldn't take back your vote: Boom"
  )
  assert.equal(pollActionErrorText('close', {}), "Couldn't close the poll: the server refused it")
  assert.equal(pollActionErrorText('other', { message: 'x' }), "Couldn't change the poll: x")
})

test('the pending poll summary', () => {
  assert.equal(pendingPollSummary(4, '24 h'), '4 options · closes 24 h after you send it')
  assert.equal(pendingPollSummary(1, '1 h'), '1 option · closes 1 h after you send it')
})
