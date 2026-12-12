import assert from 'node:assert/strict'
import test, { afterEach } from 'node:test'

import { setServerLimits } from './attachments.js'
import { codePointLength, messageCharLimit, messageTooLong, pasteTooLong } from './messageLength.js'

const LIMIT = 16384

afterEach(() => setServerLimits(null))

test('codePointLength counts ASCII one per character', () => {
  assert.equal(codePointLength('hello'), 5)
})

test('codePointLength counts an astral emoji as one', () => {
  assert.equal('😂'.length, 2)
  assert.equal(codePointLength('😂'), 1)
  assert.equal(codePointLength('a😂b🍅'), 4)
})

test('codePointLength of the empty string is zero', () => {
  assert.equal(codePointLength(''), 0)
})

test('messageCharLimit is the advertised limit, or null when there is none', () => {
  assert.equal(messageCharLimit(), null)
  setServerLimits({ attachment_bytes: 1 })
  assert.equal(messageCharLimit(), null)
  setServerLimits({ message_content_chars: LIMIT })
  assert.equal(messageCharLimit(), LIMIT)
})

test('a paste under the limit is not converted', () => {
  assert.equal(pasteTooLong('', 'x'.repeat(LIMIT - 1), LIMIT), false)
})

test('a paste exactly at the limit is not converted', () => {
  assert.equal(pasteTooLong('', 'x'.repeat(LIMIT), LIMIT), false)
})

test('a paste one over the limit is converted', () => {
  assert.equal(pasteTooLong('', 'x'.repeat(LIMIT + 1), LIMIT), true)
})

test('text already in the box counts toward the limit', () => {
  assert.equal(pasteTooLong('hello', 'x'.repeat(LIMIT - 5), LIMIT), false)
  assert.equal(pasteTooLong('hello', 'x'.repeat(LIMIT - 4), LIMIT), true)
})

test('the box is measured as it would be sent, trimmed', () => {
  assert.equal(pasteTooLong('  hi\n\n', 'x'.repeat(LIMIT - 2), LIMIT), false)
})

test('a paste counts code points, so emoji up to the limit are not converted', () => {
  assert.equal(pasteTooLong('', '😂'.repeat(LIMIT), LIMIT), false)
})

test('without a limit a paste is never converted', () => {
  assert.equal(pasteTooLong('', 'x'.repeat(10 * LIMIT), null), false)
  assert.equal(pasteTooLong('', 'x'.repeat(10 * LIMIT), undefined), false)
})

test('messageTooLong names both numbers when the text is over the limit', () => {
  assert.equal(
    messageTooLong('x'.repeat(17201), LIMIT),
    'Message is 17,201 characters; the limit is 16,384.'
  )
})

test('messageTooLong passes text at the limit, and everything without a limit', () => {
  assert.equal(messageTooLong('x'.repeat(LIMIT), LIMIT), null)
  assert.equal(messageTooLong('😂'.repeat(LIMIT), LIMIT), null)
  assert.equal(messageTooLong('x'.repeat(10 * LIMIT), null), null)
})
