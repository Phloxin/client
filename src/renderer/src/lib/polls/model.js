// A poll message's state and how newer snapshots fold into it. Pure.
//
// The server sends a poll whole on every change (a history page, MessageCreated,
// a vote's REST answer, InteractableUpdated) with a `generation` that goes up by one
// per change. Those can arrive in any order, so each poll keeps two watermarks:
//   generation        of the shared state (question, options, counts, closing);
//   viewerGeneration  of our own votes (`myAnswerIds`), which only some snapshots
//                     carry: REST answers and history do, shared events do not,
//                     and InteractableViewerUpdated carries nothing else.
// Each part is taken only from a snapshot newer than what it already has, so a
// late or repeated snapshot can never roll the card back.

export const POLL_MESSAGE_KIND = 'interactable'

// A newer server may send interactables other than polls under the same kind.
// The payload names its type; a message without one (a reply's copy never has
// it, and a poll deleted mid-read loses it) is taken for a poll.
const otherInteractable = (msg) => msg?.interactable != null && msg.interactable.type !== 'poll'

// Works on a message from the server and on a feed row (messageFromApi).
export const isPollMessage = (entry) =>
  entry?.kind === POLL_MESSAGE_KIND && !otherInteractable(entry)

// The kind a feed row keeps for a message from the server: its own, but an
// interactable that is not a poll gets this one, which no server sends and
// lib/messageKinds does not know, so it draws as an unknown message.
export const OTHER_INTERACTABLE_KIND = 'interactable:other'

export function messageKindFromApi(msg) {
  const kind = msg?.kind ?? 'default'
  return kind === POLL_MESSAGE_KIND && otherInteractable(msg) ? OTHER_INTERACTABLE_KIND : kind
}

const idList = (list) => (Array.isArray(list) ? list.map(String) : [])
const count = (value) => (Number.isFinite(Number(value)) ? Math.max(0, Number(value)) : 0)

// An option's emoji has a reaction's wire shape, { type: 'basic', value }.
// Custom emoji are not drawn anywhere yet, so they are left off, as on reactions.
function emojiFromApi(emoji) {
  return emoji?.type === 'basic' && typeof emoji.value === 'string' && emoji.value
    ? emoji.value
    : null
}

// The model of a PollApiObject. The poll mutation routes answer with the object
// itself and messages wrap it with `type: 'poll'`, so `type` is not checked here.
export function pollFromApi(wire) {
  if (!wire || typeof wire !== 'object') return null
  const generation = count(wire.generation)
  const hasMine = Array.isArray(wire.my_answer_ids)
  return {
    generation,
    // A snapshot without our votes says nothing about them.
    viewerGeneration: hasMine ? generation : 0,
    question: typeof wire.question === 'string' ? wire.question : '',
    answers: (Array.isArray(wire.answers) ? wire.answers : []).map((a) => ({
      id: String(a.id),
      text: typeof a.text === 'string' ? a.text : '',
      emoji: emojiFromApi(a.emoji),
      createdBy: a.created_by == null ? null : String(a.created_by),
      isCustom: !!a.is_custom,
      count: count(a.count),
      voterPreviewIds: idList(a.voter_preview_ids)
    })),
    allowMulti: !!wire.allow_multi_answer,
    allowCustom: !!wire.allow_custom_answers,
    anonymous: !!wire.anonymous,
    totalVoters: count(wire.total_voters),
    expiresAt: count(wire.expires_at),
    closedAt: wire.closed_at == null ? null : count(wire.closed_at),
    myAnswerIds: hasMine ? idList(wire.my_answer_ids) : []
  }
}

// The message's poll, when the message carries one. A poll message can come
// without it (a reply preview never has it, and a poll deleted mid-read loses it).
export function messagePollFromApi(msg) {
  return msg?.interactable?.type === 'poll' ? pollFromApi(msg.interactable) : null
}

// Own votes on options the poll no longer has are dropped, once the shared
// state is at least as new as the votes. Votes newer than the options may name
// one we have not heard of yet; they wait for the options to catch up.
function settle(poll) {
  if (poll.generation < poll.viewerGeneration) return poll
  const known = new Set(poll.answers.map((a) => a.id))
  const mine = poll.myAnswerIds.filter((id) => known.has(id))
  return mine.length === poll.myAnswerIds.length ? poll : { ...poll, myAnswerIds: mine }
}

// `held` with whatever of `incoming` is newer. Either may be null. Returns
// `held` itself when nothing changed, so a memoised row keeps its props.
export function mergePoll(held, incoming) {
  if (!incoming) return held ?? null
  if (!held) return settle(incoming)
  const shared = incoming.generation > held.generation ? incoming : held
  const viewer = incoming.viewerGeneration > held.viewerGeneration ? incoming : held
  if (shared === held && viewer === held) return held
  return settle({
    ...shared,
    viewerGeneration: viewer.viewerGeneration,
    myAnswerIds: viewer.myAnswerIds
  })
}

// InteractableViewerUpdated: our own votes as of `generation`, from any of our
// devices.
export function applyViewerState(held, generation, answerIds) {
  if (!held || !(Number(generation) > held.viewerGeneration)) return held ?? null
  return settle({ ...held, viewerGeneration: Number(generation), myAnswerIds: idList(answerIds) })
}

