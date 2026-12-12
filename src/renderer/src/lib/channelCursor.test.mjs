import assert from 'node:assert/strict'
import test from 'node:test'

import {
  createdFold,
  deletedFold,
  foldChannels,
  foldPending,
  isChannelUnread,
  mergeChannelUpserts,
  newerMessageId
} from './channelCursor.js'

// The socket handler in miniature: channel events wait in `pending` until
// `flush`, message events apply at once to the list and the batch.
function handler(channels = []) {
  let list = channels
  let pending = new Map()
  const fold = (channelId, f) => {
    foldPending(pending, channelId, f)
    list = foldChannels(list, channelId, f)
  }
  return {
    channelEvent: (data) => pending.set(data.id, { ...pending.get(data.id), ...data }),
    messageCreated: (channelId, id) => fold(channelId, createdFold(id)),
    messageDeleted: (channelId, lastMessageId) => fold(channelId, deletedFold(lastMessageId)),
    flush: () => {
      list = mergeChannelUpserts(list, pending)
      pending = new Map()
    },
    channel: (id) => list.find((c) => c.id === id)
  }
}

test('newerMessageId picks the newer id and treats null as no messages', () => {
  assert.equal(newerMessageId(null, null), null)
  assert.equal(newerMessageId(null, '5'), '5')
  assert.equal(newerMessageId('5', null), '5')
  assert.equal(newerMessageId('9', '10'), '10')
  assert.equal(newerMessageId('10', '9'), '10')
  const older = '123456789012345678'
  const newer = '123456789012345679'
  assert.equal(newerMessageId(older, newer), newer)
  assert.equal(newerMessageId(newer, older), newer)
})

test('a batched channel update does not undo a message that arrived after it', () => {
  const h = handler([{ id: 'c', name: 'general', last_message_id: '5' }])
  h.channelEvent({ id: 'c', name: 'renamed', last_message_id: '5' })
  h.messageCreated('c', '6')
  assert.equal(h.channel('c').last_message_id, '6')
  h.flush()
  assert.equal(h.channel('c').last_message_id, '6')
  assert.equal(h.channel('c').name, 'renamed')
})

test('a message right behind ChannelCreated lands on the new channel', () => {
  const h = handler([])
  h.channelEvent({ id: 'dm', type: 'dm', last_message_id: null })
  h.messageCreated('dm', '7')
  assert.equal(h.channel('dm'), undefined)
  h.flush()
  assert.equal(h.channel('dm').last_message_id, '7')
})

test('a batched channel update does not bring back a deleted message', () => {
  const h = handler([{ id: 'c', last_message_id: '6' }])
  h.channelEvent({ id: 'c', name: 'renamed', last_message_id: '6' })
  h.messageDeleted('c', '5')
  h.flush()
  assert.equal(h.channel('c').last_message_id, '5')
})

test('a channel update sent after the message events still wins', () => {
  const h = handler([{ id: 'c', last_message_id: '5' }])
  h.messageCreated('c', '6')
  h.messageCreated('c', '7')
  // Channel events are applied as sent, so the later event decides even when
  // its id is older.
  h.channelEvent({ id: 'c', name: 'renamed', last_message_id: '6' })
  h.flush()
  assert.equal(h.channel('c').last_message_id, '6')
  assert.equal(h.channel('c').name, 'renamed')
})

test('two sends that arrive newest first keep the newest', () => {
  const h = handler([{ id: 'c', last_message_id: '5' }])
  h.channelEvent({ id: 'c', name: 'renamed', last_message_id: '5' })
  h.messageCreated('c', '7')
  h.messageCreated('c', '6')
  assert.equal(h.channel('c').last_message_id, '7')
  h.flush()
  assert.equal(h.channel('c').last_message_id, '7')
})

test('deleting the only message leaves null', () => {
  const h = handler([{ id: 'c', last_message_id: '5' }])
  h.channelEvent({ id: 'c', name: 'renamed', last_message_id: '5' })
  h.messageDeleted('c', null)
  assert.equal(h.channel('c').last_message_id, null)
  h.flush()
  assert.equal(h.channel('c').last_message_id, null)
})

test('mergeChannelUpserts updates known channels in place and appends new ones', () => {
  const channels = [
    { id: 'a', name: 'A', last_message_id: '1' },
    { id: 'b', name: 'B', last_message_id: '2' }
  ]
  const pending = new Map([
    ['c', { id: 'c', name: 'C' }],
    ['a', { id: 'a', name: 'A2' }]
  ])
  assert.deepEqual(mergeChannelUpserts(channels, pending), [
    { id: 'a', name: 'A2', last_message_id: '1' },
    { id: 'b', name: 'B', last_message_id: '2' },
    { id: 'c', name: 'C' }
  ])
  assert.equal(channels[0].name, 'A')
  assert.deepEqual(mergeChannelUpserts(channels, new Map([['b', { id: 'b', name: 'B2' }]])), [
    { id: 'a', name: 'A', last_message_id: '1' },
    { id: 'b', name: 'B2', last_message_id: '2' }
  ])
})

test('isChannelUnread means a newer message than the acknowledged one', () => {
  assert.equal(isChannelUnread(null, null), false)
  assert.equal(isChannelUnread('5', null), true)
  assert.equal(isChannelUnread(null, '5'), false)
  assert.equal(isChannelUnread('5', '5'), false)
  assert.equal(isChannelUnread('6', '5'), true)
  assert.equal(isChannelUnread('5', '6'), false)
  assert.equal(isChannelUnread('10', '9'), true)
})
