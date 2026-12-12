import { test } from 'node:test'
import assert from 'node:assert/strict'
import {
  applyViewerState,
  canAddOption,
  canManagePoll,
  isPollClosed,
  isPollComment,
  isPollMessage,
  keepNewerPolls,
  LAST_POLLS_MAX,
  markPollClosed,
  mergePoll,
  messageKindFromApi,
  messagePollFromApi,
  myVotes,
  OTHER_INTERACTABLE_KIND,
  patchPoll,
  pollFromApi,
  pollPercent,
  pollWinners,
  rememberPoll,
  withHeldPoll,
  withoutAnswer
} from './model.js'

const answer = (id, extra = {}) => ({
  id,
  text: `Option ${id}`,
  created_by: '7',
  is_custom: false,
  count: 0,
  voter_preview_ids: [],
  ...extra
})

const wire = (extra = {}) => ({
  generation: 3,
  question: 'Lunch?',
  answers: [answer('10'), answer('11')],
  allow_multi_answer: false,
  allow_custom_answers: false,
  anonymous: false,
  total_voters: 0,
  expires_at: 100_000,
  closed_at: null,
  ...extra
})

test('the wire poll becomes the model, ids as strings', () => {
  const poll = pollFromApi(
    wire({
      answers: [
        answer(10, { emoji: { type: 'basic', value: '🍕' }, count: 2, voter_preview_ids: [5, 6] }),
        answer('11', { created_by: null, is_custom: true })
      ],
      allow_multi_answer: true,
      total_voters: 2,
      my_answer_ids: [10]
    })
  )
  assert.deepEqual(poll, {
    generation: 3,
    viewerGeneration: 3,
    question: 'Lunch?',
    answers: [
      {
        id: '10',
        text: 'Option 10',
        emoji: '🍕',
        createdBy: '7',
        isCustom: false,
        count: 2,
        voterPreviewIds: ['5', '6']
      },
      {
        id: '11',
        text: 'Option 11',
        emoji: null,
        createdBy: null,
        isCustom: true,
        count: 0,
        voterPreviewIds: []
      }
    ],
    allowMulti: true,
    allowCustom: false,
    anonymous: false,
    totalVoters: 2,
    expiresAt: 100_000,
    closedAt: null,
    myAnswerIds: ['10']
  })
})

test('a snapshot without my_answer_ids knows nothing about our votes', () => {
  const poll = pollFromApi(wire())
  assert.equal(poll.viewerGeneration, 0)
  assert.deepEqual(poll.myAnswerIds, [])
})

test('custom emoji are left off, as on reactions', () => {
  const poll = pollFromApi(wire({ answers: [answer('1', { emoji: { type: 'custom', id: '9' } })] }))
  assert.equal(poll.answers[0].emoji, null)
})

test('a message carries a poll only under interactable with type poll', () => {
  assert.equal(messagePollFromApi({ kind: 'interactable' }), null)
  assert.equal(messagePollFromApi({ interactable: { type: 'quiz' } }), null)
  assert.equal(messagePollFromApi({ interactable: { type: 'poll', ...wire() } }).question, 'Lunch?')
  assert.equal(isPollMessage({ kind: 'interactable' }), true)
  assert.equal(isPollMessage({ kind: 'default' }), false)
})

test('an interactable of another type is not a poll, and one without its payload is', () => {
  const quiz = { kind: 'interactable', interactable: { type: 'quiz', question: 'Capital?' } }
  assert.equal(isPollMessage(quiz), false)
  assert.equal(isPollMessage({ kind: 'interactable', interactable: { question: 'Lunch?' } }), false)
  assert.equal(
    isPollMessage({ kind: 'interactable', interactable: { type: 'poll', ...wire() } }),
    true
  )
  assert.equal(isPollMessage({ kind: 'interactable', interactable: null }), true)
})

test('a feed row keeps the kind, and an interactable of another type gets one of its own', () => {
  assert.equal(messageKindFromApi({ kind: 'activity' }), 'activity')
  assert.equal(messageKindFromApi({}), 'default')
  assert.equal(messageKindFromApi({ kind: 'interactable' }), 'interactable')
  assert.equal(
    messageKindFromApi({ kind: 'interactable', interactable: { type: 'poll', ...wire() } }),
    'interactable'
  )
  const quiz = { kind: 'interactable', interactable: { type: 'quiz' } }
  assert.equal(messageKindFromApi(quiz), OTHER_INTERACTABLE_KIND)
  // A row with that kind is no poll.
  assert.equal(isPollMessage({ kind: messageKindFromApi(quiz) }), false)
})