// The options we voted for, as the card shows them: only ones the poll still has.
export function myVotes(poll) {
  if (!poll) return new Set()
  const known = new Set(poll.answers.map((a) => a.id))
  return new Set(poll.myAnswerIds.filter((id) => known.has(id)))
}

// Closed by its author or a moderator, or past its expiry by the server's
// clock. The server closes an expired poll within seconds; the card does not
// wait for that.
export function isPollClosed(poll, serverNow) {
  return !!poll && (poll.closedAt != null || serverNow >= poll.expiresAt)
}

// The server refused a change because the poll is closed. Closing is for good,
// so the poll is shown closed now; the server's own closing snapshot, newer,
// replaces this guess of when.
export function markPollClosed(poll, serverNow) {
  if (!poll || poll.closedAt != null) return poll
  return { ...poll, closedAt: Math.min(serverNow, poll.expiresAt) }
}

// The server no longer has option `answerId`: it was removed. Option ids are
// never reused, so it is dropped now rather than when the update arrives.
export function withoutAnswer(poll, answerId) {
  if (!poll || !poll.answers.some((a) => a.id === answerId)) return poll
  return {
    ...poll,
    answers: poll.answers.filter((a) => a.id !== answerId),
    myAnswerIds: poll.myAnswerIds.filter((id) => id !== answerId)
  }
}

// A feed row rebuilt from the server (a history page, a full MessageUpdated)
// keeps the newer of its own poll and `held`'s, and keeps `held`'s when it
// came without one.
export function withHeldPoll(next, held) {
  if (!held?.poll) return next
  const poll = next.poll ? mergePoll(held.poll, next.poll) : held.poll
  return poll === next.poll ? next : { ...next, poll }
}

// `rows` (a page about to replace what the feed holds) with each poll row that
// `feed` already holds keeping the newer poll state, so a page fetched before
// a live update cannot undo it.
export function keepNewerPolls(rows, feed) {
  if (!rows.some(isPollMessage)) return rows
  const held = new Map()
  for (const e of feed) if (e.type === 'message' && e.poll) held.set(e.id, e)
  if (!held.size) return rows
  return rows.map((row) => (held.has(row.id) ? withHeldPoll(row, held.get(row.id)) : row))
}

// The feed with message `messageId`'s poll set to `update(poll)` (the poll it
// holds, or null). The same array when nothing changed.
export function patchPoll(feed, messageId, update) {
  let changed = false
  const next = feed.map((e) => {
    if (e.type !== 'message' || e.id !== messageId || !isPollMessage(e)) return e
    const poll = update(e.poll ?? null)
    if (poll === (e.poll ?? null)) return e
    changed = true
    return { ...e, poll }
  })
  return changed ? next : feed
}

// One option's share: of the people who voted, how many picked it. On a poll
// that takes several options the shares add up past 100.
export function pollPercent(optionCount, totalVoters) {
  if (!(totalVoters > 0)) return 0
  return Math.min(100, Math.round((optionCount / totalVoters) * 100))
}

// The options with the most votes, once the poll is closed. Every tied option
// wins; a poll nobody voted on has no winner.
export function pollWinners(poll, closed) {
  if (!poll || !closed) return []
  const max = poll.answers.reduce((m, a) => Math.max(m, a.count), 0)
  return max > 0 ? poll.answers.filter((a) => a.count === max) : []
}

// Whether `selfId` may remove added options and close the poll early: its
// author, or a moderator (MANAGE_MESSAGES outside a DM). The server decides.
export const canManagePoll = (entry, selfId, canModerate) =>
  canModerate || (selfId != null && String(entry?.authorId) === String(selfId))

// A poll sent with text reaches everyone as two MessageCreated from one send:
// the poll, then the text as a plain message by the same author in the same
// channel at the same timestamp. `lastPoll` is the newest poll message seen in
// `data`'s channel (rememberPoll); this says whether `data` is the text that
// came with it, which is not news a second time.
export function isPollComment(data, lastPoll) {
  return (
    !!lastPoll &&
    !!data &&
    (data.kind ?? 'default') === 'default' &&
    data.id !== lastPoll.id &&
    String(data.channel_id) === String(lastPoll.channel_id) &&
    String(data.author) === String(lastPoll.author) &&
    data.timestamp === lastPoll.timestamp
  )
}

// How many channels' newest poll rememberPoll keeps. A poll's text follows it
// at once, so an entry is only needed for a moment; a few cover polls sent in
// several channels at the same instant.
export const LAST_POLLS_MAX = 8

// Notes poll message `data` as the newest in its channel, in `lastPolls`: a
// Map keyed by the channel id as a string, which Main reads for
// isPollComment. Past `max` channels, the one noted longest ago goes.
export function rememberPoll(lastPolls, data, max = LAST_POLLS_MAX) {
  const key = String(data.channel_id)
  lastPolls.delete(key)
  lastPolls.set(key, {
    id: data.id,
    channel_id: data.channel_id,
    author: data.author,
    timestamp: data.timestamp
  })
  while (lastPolls.size > max) lastPolls.delete(lastPolls.keys().next().value)
}

// Whether one more option may be added from the card.
export const canAddOption = (poll, closed, maxAnswers) =>
  !!poll && poll.allowCustom && !closed && poll.answers.length < maxAnswers
