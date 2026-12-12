import assert from 'node:assert/strict'
import test from 'node:test'
import {
  galleryItems,
  galleryStep,
  PRELOAD_MAX_BYTES,
  sameItems,
  shouldPreload
} from './gallery.js'

const msg = (id, attachments = [], embeds = [], extra = {}) => ({
  type: 'message',
  id,
  authorId: 7,
  ts: Number(id),
  attachments,
  embeds,
  ...extra
})
const img = (id, url = `/files/${id}.png`, size = 1000) => ({
  id,
  kind: 'image',
  name: `${id}.png`,
  url,
  size
})

test('order follows the feed, then attachments, then embeds', () => {
  const feed = [
    msg('10', [img('a1'), img('a2')], [{ image: { url: '/e/1.png' }, title: 'linked' }]),
    { type: 'system', id: 's1' },
    msg('11', [], [{ thumbnail: { url: '/e/2.png' } }]),
    msg('12', [img('a3')])
  ]
  assert.deepEqual(
    galleryItems(feed).map((it) => it.key),
    ['10:a1', '10:a2', '10:e0', '11:e0', '12:a3']
  )
  const first = galleryItems(feed)[0]
  assert.deepEqual(first, {
    messageId: '10',
    authorId: 7,
    ts: 10,
    key: '10:a1',
    url: '/files/a1.png',
    name: 'a1.png',
    size: 1000
  })
  assert.equal(galleryItems(feed)[3].name, 'image')
})

test('non-image attachments are skipped', () => {
  const feed = [
    msg('10', [
      { id: 'v', kind: 'video', url: '/v.mp4' },
      { id: 'f', kind: 'file', url: '/f.zip' },
      { id: 'au', kind: 'audio', url: '/a.ogg' },
      img('a1')
    ])
  ]
  assert.deepEqual(
    galleryItems(feed).map((it) => it.key),
    ['10:a1']
  )
})

test('an attachment an embed shows appears once, as the embed', () => {
  const feed = [
    msg('10', [img('a1', '/files/shared.png')], [{ image: { url: '/files/shared.png' } }])
  ]
  assert.deepEqual(
    galleryItems(feed).map((it) => it.key),
    ['10:e0']
  )
})

test('embed.image wins over the thumbnail; embeds that do not open are left out', () => {
  const feed = [
    msg(
      '10',
      [],
      [
        { image: { url: '/big.png' }, thumbnail: { url: '/small.png' } },
        { url: 'https://youtu.be/x', thumbnail: { url: '/yt.png' } }
      ]
    )
  ]
  const items = galleryItems(feed, { embedOpens: (em) => !em.url?.includes('youtu') })
  assert.deepEqual(
    items.map((it) => [it.key, it.url]),
    [['10:e0', '/big.png']]
  )
})

test('keys are unique and stay the same when a message is prepended', () => {
  const later = [msg('11', [img('a1'), img('a2')]), msg('12', [], [{ image: { url: '/e.png' } }])]
  const before = galleryItems(later).map((it) => it.key)
  const after = galleryItems([msg('9', [img('a1')]), ...later]).map((it) => it.key)
  assert.equal(new Set(after).size, after.length)
  assert.deepEqual(after.slice(1), before)
})

test('galleryStep moves one at a time and clamps at both ends', () => {
  const items = ['a', 'b', 'c'].map((key) => ({ key }))
  assert.equal(galleryStep(items, 'b', 1, 1), 'c')
  assert.equal(galleryStep(items, 'b', 1, -1), 'a')
  assert.equal(galleryStep(items, 'c', 2, 1), null)
  assert.equal(galleryStep(items, 'a', 0, -1), null)
  assert.equal(galleryStep(items, 'b', 1, 'first'), 'a')
  assert.equal(galleryStep(items, 'b', 1, 'last'), 'c')
  assert.equal(galleryStep(items, 'a', 0, 'first'), null)
  assert.equal(galleryStep(items, 'c', 2, 'last'), null)
})

test('galleryStep counts from the last known index when the key is gone', () => {
  // 'b' at index 1 was deleted: newer lands on what is now at 1, older on 0.
  const items = ['a', 'c', 'd'].map((key) => ({ key }))
  assert.equal(galleryStep(items, 'b', 1, 1), 'c')
  assert.equal(galleryStep(items, 'b', 1, -1), 'a')
  // A last index past the end of a shorter list is clamped.
  assert.equal(galleryStep(items, 'x', 9, 1), 'd')
  assert.equal(galleryStep(items, 'x', 9, -1), 'd')
  assert.equal(galleryStep([{ key: 'only' }], 'gone', 0, -1), 'only')
})

test('galleryStep has nothing to do in an empty list', () => {
  assert.equal(galleryStep([], 'a', 0, 1), null)
  assert.equal(galleryStep([], 'a', 0, 'first'), null)
})

test('shouldPreload at the limit, one byte over, and for an unknown size', () => {
  assert.equal(PRELOAD_MAX_BYTES, 8388608)
  assert.equal(shouldPreload(8388608), true)
  assert.equal(shouldPreload(8388609), false)
  assert.equal(shouldPreload(null), true)
  assert.equal(shouldPreload(undefined), true)
})

test('a key not in the set at all leads both ways to the first item', () => {
  const items = ['a', 'b', 'c'].map((key) => ({ key }))
  assert.equal(galleryStep(items, 'missing', 0, 1), 'a')
  assert.equal(galleryStep(items, 'missing', 0, -1), 'a')
  assert.equal(galleryStep(items, 'missing', 0, 'last'), 'c')
})

test('sameItems compares what the viewer shows, not identity', () => {
  const item = (key, extra = {}) => ({
    key,
    url: `/${key}`,
    name: key,
    author: 'x',
    ts: 1,
    size: 2,
    ...extra
  })
  const a = [item('a'), item('b')]
  assert.equal(sameItems(a, a), true)
  assert.equal(sameItems(a, [item('a'), item('b')]), true)
  assert.equal(sameItems(a, [item('a')]), false)
  assert.equal(sameItems(a, [item('a'), item('b', { author: 'y' })]), false)
  assert.equal(sameItems(a, [item('b'), item('a')]), false)
  assert.equal(sameItems(null, a), false)
  assert.equal(sameItems(null, null), true)
})