test('a newer shared snapshot replaces the poll, an older or equal one is dropped', () => {
  const held = pollFromApi(wire({ generation: 5, total_voters: 4 }))
  const older = pollFromApi(wire({ generation: 4, total_voters: 1 }))
  const same = pollFromApi(wire({ generation: 5, total_voters: 9 }))
  const newer = pollFromApi(wire({ generation: 6, total_voters: 7 }))
  assert.equal(mergePoll(held, older), held)
  assert.equal(mergePoll(held, same), held)
  assert.equal(mergePoll(held, newer).totalVoters, 7)
  assert.equal(mergePoll(held, newer).generation, 6)
})

test('our votes come only from a snapshot that has them and is newer than the last that did', () => {
  const held = pollFromApi(wire({ generation: 5, my_answer_ids: ['10'] }))
  // A shared event: newer state, no votes in it. Ours stay.
  const shared = mergePoll(held, pollFromApi(wire({ generation: 6 })))
  assert.equal(shared.generation, 6)
  assert.deepEqual(shared.myAnswerIds, ['10'])
  assert.equal(shared.viewerGeneration, 5)
  // A REST answer from before the last one we applied: its votes are stale.
  const stale = mergePoll(shared, pollFromApi(wire({ generation: 4, my_answer_ids: [] })))
  assert.equal(stale, shared)
  // A newer REST answer with votes.
  const voted = mergePoll(shared, pollFromApi(wire({ generation: 7, my_answer_ids: ['11'] })))
  assert.deepEqual(voted.myAnswerIds, ['11'])
  assert.equal(voted.viewerGeneration, 7)
})

test('votes and shared state are judged apart', () => {
  // Shared state is ahead (events at 8), a REST answer at 7 brings our votes.
  const held = pollFromApi(wire({ generation: 8, total_voters: 3 }))
  const merged = mergePoll(
    held,
    pollFromApi(wire({ generation: 7, total_voters: 2, my_answer_ids: ['10'] }))
  )
  assert.equal(merged.generation, 8)
  assert.equal(merged.totalVoters, 3)
  assert.deepEqual(merged.myAnswerIds, ['10'])
  assert.equal(merged.viewerGeneration, 7)
})

test('our votes are cut to the options the poll still has', () => {
  const held = pollFromApi(
    wire({
      generation: 5,
      answers: [answer('10'), answer('11'), answer('12')],
      my_answer_ids: ['10', '12']
    })
  )
  const removed = mergePoll(
    held,
    pollFromApi(wire({ generation: 6, answers: [answer('10'), answer('11')] }))
  )
  assert.deepEqual(removed.myAnswerIds, ['10'])
  assert.deepEqual([...myVotes(removed)], ['10'])
})

test('votes newer than the options wait for them instead of being dropped', () => {
  const held = pollFromApi(wire({ generation: 5, my_answer_ids: [] }))
  // Our other device added option 12 and voted for it; its viewer update beat the shared one.
  const viewer = applyViewerState(held, 6, ['12'])
  assert.deepEqual(viewer.myAnswerIds, ['12'])
  assert.deepEqual([...myVotes(viewer)], [])
  const shared = mergePoll(
    viewer,
    pollFromApi(wire({ generation: 6, answers: [answer('10'), answer('11'), answer('12')] }))
  )
  assert.deepEqual([...myVotes(shared)], ['12'])
})

test('a viewer update applies by its own generation', () => {
  const held = pollFromApi(wire({ generation: 5, my_answer_ids: ['10'] }))
  assert.equal(applyViewerState(held, 5, ['11']), held)
  assert.equal(applyViewerState(held, 4, ['11']), held)
  const next = applyViewerState(held, 6, [11])
  assert.deepEqual(next.myAnswerIds, ['11'])
  assert.equal(next.viewerGeneration, 6)
  assert.equal(applyViewerState(null, 9, ['1']), null)
})

test('an unseen poll defaults to no votes, and a first snapshot is taken whole', () => {
  const first = mergePoll(null, pollFromApi(wire({ generation: 2 })))
  assert.equal(first.generation, 2)
  assert.deepEqual(first.myAnswerIds, [])
  assert.equal(mergePoll(first, null), first)
})

