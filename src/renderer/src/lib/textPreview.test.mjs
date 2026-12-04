import assert from 'node:assert/strict'
import test from 'node:test'

import { createPreviewCache, previewLines, readTextPrefix } from './textPreview.js'

// A response whose body arrives as the given byte chunks.
function responseOf(...chunks) {
  let cancelled = false
  const body = new ReadableStream({
    pull(controller) {
      if (chunks.length) controller.enqueue(chunks.shift())
      else controller.close()
    },
    cancel() {
      cancelled = true
    }
  })
  return { res: new Response(body), wasCancelled: () => cancelled }
}

const bytes = (text) => new TextEncoder().encode(text)

test('previewLines keeps a text of fewer than six lines whole', () => {
  assert.deepEqual(previewLines('one\ntwo'), { head: 'one\ntwo', full: 'one\ntwo', more: false })
})

test('previewLines keeps exactly six lines whole', () => {
  const six = '1\n2\n3\n4\n5\n6'
  assert.deepEqual(previewLines(six), { head: six, full: six, more: false })
})

test('previewLines clips past six lines', () => {
  const lines = previewLines('1\n2\n3\n4\n5\n6\n7\n8')
  assert.equal(lines.head, '1\n2\n3\n4\n5\n6')
  assert.equal(lines.full, '1\n2\n3\n4\n5\n6\n7\n8')
  assert.equal(lines.more, true)
})

test('previewLines does not count a final line break as another line', () => {
  assert.deepEqual(previewLines('1\n2\n3\n4\n5\n6\n'), {
    head: '1\n2\n3\n4\n5\n6',
    full: '1\n2\n3\n4\n5\n6',
    more: false
  })
})

test('previewLines reads \\r\\n line endings as one break each', () => {
  const lines = previewLines('1\r\n2\r\n3\r\n4\r\n5\r\n6\r\n7\r\n')
  assert.equal(lines.head, '1\n2\n3\n4\n5\n6')
  assert.equal(lines.full, '1\n2\n3\n4\n5\n6\n7')
  assert.equal(lines.more, true)
})

test('readTextPrefix reads a body under the limit whole', async () => {
  const { res } = responseOf(bytes('hello '), bytes('world'))
  assert.deepEqual(await readTextPrefix(res, 64), { text: 'hello world', truncated: false })
})

test('readTextPrefix stops at the limit, flags it and cancels the rest', async () => {
  const { res, wasCancelled } = responseOf(bytes('abcdef'), bytes('ghij'))
  assert.deepEqual(await readTextPrefix(res, 8), { text: 'abcdefgh', truncated: true })
  assert.equal(wasCancelled(), true)
})

test('readTextPrefix drops a multi-byte character cut at the limit, never a replacement glyph', async () => {
  // é is two bytes, so a limit of 2 cuts it in half.
  const { res } = responseOf(bytes('aé'), bytes('b'))
  const { text, truncated } = await readTextPrefix(res, 2)
  assert.equal(text, 'a')
  assert.equal(truncated, true)
  assert.equal(text.includes('�'), false)
})

test('the preview cache returns what was stored and nothing for an unknown key', () => {
  const cache = createPreviewCache(3)
  cache.set('a', { text: 'A' })
  assert.deepEqual(cache.get('a'), { text: 'A' })
  assert.equal(cache.get('b'), undefined)
})

test('the preview cache drops the oldest entry past its cap', () => {
  const cache = createPreviewCache(2)
  cache.set('a', 1)
  cache.set('b', 2)
  cache.set('c', 3)
  assert.equal(cache.get('a'), undefined)
  assert.equal(cache.get('b'), 2)
  assert.equal(cache.get('c'), 3)
})
