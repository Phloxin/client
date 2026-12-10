import assert from 'node:assert/strict'
import test, { beforeEach } from 'node:test'

import {
  attachmentDescriptionError,
  attachmentNameError,
  attachmentUsage,
  fitAttachments,
  formatBytes,
  moveAttachment,
  previewKind,
  setServerLimits,
  splitFileName
} from './attachments.js'

const MB = 1024 * 1024
// Today's advertised values (GET /server `limits`).
const MAX_ATTACHMENT_BYTES = 25 * MB
const MAX_MESSAGE_UPLOAD_BYTES = 100 * MB
const MAX_ATTACHMENTS_PER_MESSAGE = 10
const MAX_FILENAME_CHARS = 256
const MAX_DESCRIPTION_CHARS = 512

beforeEach(() =>
  setServerLimits({
    attachment_bytes: MAX_ATTACHMENT_BYTES,
    message_upload_bytes: MAX_MESSAGE_UPLOAD_BYTES,
    attachments_per_message: MAX_ATTACHMENTS_PER_MESSAGE,
    attachment_filename_chars: MAX_FILENAME_CHARS,
    attachment_description_chars: MAX_DESCRIPTION_CHARS
  })
)
const file = (name, size) => ({ name, size })
const pending = (...sizes) => sizes.map((size, i) => ({ file: file(`p${i}`, size) }))

test('formatBytes picks a readable unit', () => {
  assert.equal(formatBytes(512), '512 B')
  assert.equal(formatBytes(1536), '1.5 KB')
  assert.equal(formatBytes(25 * MB), '25.0 MB')
  assert.equal(formatBytes(151.9 * MB), '152 MB')
  assert.equal(formatBytes(undefined), '')
})

test('fitAttachments rejects a file over the per-file limit', () => {
  const big = file('archive.zip', 151.9 * MB)
  const { accepted, rejected } = fitAttachments([], [big])
  assert.deepEqual(accepted, [])
  assert.equal(rejected.length, 1)
  assert.match(rejected[0].reason, /archive\.zip is 152 MB; files can be at most 25\.0 MB/)
})

test('fitAttachments accepts a file exactly at the per-file limit', () => {
  const edge = file('edge.bin', MAX_ATTACHMENT_BYTES)
  assert.deepEqual(fitAttachments([], [edge]).accepted, [edge])
})

test('fitAttachments counts pending attachments toward the message total', () => {
  const sizes = Array(4).fill(MAX_ATTACHMENT_BYTES)
  const { accepted, rejected } = fitAttachments(pending(...sizes), [file('one-more', 1)])
  assert.equal(4 * MAX_ATTACHMENT_BYTES, MAX_MESSAGE_UPLOAD_BYTES)
  assert.deepEqual(accepted, [])
  assert.match(rejected[0].reason, /upload limit/)
})

test('fitAttachments caps the file count and keeps what fits', () => {
  const existing = pending(...Array(MAX_ATTACHMENTS_PER_MESSAGE - 1).fill(1))
  const { accepted, rejected } = fitAttachments(existing, [file('a', 1), file('b', 1)])
  assert.deepEqual(
    accepted.map((f) => f.name),
    ['a']
  )
  assert.equal(rejected[0].file.name, 'b')
})

test('previewKind recognises markdown and text by extension or type', () => {
  assert.equal(previewKind('README.md', 'application/octet-stream'), 'markdown')
  assert.equal(previewKind('notes', 'text/markdown; charset=utf-8'), 'markdown')
  assert.equal(previewKind('notes.TXT', ''), 'text')
  assert.equal(previewKind('main.rs', 'application/octet-stream'), 'text')
  assert.equal(previewKind('data', 'application/json'), 'text')
  assert.equal(previewKind('archive.zip', 'application/zip'), null)
  assert.equal(previewKind('photo.png', 'image/png'), null)
})

test('splitFileName keeps only the last extension', () => {
  assert.deepEqual(splitFileName('a.tar.gz'), { base: 'a.tar', ext: '.gz' })
  assert.deepEqual(splitFileName('photo.png'), { base: 'photo', ext: '.png' })
})

