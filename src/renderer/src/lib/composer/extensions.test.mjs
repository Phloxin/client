import assert from 'node:assert/strict'
import { readdirSync, readFileSync } from 'node:fs'
import test from 'node:test'

import { getSchema } from '@tiptap/core'

import { composerExtensions } from './extensions.js'
import { findMentionMatch, MENTION_SUGGESTION } from './mentionQuery.js'
import { composerSchema } from './schema.js'
import { fromWire } from './wire.js'

const mentionOf = (extensions) => extensions.find((e) => e.name === 'mention')

test('the extension list: the four nodes, the shared keys, the document rules and the markdown styling, nothing else', () => {
  assert.deepEqual(
    composerExtensions().map((e) => e.name),
    [
      'doc',
      'paragraph',
      'text',
      'mention',
      'composerKeys',
      'composerRules',
      'composerMarkdownStyle'
    ]
  )
})

test('schema: doc of paragraphs, inline text and mention, no marks', () => {
  assert.deepEqual(Object.keys(composerSchema.nodes).sort(), [
    'doc',
    'mention',
    'paragraph',
    'text'
  ])
  assert.deepEqual(Object.keys(composerSchema.marks), [])
  const { doc, paragraph, mention } = composerSchema.nodes
  assert.equal(doc.spec.content, 'block+')
  assert.equal(paragraph.spec.content, 'inline*')
  assert.equal(paragraph.isTextblock, true)
  assert.equal(mention.isInline, true)
  assert.equal(mention.isAtom, true)
  assert.equal(mention.isLeaf, true)
})

test('schema: a mention has id, label and trigger attrs, all defaulted', () => {
  const node = composerSchema.nodes.mention.create()
  assert.deepEqual({ ...node.attrs }, { id: null, label: null, mentionSuggestionChar: '@' })
})

test('the stock Mention Backspace removes the whole mention, never leaves its @', () => {
  assert.equal(mentionOf(composerExtensions()).options.deleteTriggerWithBackspace, true)
})

test('a box’s own Mention options are kept, but cannot override the shared rules', () => {
  const items = () => []
  const ext = mentionOf(
    composerExtensions({
      mention: {
        HTMLAttributes: { class: 'pill' },
        deleteTriggerWithBackspace: false,
        suggestion: { items, char: '#', findSuggestionMatch: () => null }
      }
    })
  )
  assert.deepEqual(ext.options.HTMLAttributes, { class: 'pill' })
  assert.equal(ext.options.suggestion.items, items)
  assert.equal(ext.options.deleteTriggerWithBackspace, true)
  assert.equal(ext.options.suggestion.char, MENTION_SUGGESTION.char)
  assert.equal(ext.options.suggestion.findSuggestionMatch, findMentionMatch)
})

test('the IME hold predicate reaches the document rules', () => {
  const hold = () => true
  const rules = composerExtensions({ holdNormalForm: hold }).find((e) => e.name === 'composerRules')
  assert.equal(rules.options.holdNormalForm, hold)
  const plain = composerExtensions().find((e) => e.name === 'composerRules')
  assert.equal(plain.options.holdNormalForm, undefined)
})

test('a box’s own Mention options do not change the schema', () => {
  const other = getSchema(
    composerExtensions({ mention: { HTMLAttributes: { class: 'pill' }, suggestion: {} } })
  )
  for (const name of Object.keys(composerSchema.nodes)) {
    assert.equal(other.nodes[name].spec.content, composerSchema.nodes[name].spec.content, name)
    assert.deepEqual(
      Object.keys(other.nodes[name].spec.attrs || {}),
      Object.keys(composerSchema.nodes[name].spec.attrs || {}),
      name
    )
  }
  // A document built for another schema instance belongs to that instance.
  const d = fromWire('a <@1>', other)
  assert.equal(d.type.schema, other)
  assert.equal(d.firstChild.lastChild.type, other.nodes.mention)
})

test('nothing in lib/composer needs a DOM or reaches ProseMirror around @tiptap/pm', () => {
  const dir = new URL('.', import.meta.url)
  const files = readdirSync(dir).filter((f) => /\.(m?js|jsx)$/.test(f))
  assert.ok(files.length > 0)
  const banned = [
    /^@tiptap\/react$/,
    /^@tiptap\/starter-kit$/,
    /^react(-dom)?(\/|$)/,
    /^jsdom$/,
    /^prosemirror-/
  ]
  // The view package only for its decoration classes, which load and work
  // without a DOM (these tests use them); never the view itself.
  const fromView = new Set(['Decoration', 'DecorationSet'])
  for (const file of files) {
    const source = readFileSync(new URL(file, dir), 'utf8')
    for (const [, clause, spec] of source.matchAll(
      /(?:^|\n)\s*import\s([^'"]*)['"]([^'"]+)['"]/g
    )) {
      for (const re of banned) assert.doesNotMatch(spec, re, `${file} imports ${spec}`)
      if (spec === '@tiptap/pm/view') {
        const names =
          clause
            .match(/\{([^}]*)\}/)?.[1]
            .split(',')
            .map((n) => n.trim()) || []
        assert.ok(
          names.length && names.every((n) => fromView.has(n)) && !/\*|^\s*\w/.test(clause),
          `${file} imports ${clause.trim()} from ${spec}`
        )
      }
    }
  }
})
