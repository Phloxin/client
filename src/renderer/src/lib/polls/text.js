// The words a poll shows: its card's lines, its labels elsewhere in the app,
// and its confirmations. Pure.

import { dayPhrase, plural } from './time.js'

const listFormat = new Intl.ListFormat('en', { type: 'conjunction' })

// What a poll message reads as in a reply preview, a notification or a
// search: its question when we have the poll, else just "Poll".
export function pollLabel(poll) {
  const question = poll?.question?.replace(/\s+/g, ' ').trim()
  return question ? `Poll: ${question}` : 'Poll'
}

// The DM inbox alert for a poll someone sent us.
export const pollAlertText = (authorName) => `${authorName} sent a poll`

// The line under the question. Open: how to answer. Closed: who won.
// A poll that takes several options counts people, not votes: one person's
// votes can land on more than one option.
export function pollHint(poll, { closed, winners }) {
  if (!closed) return poll.allowMulti ? 'Select one or more' : 'Select one'
  if (!winners.length) return 'No votes were cast, so there is no winner'
  const { count } = winners[0]
  if (winners.length > 1) {
    const names = listFormat.format(winners.map((w) => w.text))
    return `Tie: ${names}, ${plural(count, 'vote', 'votes')} each`
  }
  const of = poll.allowMulti
    ? plural(poll.totalVoters, 'voter', 'voters')
    : plural(poll.totalVoters, 'vote', 'votes')
  return `${winners[0].text} won with ${count} of ${of}`
}

// The footer: how many people voted and, once closed, when it ended. The
// server does not say who closed a poll early, so nobody is named.
// `formatTime` is the chat's clock format; `localNow` places the day.
export function pollFooter(poll, { closed, formatTime, localNow }) {
  const voters = poll.totalVoters
    ? plural(poll.totalVoters, 'voter', 'voters')
    : closed
      ? 'No voters'
      : 'No votes yet'
  if (!closed) {
    return poll.anonymous ? `${voters} · Nobody can see who voted for what` : voters
  }
  const early = poll.closedAt != null && poll.closedAt < poll.expiresAt
  const at = early ? poll.closedAt : poll.expiresAt
  const when = `${dayPhrase(at, localNow)} at ${formatTime(at)}`
  return `${voters} · ${early ? 'Closed early' : 'Ended'} ${when}`
}

// The results button's accessible name, the visible count and share being
// hidden from screen readers in its favour.
export function resultsLabel(
  answer,
  percent,
  { winner = false, tie = false, canList = true } = {}
) {
  const base = `${plural(answer.count, 'vote', 'votes')}, ${percent} percent`
  const place = winner ? (tie ? ', tied for first' : ', winner') : ''
  return `${base}${place}${canList ? '. Show who voted' : ''}`
}

// "8 votes", in the voters popover's header.
export const votesText = (n) => plural(n, 'vote', 'votes')

// Who added an option, under it. Their account may be gone.
export const addedByText = (name) => (name ? `added by ${name}` : 'added by a former member')

// The remove-option confirmation, as its pieces: `before` the quoted option
// text and `after` it.
export function removeOptionPrompt(count) {
  if (!count) return { before: 'Remove option', after: '?' }
  return {
    before: 'Remove option',
    after: count === 1 ? '? Its 1 vote is removed too.' : `? Its ${count} votes are removed too.`
  }
}

export const CLOSE_POLL_PROMPT = 'Close this poll? Voting stops now and the results become final.'

// The toast for a poll send the server refused.
export function pollSendErrorText(err) {
  if (err?.code === 'duplicate_poll_option') {
    return 'Two of the poll’s options are the same. Change one and send it again.'
  }
  if (err?.code === 'missing_permission') return "You can't send polls here."
  return `Couldn't send the poll: ${err?.message || 'the server refused it'}`
}

// The toast for a refused poll action that the card does not explain itself.
const ACTION_TEXT = {
  vote: 'vote',
  unvote: 'take back your vote',
  add: 'add the option',
  remove: 'remove the option',
  close: 'close the poll'
}
export const pollActionErrorText = (action, err) =>
  `Couldn't ${ACTION_TEXT[action] ?? 'change the poll'}: ${err?.message || 'the server refused it'}`

// The pending poll's line under its question in the composer.
export function pendingPollSummary(draftOptionCount, durationLabel) {
  return `${plural(draftOptionCount, 'option', 'options')} · closes ${durationLabel} after you send it`
}