test('splitFileName treats a hidden file as all name', () => {
  assert.deepEqual(splitFileName('.env'), { base: '.env', ext: '' })
})

test('splitFileName gives no extension without a dot or after a trailing dot', () => {
  assert.deepEqual(splitFileName('noext'), { base: 'noext', ext: '' })
  assert.deepEqual(splitFileName('trailing.'), { base: 'trailing.', ext: '' })
})

// Each emoji is one character to the server but two UTF-16 units in JS.
const emojiName = (chars) => '😀'.repeat(chars - 4) + '.png'

test('attachmentNameError accepts a name exactly at the limit counted in characters', () => {
  const name = emojiName(MAX_FILENAME_CHARS)
  assert.ok(name.length > MAX_FILENAME_CHARS)
  assert.equal(attachmentNameError(name), null)
})

test('attachmentNameError rejects a name one character past the limit', () => {
  assert.match(attachmentNameError(emojiName(MAX_FILENAME_CHARS + 1)), /at most 256 characters/)
})

test('attachmentNameError trims before checking', () => {
  assert.equal(attachmentNameError(`  ${emojiName(MAX_FILENAME_CHARS)}  `), null)
  assert.match(attachmentNameError('   '), /needs a name/)
  assert.match(attachmentNameError(''), /needs a name/)
})

test('attachmentDescriptionError allows empty and caps the length in characters', () => {
  assert.equal(attachmentDescriptionError(''), null)
  assert.equal(attachmentDescriptionError('é'.repeat(MAX_DESCRIPTION_CHARS)), null)
  assert.equal(attachmentDescriptionError('😀'.repeat(MAX_DESCRIPTION_CHARS)), null)
  assert.match(
    attachmentDescriptionError('😀'.repeat(MAX_DESCRIPTION_CHARS + 1)),
    /at most 512 characters/
  )
})

test('the name and description checks need server limits', () => {
  setServerLimits(null)
  assert.throws(() => attachmentNameError('a.png'), /not connected/)
  assert.throws(() => attachmentDescriptionError(''), /not connected/)
  assert.throws(() => attachmentUsage([]), /not connected/)
})

test('attachmentUsage totals the pending files against the message limits', () => {
  assert.deepEqual(attachmentUsage(pending(3 * MB, 1024, 0)), {
    count: 3,
    maxCount: MAX_ATTACHMENTS_PER_MESSAGE,
    bytes: 3 * MB + 1024,
    maxBytes: MAX_MESSAGE_UPLOAD_BYTES
  })
  assert.deepEqual(attachmentUsage([]), {
    count: 0,
    maxCount: MAX_ATTACHMENTS_PER_MESSAGE,
    bytes: 0,
    maxBytes: MAX_MESSAGE_UPLOAD_BYTES
  })
})

const list = (...ids) => ids.map((id) => ({ id }))
const ids = (entries) => entries.map((a) => a.id)

test('moveAttachment returns the same array when the entry stays put', () => {
  const entries = list('a', 'b', 'c')
  assert.equal(moveAttachment(entries, 'b', 1), entries)
})

test('moveAttachment moves an entry to either end', () => {
  const entries = list('a', 'b', 'c')
  assert.deepEqual(ids(moveAttachment(entries, 'b', 0)), ['b', 'a', 'c'])
  assert.deepEqual(ids(moveAttachment(entries, 'a', 2)), ['b', 'c', 'a'])
  assert.deepEqual(ids(moveAttachment(entries, 'c', 0)), ['c', 'a', 'b'])
  assert.deepEqual(ids(entries), ['a', 'b', 'c'])
})

test('moveAttachment clamps an index past either end', () => {
  const entries = list('a', 'b', 'c')
  assert.deepEqual(ids(moveAttachment(entries, 'a', 9)), ['b', 'c', 'a'])
  assert.deepEqual(ids(moveAttachment(entries, 'c', -1)), ['c', 'a', 'b'])
  assert.equal(moveAttachment(entries, 'c', 9), entries)
})

test('moveAttachment returns the same array for an unknown id', () => {
  const entries = list('a', 'b')
  assert.equal(moveAttachment(entries, 'zzz', 0), entries)
})
