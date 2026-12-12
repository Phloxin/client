import { test } from 'node:test'
import assert from 'node:assert/strict'
import { isUnknownMessage } from './messageKinds.js'
import { messageKindFromApi } from './polls/model.js'

test('kinds this client draws are known', () => {
  for (const kind of [
    'default',
    'poke',
    'call_started',
    'call_ended',
    'activity',
    'interactable'
  ]) {
    assert.equal(isUnknownMessage({ kind }), false, kind)
  }
})

test('a missing kind is a plain message', () => {
  assert.equal(isUnknownMessage({}), false)
  assert.equal(isUnknownMessage(null), false)
})

test('a kind from a newer server is unknown', () => {
  assert.equal(isUnknownMessage({ kind: 'something_new' }), true)
})

test('an interactable is known as a poll, or with no payload, and unknown as anything else', () => {
  const poll = { kind: 'interactable', interactable: { type: 'poll', question: 'Lunch?' } }
  const quiz = { kind: 'interactable', interactable: { type: 'quiz', question: 'Capital?' } }
  assert.equal(isUnknownMessage(poll), false)
  assert.equal(isUnknownMessage({ kind: 'interactable' }), false)
  assert.equal(isUnknownMessage(quiz), true)
  // The feed row made from it, which keeps no payload, is unknown too.
  assert.equal(isUnknownMessage({ kind: messageKindFromApi(quiz) }), true)
  assert.equal(isUnknownMessage({ kind: messageKindFromApi(poll) }), false)
})
