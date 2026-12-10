import assert from 'node:assert/strict'
import test from 'node:test'

import {
  channelDeleteText,
  channelNameCounter,
  checkChannelName,
  checkUserLimit,
  DEFAULT_CHANNEL_NAME_CHARS,
  MAX_USER_LIMIT,
  userLimitNote
} from './channelEdit.js'

const SELF = 1
const channel = { id: 10, name: 'General' }
const inChannel = (...ids) => ids.map((id) => ({ id, channel_id: 10 }))
const elsewhere = [
  { id: 50, channel_id: 11 },
  { id: 51, channel_id: null }
]

test('the delete text of an empty channel has no presence line', () => {
  const text = channelDeleteText(channel, elsewhere, SELF)
  assert.equal(text.title, 'Delete “General”?')
  assert.equal(
    text.body,
    'All of its messages and files are deleted for everyone. This cannot be undone.'
  )
  assert.equal(text.presence, null)
})

test('the delete text when only we are in the channel', () => {
  const text = channelDeleteText(channel, [...inChannel(SELF), ...elsewhere], SELF)
  assert.equal(text.presence, 'You are in this channel and will be disconnected from voice.')
})

test('the delete text when we and one other are in the channel', () => {
  const text = channelDeleteText(channel, inChannel(SELF, 2), SELF)
  assert.equal(
    text.presence,
    'You and 1 other person are in this channel and will be disconnected from voice.'
  )
})

test('the delete text when we and three others are in the channel', () => {
  const text = channelDeleteText(channel, inChannel(2, SELF, 3, 4), SELF)
  assert.equal(
    text.presence,
    'You and 3 others are in this channel and will be disconnected from voice.'
  )
})

test('the delete text when one other person is in the channel', () => {
  const text = channelDeleteText(channel, [...inChannel(2), ...elsewhere], SELF)
  assert.equal(text.presence, '1 person is in this channel and will be disconnected from voice.')
})

test('the delete text when four other people are in the channel', () => {
  const text = channelDeleteText(channel, inChannel(2, 3, 4, 5), SELF)
  assert.equal(text.presence, '4 people are in this channel and will be disconnected from voice.')
})

test('the delete text counts nobody as us without a self id', () => {
  const text = channelDeleteText(channel, inChannel(SELF), undefined)
  assert.equal(text.presence, '1 person is in this channel and will be disconnected from voice.')
})

test('the delete title keeps the name verbatim, quotes and emoji included', () => {
  const name = '  "Quoted" “curly” 🎮🍅 '
  assert.equal(channelDeleteText({ id: 10, name }, [], SELF).title, `Delete “${name}”?`)
})

test('an empty or blank name is required', () => {
  assert.deepEqual(checkChannelName('', 'General', 100), { error: 'Channel name is required.' })
  assert.deepEqual(checkChannelName('   ', 'General', 100), { error: 'Channel name is required.' })
})

test('a name is trimmed before it is sent', () => {
  assert.deepEqual(checkChannelName('  Lobby \t', 'General', 100), { value: 'Lobby' })
})

test('a name of exactly the limit passes, one more fails with the limit named', () => {
  assert.deepEqual(checkChannelName('x'.repeat(40), 'General', 40), { value: 'x'.repeat(40) })
  assert.deepEqual(checkChannelName('x'.repeat(41), 'General', 40), {
    error: 'Channel name is too long (max 40 characters).'
  })
})

test('a name is counted in code points, so 100 emoji pass at limit 100', () => {
  const emoji = '🎮'.repeat(100)
  assert.equal(emoji.length, 200)
  assert.deepEqual(checkChannelName(emoji, 'General', 100), { value: emoji })
  assert.ok(checkChannelName(emoji + '🎮', 'General', 100).error)
})

test('the current name, once trimmed, is unchanged; another case is a change', () => {
  assert.deepEqual(checkChannelName(' General ', 'General', 100), { unchanged: true })
  assert.deepEqual(checkChannelName('general', 'General', 100), { value: 'general' })
})