test('closed by its author, or once the server clock reaches the expiry', () => {
  const poll = pollFromApi(wire({ expires_at: 1000 }))
  assert.equal(isPollClosed(poll, 999), false)
  assert.equal(isPollClosed(poll, 1000), true)
  assert.equal(isPollClosed({ ...poll, closedAt: 500 }, 600), true)
})

test('a poll_closed refusal shows the poll closed until the server says when', () => {
  const poll = pollFromApi(wire({ generation: 4, expires_at: 10_000 }))
  const closed = markPollClosed(poll, 4000)
  assert.equal(closed.closedAt, 4000)
  assert.equal(closed.generation, 4)
  assert.equal(markPollClosed(closed, 5000), closed)
  // Past the expiry, it closed at the expiry.
  assert.equal(markPollClosed(poll, 20_000).closedAt, 10_000)
  // The server's closing snapshot wins.
  const official = mergePoll(
    closed,
    pollFromApi(wire({ generation: 5, expires_at: 10_000, closed_at: 3500 }))
  )
  assert.equal(official.closedAt, 3500)
})

test('an option the server no longer has is dropped with our vote on it', () => {
  const poll = pollFromApi(wire({ my_answer_ids: ['11'] }))
  const next = withoutAnswer(poll, '11')
  assert.deepEqual(
    next.answers.map((a) => a.id),
    ['10']
  )
  assert.deepEqual(next.myAnswerIds, [])
  assert.equal(withoutAnswer(next, '11'), next)
})

const row = (id, poll, extra = {}) => ({
  id,
  type: 'message',
  kind: 'interactable',
  channelId: 'c',
  poll,
  ...extra
})

test('a history page fetched before a live update cannot undo it', () => {
  const live = pollFromApi(wire({ generation: 9, total_voters: 5, my_answer_ids: ['10'] }))
  const feed = [row('1', live), { id: '2', type: 'message', kind: 'default' }]
  const stale = pollFromApi(wire({ generation: 7, total_voters: 2, my_answer_ids: [] }))
  const page = [row('1', stale), { id: '3', type: 'message', kind: 'default' }]
  const kept = keepNewerPolls(page, feed)
  assert.equal(kept[0].poll, live)
  assert.equal(kept[1], page[1])
  // A newer page wins.
  const fresh = pollFromApi(wire({ generation: 10, total_voters: 6 }))
  const merged = keepNewerPolls([row('1', fresh)], feed)[0].poll
  assert.equal(merged.totalVoters, 6)
  assert.deepEqual(merged.myAnswerIds, ['10'])
})

test('a page without polls is passed through untouched', () => {
  const page = [{ id: '3', type: 'message', kind: 'default' }]
  assert.equal(keepNewerPolls(page, [row('1', pollFromApi(wire()))]), page)
})

test('a rebuilt row without its poll keeps the held one', () => {
  const held = row('1', pollFromApi(wire({ generation: 4 })))
  const rebuilt = row('1', null, { text: 'x' })
  assert.equal(withHeldPoll(rebuilt, held).poll, held.poll)
  assert.equal(withHeldPoll(rebuilt, { id: '1' }), rebuilt)
})

test('patching one poll leaves the rest of the feed, and an unchanged poll keeps the array', () => {
  const a = pollFromApi(wire({ generation: 2 }))
  const feed = [row('1', a), row('2', pollFromApi(wire())), { id: '3', type: 'system' }]
  const newer = pollFromApi(wire({ generation: 3, total_voters: 1 }))
  const next = patchPoll(feed, '1', (p) => mergePoll(p, newer))
  assert.notEqual(next, feed)
  assert.equal(next[0].poll.totalVoters, 1)
  assert.equal(next[1], feed[1])
  assert.equal(next[2], feed[2])
  assert.equal(
    patchPoll(next, '1', (p) => mergePoll(p, newer)),
    next
  )
  // A poll message that came without its poll takes the first snapshot.
  const bare = [row('5', null)]
  assert.equal(patchPoll(bare, '5', (p) => mergePoll(p, newer))[0].poll.generation, 3)
})

test('shares are of voters, rounded, and safe with nobody voting', () => {
  assert.equal(pollPercent(0, 0), 0)
  assert.equal(pollPercent(3, 0), 0)
  assert.equal(pollPercent(9, 18), 50)
  assert.equal(pollPercent(1, 3), 33)
  assert.equal(pollPercent(2, 3), 67)
  assert.equal(pollPercent(4, 4), 100)
})

