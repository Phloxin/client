import { test } from 'node:test'
import assert from 'node:assert/strict'
import { setServerHost } from '../serverConfig.js'
import { addOption, closePoll, listVoters, removeOption, unvote, vote } from './api.js'

const POLL = {
  generation: 4,
  question: 'Lunch?',
  answers: [
    {
      id: '10',
      text: 'Pizza',
      created_by: '1',
      is_custom: false,
      count: 1,
      voter_preview_ids: ['1']
    }
  ],
  allow_multi_answer: false,
  allow_custom_answers: true,
  anonymous: false,
  total_voters: 1,
  expires_at: 9_000,
  closed_at: null,
  my_answer_ids: ['10']
}

// Runs `fn` against a fake server answering `status` with `body`; returns what
// was asked of it and what `fn` gave back.
async function withServer(status, body, fn) {
  const original = globalThis.fetch
  const calls = []
  globalThis.fetch = (url, init = {}) => {
    calls.push({ url: String(url), method: init.method ?? 'GET', body: init.body ?? null })
    return Promise.resolve(
      new Response(JSON.stringify(body), {
        status,
        headers: { 'Content-Type': 'application/json' }
      })
    )
  }
  setServerHost('pylon.test')
  try {
    return { calls, result: await fn() }
  } finally {
    globalThis.fetch = original
  }
}

const base = 'https://pylon.test/channels/5/messages/77/poll'

test('a vote is a PUT on the option and answers with the poll model', async () => {
  const { calls, result } = await withServer(200, POLL, () => vote('5', '77', '10'))
  assert.deepEqual(calls, [{ url: `${base}/answers/10/vote`, method: 'PUT', body: null }])
  assert.equal(result.generation, 4)
  assert.deepEqual(result.myAnswerIds, ['10'])
  assert.equal(result.answers[0].text, 'Pizza')
})

test('taking a vote back is a DELETE on the same path', async () => {
  const { calls } = await withServer(200, POLL, () => unvote('5', '77', '10'))
  assert.equal(calls[0].url, `${base}/answers/10/vote`)
  assert.equal(calls[0].method, 'DELETE')
})

test('an added option posts its text, and its emoji only when it has one', async () => {
  const plain = await withServer(200, POLL, () => addOption('5', '77', { text: 'Soup' }))
  assert.equal(plain.calls[0].url, `${base}/answers`)
  assert.equal(plain.calls[0].method, 'POST')
  assert.deepEqual(JSON.parse(plain.calls[0].body), { text: 'Soup' })
  const withEmoji = await withServer(200, POLL, () =>
    addOption('5', '77', { text: 'Soup', emoji: '🍲' })
  )
  assert.deepEqual(JSON.parse(withEmoji.calls[0].body), { text: 'Soup', emoji: '🍲' })
})

test('removing an option and closing the poll', async () => {
  const removed = await withServer(200, { ...POLL, my_answer_ids: undefined }, () =>
    removeOption('5', '77', '12')
  )
  assert.deepEqual(removed.calls[0], { url: `${base}/answers/12`, method: 'DELETE', body: null })
  assert.equal(removed.result.viewerGeneration, 0)
  const closed = await withServer(200, { ...POLL, closed_at: 8_000 }, () => closePoll('5', '77'))
  assert.deepEqual(closed.calls[0], { url: `${base}/close`, method: 'POST', body: null })
  assert.equal(closed.result.closedAt, 8_000)
})

test('voters come a page at a time, after the last id seen', async () => {
  const first = await withServer(200, { user_ids: [1, '2'] }, () =>
    listVoters('5', '77', '10', { limit: 25 })
  )
  assert.equal(first.calls[0].url, `${base}/answers/10/voters?limit=25`)
  assert.deepEqual(first.result, ['1', '2'])
  const next = await withServer(200, { user_ids: [] }, () =>
    listVoters('5', '77', '10', { after: '2', limit: 25 })
  )
  assert.equal(next.calls[0].url, `${base}/answers/10/voters?limit=25&after=2`)
  assert.deepEqual(next.result, [])
})

test('a refusal throws with the server code and status', async () => {
  await assert.rejects(
    withServer(409, { code: 'poll_closed', message: 'The poll is closed' }, () =>
      vote('5', '77', '10')
    ),
    (err) =>
      err.code === 'poll_closed' && err.status === 409 && err.message === 'The poll is closed'
  )
  await assert.rejects(
    withServer(403, { code: 'forbidden', message: 'The votes on this poll are anonymous' }, () =>
      listVoters('5', '77', '10')
    ),
    (err) => err.status === 403
  )
})