test('a missing name limit falls back to 100', () => {
  assert.equal(DEFAULT_CHANNEL_NAME_CHARS, 100)
  assert.deepEqual(checkChannelName('x'.repeat(100), 'General'), { value: 'x'.repeat(100) })
  assert.deepEqual(checkChannelName('x'.repeat(101), 'General', null), {
    error: 'Channel name is too long (max 100 characters).'
  })
})

test('the name counter is hidden until within 20 of the limit', () => {
  assert.equal(channelNameCounter('x'.repeat(79), 100), null)
  assert.deepEqual(channelNameCounter('x'.repeat(80), 100), { text: '80 / 100', over: false })
  assert.deepEqual(channelNameCounter('x'.repeat(100), 100), { text: '100 / 100', over: false })
})

test('the name counter flags a name over the limit', () => {
  assert.deepEqual(channelNameCounter('x'.repeat(101), 100), { text: '101 / 100', over: true })
})

test('the name counter counts the trimmed name in code points, with the default limit', () => {
  assert.deepEqual(channelNameCounter(`  ${'🎮'.repeat(85)}  `), { text: '85 / 100', over: false })
})

const WHOLE = { error: 'The user limit must be a whole number, 0 or more.' }

test('an empty user limit asks for a number', () => {
  assert.deepEqual(checkUserLimit('', 4), { error: 'Enter a number. 0 means unlimited.' })
  assert.deepEqual(checkUserLimit('  ', 4), { error: 'Enter a number. 0 means unlimited.' })
})

test('a user limit that is not only digits is refused', () => {
  for (const text of ['abc', '-1', '1.5', '1e3', ' 5 5 ', '+3', '１２']) {
    assert.deepEqual(checkUserLimit(text, 4), WHOLE, text)
  }
})

test('a user limit is read as a whole number', () => {
  assert.deepEqual(checkUserLimit('0', 4), { value: 0 })
  assert.deepEqual(checkUserLimit('007', 4), { value: 7 })
  assert.deepEqual(checkUserLimit(' 12 ', 4), { value: 12 })
})

test('a user limit of 999 passes, 1000 does not', () => {
  assert.deepEqual(checkUserLimit('999', 4), { value: 999 })
  assert.deepEqual(checkUserLimit('1000', 4), { error: 'The user limit can be at most 999.' })
  assert.equal(MAX_USER_LIMIT, 999)
})

test('the current user limit is unchanged, a missing one counts as 0', () => {
  assert.deepEqual(checkUserLimit('4', 4), { unchanged: true })
  assert.deepEqual(checkUserLimit('04', 4), { unchanged: true })
  assert.deepEqual(checkUserLimit('0', null), { unchanged: true })
  assert.deepEqual(checkUserLimit('0', undefined), { unchanged: true })
  assert.deepEqual(checkUserLimit('0', 0), { unchanged: true })
})

test('no limit note for an unlimited channel or a limit at or above the members', () => {
  assert.equal(userLimitNote('0', 3), null)
  assert.equal(userLimitNote('3', 3), null)
  assert.equal(userLimitNote('5', 3), null)
})

test('the limit note when the members are one above the limit', () => {
  assert.equal(
    userLimitNote('2', 3),
    '3 people are in the channel now. Nobody is removed; no one else can join until it is below the limit.'
  )
})

test('the limit note when the members are three above the limit', () => {
  assert.equal(
    userLimitNote(' 1 ', 4),
    '4 people are in the channel now. Nobody is removed; no one else can join until it is below the limit.'
  )
})

test('no limit note for input that is not a valid limit', () => {
  for (const text of ['', 'abc', '1.5', '-1']) assert.equal(userLimitNote(text, 3), null, text)
  assert.equal(userLimitNote('1000', 2000), null)
})