test('winners only once closed: the most votes, every tie, none without votes', () => {
  const poll = pollFromApi(
    wire({
      answers: [answer('1', { count: 3 }), answer('2', { count: 9 }), answer('3', { count: 9 })]
    })
  )
  assert.deepEqual(pollWinners(poll, false), [])
  assert.deepEqual(
    pollWinners(poll, true).map((a) => a.id),
    ['2', '3']
  )
  const empty = pollFromApi(wire())
  assert.deepEqual(pollWinners(empty, true), [])
})

test('the author or a moderator manages the poll', () => {
  assert.equal(canManagePoll({ authorId: '7' }, '7', false), true)
  assert.equal(canManagePoll({ authorId: 7 }, '7', false), true)
  assert.equal(canManagePoll({ authorId: '7' }, '8', false), false)
  assert.equal(canManagePoll({ authorId: '7' }, '8', true), true)
  assert.equal(canManagePoll({ authorId: '7' }, null, false), false)
})

test('the text sent with a poll is told apart from the next message', () => {
  const pollMsg = { id: '50', kind: 'interactable', channel_id: '5', author: '7', timestamp: 1000 }
  const text = { id: '51', kind: 'default', channel_id: '5', author: '7', timestamp: 1000 }
  assert.equal(isPollComment(text, pollMsg), true)
  assert.equal(isPollComment({ ...text, kind: undefined }, pollMsg), true)
  assert.equal(isPollComment({ ...text, timestamp: 1001 }, pollMsg), false)
  assert.equal(isPollComment({ ...text, author: '8' }, pollMsg), false)
  assert.equal(isPollComment({ ...text, channel_id: '6' }, pollMsg), false)
  assert.equal(isPollComment({ ...text, kind: 'poke' }, pollMsg), false)
  assert.equal(isPollComment(pollMsg, pollMsg), false)
  assert.equal(isPollComment(text, null), false)
})

test('each channel keeps its own newest poll, so polls sent at once in two channels each match their text', () => {
  const lastPolls = new Map()
  const pollIn = (channel, id) => ({
    id,
    kind: 'interactable',
    channel_id: channel,
    author: '7',
    timestamp: 1000
  })
  const textIn = (channel, id) => ({
    id,
    kind: 'default',
    channel_id: channel,
    author: '7',
    timestamp: 1000
  })
  rememberPoll(lastPolls, pollIn(5, '50'))
  rememberPoll(lastPolls, pollIn('6', '60'))
  assert.equal(isPollComment(textIn('5', '51'), lastPolls.get('5')), true)
  assert.equal(isPollComment(textIn(6, '61'), lastPolls.get('6')), true)
  // A newer poll in a channel takes the place of the older one there.
  rememberPoll(lastPolls, { ...pollIn('5', '52'), timestamp: 2000 })
  assert.equal(lastPolls.get('5').id, '52')
  assert.equal(lastPolls.size, 2)
})

test('only the channels with the newest polls are kept', () => {
  const lastPolls = new Map()
  for (let c = 1; c <= LAST_POLLS_MAX + 2; c++) {
    rememberPoll(lastPolls, { id: `p${c}`, channel_id: c, author: '7', timestamp: c })
  }
  assert.equal(lastPolls.size, LAST_POLLS_MAX)
  assert.equal(lastPolls.has('1'), false)
  assert.equal(lastPolls.has('2'), false)
  assert.equal(lastPolls.has(String(LAST_POLLS_MAX + 2)), true)
  // Noting a channel again makes it the newest, so it outlives the others.
  rememberPoll(lastPolls, { id: 'again', channel_id: 3, author: '7', timestamp: 99 })
  rememberPoll(lastPolls, { id: 'new', channel_id: 100, author: '7', timestamp: 100 })
  assert.equal(lastPolls.has('3'), true)
  assert.equal(lastPolls.has('4'), false)
})

test('options can be added while open, allowed and under the maximum', () => {
  const poll = pollFromApi(wire({ allow_custom_answers: true }))
  assert.equal(canAddOption(poll, false, 20), true)
  assert.equal(canAddOption(poll, true, 20), false)
  assert.equal(canAddOption(poll, false, 2), false)
  assert.equal(canAddOption({ ...poll, allowCustom: false }, false, 20), false)
})
