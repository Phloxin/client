import assert from 'node:assert/strict'
import test from 'node:test'

import { AllSelection, TextSelection } from '@tiptap/pm/state'

import {
  deleteMentionBackward,
  deleteMentionForward,
  FORMAT_MARKERS,
  insertMention,
  insertText,
  plainTextSlice,
  splitLine,
  toggleMarker
} from './commands.js'
import { mentionMatches } from './mentionQuery.js'
import {
  applies,
  mentionIds,
  run,
  schema,
  show,
  stateFrom,
  tick,
  type,
  undoOnce
} from './testkit.mjs'
import { EVERYONE_ID, fromWire, toWire } from './wire.js'

// The typed `@query` before the caret, found by hand so these tests do not
// depend on the suggestion matcher.
function typedQuery(state) {
  const { $from } = state.selection
  const before = $from.parent.textBetween(0, $from.parentOffset, '', '\ufffc')
  const at = before.lastIndexOf('@')
  assert.notEqual(at, -1, 'no @ before the caret')
  return { from: $from.start() + at, to: $from.pos }
}

function pick(state, id) {
  return run(state, insertMention(typedQuery(state), id))
}

function selectAll(state) {
  return state.apply(state.tr.setSelection(new AllSelection(state.doc)))
}

const graphemes = (s) => [...new Intl.Segmenter(undefined, { granularity: 'grapheme' }).segment(s)]

// ── Mention insert ──────────────────────────────────────────────────────────

test('a picked mention replaces exactly the @query and adds one trailing space', () => {
  const next = pick(stateFrom('hi @bo‸'), '7')
  assert.equal(show(next), 'hi <@7> ‸')
  assert.deepEqual(mentionIds(next.doc), ['7'])
})

test('a space that already follows the query is kept, not swallowed', () => {
  assert.equal(show(pick(stateFrom('@bo‸ world'), '7')), '<@7> ‸ world')
})

test('with the caret mid-word, only the part before the caret is replaced', () => {
  assert.equal(show(pick(stateFrom('x @bo‸b y'), '7')), 'x <@7> ‸b y')
})

test('a mention insert is one undo step, apart from the typing before it', () => {
  let state = stateFrom('hi ‸', { undoable: true })
  state = type(state, '@bo')
  state = pick(state, '7')
  assert.equal(show(state), 'hi <@7> ‸')
  const undone = undoOnce(state)
  assert.equal(show(undone), 'hi @bo‸')
  assert.equal(show(undoOnce(undone)), 'hi ‸')
})

test('typing right after an insert is not part of its undo step', () => {
  const picked = pick(type(stateFrom('hi ‸', { undoable: true }), '@bo'), '7')
  const typed = type(picked, 'yo')
  assert.equal(show(undoOnce(typed)), 'hi <@7> ‸')
  assert.equal(show(undoOnce(undoOnce(typed))), 'hi @bo‸')
  const emoji = run(stateFrom('‸', { undoable: true }), insertText('🎉'))
  assert.equal(show(undoOnce(type(emoji, 'yo'))), '🎉‸')
  const bold = run(stateFrom('«a»', { undoable: true }), toggleMarker('**'))
  assert.equal(toWire(undoOnce(type(bold, 'b')).doc), '**a**')
})

test('without the isolation plugin, typing after an insert joins its undo step', () => {
  // Shows what the plugin is for: closeHistory alone only separates the edit
  // from what came before it.
  const picked = pick(type(stateFrom('hi ‸', { undoable: true, rules: false }), '@bo'), '7')
  assert.equal(show(undoOnce(type(picked, 'yo'))), 'hi @bo‸')
})

test('a mention cannot be inserted over a range that spans lines', () => {
  const state = stateFrom('a @b\nc‸')
  const from = 3
  assert.equal(applies(state, insertMention({ from, to: state.selection.from }, '7')), false)
})

test('a picked id is stored as a string', () => {
  const next = run(stateFrom('@a‸'), insertMention({ from: 1, to: 3 }, 12))
  assert.deepEqual(mentionIds(next.doc), ['12'])
  assert.equal(toWire(next.doc), '<@12> ')
})

test('names that prefix each other keep their own ids', () => {
  const roster = [
    { id: '1', name: 'tim' },
    { id: '2', name: 'timothy' }
  ]
  assert.deepEqual(
    mentionMatches('tim', roster).map((c) => c.id),
    ['1', '2']
  )
  let state = type(stateFrom('‸'), '@tim')
  state = pick(state, mentionMatches('tim', roster)[1].id)
  state = type(state, 'and ')
  state = type(state, '@tim')
  state = pick(state, mentionMatches('tim', roster)[0].id)
  assert.equal(toWire(state.doc), '<@2> and <@1> ')
  assert.deepEqual(mentionIds(fromWire(toWire(state.doc), schema)), ['2', '1'])
})

test('typed-out names are never matched against the roster', () => {
  // The old encodeMentions turned "@timothy" into tim's id when only tim existed.
  const state = type(stateFrom('‸'), '@timothy @tim')
  assert.equal(toWire(state.doc), '@timothy @tim')
  assert.deepEqual(mentionIds(state.doc), [])
})

test('two roster entries with the same name: the picked one’s id is sent', () => {
  const roster = [
    { id: '10', name: 'sam' },
    { id: '11', name: 'sam' }
  ]
  const matches = mentionMatches('sa', roster)
  assert.deepEqual(
    matches.map((c) => c.id),
    ['10', '11']
  )
  const state = pick(type(stateFrom('‸'), '@sa'), matches[1].id)
  assert.equal(toWire(state.doc), '<@11> ')
})

test('names with regex characters or spaces mention by id', () => {
  const roster = [
    { id: '1', name: 'a.b' },
    { id: '2', name: 'c++' },
    { id: '3', name: 'Mary Ann' },
    { id: '4', name: '(x)|[y]$\\' }
  ]
  for (const [query, id] of [
    ['a', '1'],
    ['c', '2'],
    ['Mary', '3'],
    ['x', '4']
  ]) {
    const match = mentionMatches(query, roster).find((c) => c.id === id)
    assert.ok(match, `${query} finds ${id}`)
    const state = pick(type(stateFrom('hey ‸'), `@${query}`), match.id)
    assert.equal(toWire(state.doc), `hey <@${id}> `)
  }
})

test('those names typed out stay plain text', () => {
  const text = '@a.b @c++ @Mary Ann @(x)|[y]$\\'
  const state = type(stateFrom('‸'), text)
  assert.equal(toWire(state.doc), text)
  assert.deepEqual(mentionIds(state.doc), [])
})

test('typed @bob that is not picked sends as @bob', () => {
  const state = type(stateFrom('‸'), 'hi @bob ')
  assert.equal(toWire(state.doc), 'hi @bob ')
  assert.deepEqual(mentionIds(state.doc), [])
  assert.doesNotMatch(toWire(state.doc), /<@/)
})

test('a picked @everyone is the everyone node and sends as @everyone', () => {
  const state = pick(type(stateFrom('‸'), '@ev'), EVERYONE_ID)
  assert.equal(show(state), '@everyone ‸')
  assert.deepEqual(mentionIds(state.doc), [EVERYONE_ID])
  assert.ok(fromWire(toWire(state.doc), schema).eq(state.doc))
})

test('two mentions picked one after the other keep their own ids', () => {
  let state = pick(type(stateFrom('‸'), '@a'), '1')
  state = type(state, '@b')
  state = pick(state, '2')
  assert.equal(show(state), '<@1> <@2> ‸')
})

// ── Deleting a mention ──────────────────────────────────────────────────────

test('one Backspace after a mention removes all of it; one undo brings it back whole', () => {
  const state = stateFrom('a <@1>‸ b', { undoable: true })
  const deleted = run(state, deleteMentionBackward)
  assert.equal(show(deleted), 'a ‸ b')
  const undone = undoOnce(deleted)
  assert.ok(undone.doc.eq(state.doc))
  assert.equal(show(undone), 'a <@1>‸ b')
})

test('one Delete before a mention removes all of it; one undo brings it back whole', () => {
  const state = stateFrom('a ‸<@1> b', { undoable: true })
  const deleted = run(state, deleteMentionForward)
  assert.equal(show(deleted), 'a ‸ b')
  assert.ok(undoOnce(deleted).doc.eq(state.doc))
})

test('the everyone node deletes the same way', () => {
  const state = stateFrom('@everyone‸ x', { undoable: true })
  const deleted = run(state, deleteMentionBackward)
  assert.equal(show(deleted), '‸ x')
  assert.ok(undoOnce(deleted).doc.eq(state.doc))
})

test('a mention alone on its line leaves the line, empty, when deleted', () => {
  assert.equal(show(run(stateFrom('a\n<@1>‸\nb'), deleteMentionBackward)), 'a\n‸\nb')
  assert.equal(show(run(stateFrom('a\n‸<@1>\nb'), deleteMentionForward)), 'a\n‸\nb')
})

test('two mentions side by side: one Backspace takes only the nearer one', () => {
  assert.equal(show(run(stateFrom('<@1><@2>‸'), deleteMentionBackward)), '<@1>‸')
  assert.equal(show(run(stateFrom('‸<@1><@2>'), deleteMentionForward)), '‸<@2>')
})

test('away from a mention the delete commands leave the key alone', () => {
  for (const marked of ['a <@1> ‸b', 'a‸ <@1>', '<@1>\n‸b', '‸', 'x‸']) {
    assert.equal(applies(stateFrom(marked), deleteMentionBackward), false, marked)
  }
  for (const marked of ['a ‸ <@1>', 'a <@1>‸', 'b‸\n<@1>', '‸', '‸x']) {
    assert.equal(applies(stateFrom(marked), deleteMentionForward), false, marked)
  }
  // A selection is deleted by the normal key handling, not these.
  assert.equal(applies(stateFrom('«a <@1>»'), deleteMentionBackward), false)
  assert.equal(applies(stateFrom('«<@1> a»'), deleteMentionForward), false)
})

const backspaceChar = (state) =>
  state.apply(state.tr.delete(state.selection.from - 1, state.selection.from).setTime(tick()))

test('Backspace over the trailing space, then the mention: one undo brings both back', () => {
  const state = stateFrom('<@5> ‸', { undoable: true })
  const deleted = run(backspaceChar(state), deleteMentionBackward)
  assert.equal(show(deleted), '‸')
  const undone = undoOnce(deleted)
  assert.ok(undone.doc.eq(state.doc))
  assert.equal(show(undone), '<@5> ‸')
})

test('deleting a just-picked mention, one undo brings the mention back', () => {
  const picked = pick(type(stateFrom('‸', { undoable: true }), '@al'), '5')
  const deleted = run(backspaceChar(picked), deleteMentionBackward)
  assert.equal(show(deleted), '‸')
  assert.equal(show(undoOnce(deleted)), '<@5> ‸')
})

// ── Inserting text: emoji, imperative insertText, paste ─────────────────────

test('an emoji insert is one undo step, apart from the typing before it', () => {
  let state = stateFrom('‸', { undoable: true })
  state = type(state, 'hi ')
  state = run(state, insertText('🎉'))
  assert.equal(show(state), 'hi 🎉‸')
  const undone = undoOnce(state)
  assert.equal(show(undone), 'hi ‸')
})

test('multi-code-point emoji insert as one grapheme with the caret after it', () => {
  for (const e of ['👨‍👩‍👧‍👦', '🏳️‍🌈', '🇯🇵', '👍🏽', '🧑🏿‍🚀', '1️⃣', '🫱🏼‍🫲🏿']) {
    const state = stateFrom('a ‸ b', { undoable: true })
    const next = run(state, insertText(e))
    assert.equal(show(next), `a ${e}‸ b`, e)
    const line = next.doc.firstChild.textContent
    assert.equal(graphemes(line).filter((g) => g.segment === e).length, 1, e)
    assert.ok(fromWire(toWire(next.doc), schema).eq(next.doc), e)
    assert.ok(undoOnce(next).doc.eq(state.doc), e)
  }
})

test('an emoji keeps its code points through format toggles and mention inserts beside it', () => {
  const e = '👨‍👩‍👧‍👦'
  const wrapped = run(stateFrom(`«${e}»`), toggleMarker('**'))
  assert.equal(show(wrapped), `**«${e}»**`)
  assert.equal(show(run(wrapped, toggleMarker('**'))), `«${e}»`)
  const mentioned = pick(stateFrom(`${e} @a‸${e}`), '1')
  assert.equal(toWire(mentioned.doc), `${e} <@1> ${e}`)
})

test('insertText replaces the selection, a mention inside it included', () => {
  assert.equal(show(run(stateFrom('a«b <@1> c»d'), insertText('X'))), 'aX‸d')
  assert.equal(show(run(selectAll(stateFrom('a\n<@1>\nb')), insertText('X'))), 'X‸')
})

test('insertText with nothing to insert does not apply', () => {
  assert.equal(applies(stateFrom('a‸'), insertText('')), false)
})

const paste = (state, text) => run(state, insertText(text))

test('a paste of more lines than the 10-line cap keeps every line', () => {
  const lines = Array.from({ length: 40 }, (_, i) => `line ${i + 1}`)
  for (const text of [lines.join('\n'), `${lines.join('\n')}\n`, `${lines.join('\n')}\n\n`]) {
    const next = paste(stateFrom('‸'), text)
    assert.equal(toWire(next.doc), text)
    assert.equal(next.doc.childCount, text.split('\n').length)
    assert.equal(show(next), `${text}‸`)
  }
})

test('a paste with \\r\\n endings becomes \\n lines and keeps blank lines', () => {
  const text = 'one\r\ntwo\r\n\r\nfour\r\n'
  const next = paste(stateFrom('‸'), text)
  assert.equal(toWire(next.doc), 'one\ntwo\n\nfour\n')
  assert.equal(next.doc.childCount, 5)
  assert.doesNotMatch(toWire(next.doc), /\r/)
})

test('blank lines in a paste are kept, not collapsed', () => {
  const slice = plainTextSlice('a\n\n\nb', schema)
  assert.equal(slice.content.childCount, 4)
  assert.equal(toWire(paste(stateFrom('‸'), 'a\n\n\nb').doc), 'a\n\n\nb')
})

test('tabs in a paste stay tab characters', () => {
  const text = '\tindented\n\t\tdeeper\tand\tinner\t'
  assert.equal(toWire(paste(stateFrom('‸'), text).doc), text)
})

test('one very long unbroken line is one line, intact', () => {
  const text = 'x'.repeat(50_000)
  const next = paste(stateFrom('a‸b'), text)
  assert.equal(next.doc.childCount, 1)
  assert.equal(toWire(next.doc), `a${text}b`)
})

test('a multi-line paste inside a line joins its first and last lines to it', () => {
  assert.equal(show(paste(stateFrom('ab‸cd'), 'x\ny')), 'abx\ny‸cd')
  assert.equal(show(paste(stateFrom('ab‸cd'), 'x\n')), 'abx\n‸cd')
  assert.equal(show(paste(stateFrom('ab‸cd'), '\nx')), 'ab\nx‸cd')
  assert.equal(show(paste(stateFrom('<@1>‸<@2>'), 'x\ny')), '<@1>x\ny‸<@2>')
})

test('a paste over a selection that spans lines and a mention replaces it, one undo step', () => {
  const state = stateFrom('a«b\n<@1>\nc»d', { undoable: true })
  const next = paste(state, 'X\nY\n')
  assert.equal(show(next), 'aX\nY\n‸d')
  assert.ok(undoOnce(next).doc.eq(state.doc))
})

// ── Format toggles ──────────────────────────────────────────────────────────

test('wrap the selection; the selection stays on the text', () => {
  assert.equal(show(run(stateFrom('a «bc» d'), toggleMarker('**'))), 'a **«bc»** d')
})

test('unwrap when the marker is already directly outside both ends', () => {
  assert.equal(show(run(stateFrom('a **«bc»** d'), toggleMarker('**'))), 'a «bc» d')
})

test('wrap then unwrap gives back the same document and selection', () => {
  for (const marker of Object.values(FORMAT_MARKERS)) {
    const state = stateFrom('x «hello» y')
    const back = run(run(state, toggleMarker(marker)), toggleMarker(marker))
    assert.ok(back.doc.eq(state.doc), marker)
    assert.equal(show(back), 'x «hello» y', marker)
  }
})

test('each marker wraps as itself', () => {
  assert.deepEqual(FORMAT_MARKERS, {
    bold: '**',
    italic: '*',
    underline: '__',
    code: '`',
    strike: '~~'
  })
  for (const marker of Object.values(FORMAT_MARKERS)) {
    assert.equal(show(run(stateFrom('«t»'), toggleMarker(marker))), `${marker}«t»${marker}`)
  }
})

test('an empty selection inserts a marker pair with the caret inside, and toggles back', () => {
  const wrapped = run(stateFrom('a‸'), toggleMarker('**'))
  assert.equal(show(wrapped), 'a**‸**')
  assert.equal(show(run(wrapped, toggleMarker('**'))), 'a‸')
})

test('a selection across a mention wraps around it and keeps the node', () => {
  const wrapped = run(stateFrom('«x <@1> y»'), toggleMarker('__'))
  assert.equal(show(wrapped), '__«x <@1> y»__')
  assert.deepEqual(mentionIds(wrapped.doc), ['1'])
  assert.equal(show(run(wrapped, toggleMarker('__'))), '«x <@1> y»')
})

test('a selection that starts or ends on a mention', () => {
  const wrapped = run(stateFrom('«<@1>»'), toggleMarker('*'))
  assert.equal(show(wrapped), '*«<@1>»*')
  assert.equal(show(run(wrapped, toggleMarker('*'))), '«<@1>»')
  assert.equal(show(run(stateFrom('a «<@1> b»'), toggleMarker('~~'))), 'a ~~«<@1> b»~~')
})

test('a mention next to the selection is never read as marker text', () => {
  // `*` + mention before, mention + `*` after: not a wrapped `**` pair.
  assert.equal(show(run(stateFrom('*<@1>«x»<@2>*'), toggleMarker('**'))), '*<@1>**«x»**<@2>*')
})

test('a selection across two lines wraps at its two ends', () => {
  const wrapped = run(stateFrom('a«b\nc»d'), toggleMarker('**'))
  assert.equal(show(wrapped), 'a**«b\nc»**d')
  assert.equal(show(run(wrapped, toggleMarker('**'))), 'a«b\nc»d')
})

test('a marker on the previous line does not count as wrapping', () => {
  assert.equal(show(run(stateFrom('a**\n«b»**'), toggleMarker('**'))), 'a**\n**«b»****')
  assert.equal(show(run(stateFrom('**«b»\n**'), toggleMarker('**'))), '****«b»**\n**')
})

test('a backward selection stays backward', () => {
  const wrapped = run(stateFrom('a »bc« d'), toggleMarker('**'))
  assert.equal(show(wrapped), 'a **»bc«** d')
  assert.equal(show(run(wrapped, toggleMarker('**'))), 'a »bc« d')
})

test('select-all wraps the text from the first line to the last', () => {
  const wrapped = run(selectAll(stateFrom('a\nb')), toggleMarker('**'))
  assert.equal(show(wrapped), '**«a\nb»**')
  assert.equal(show(run(wrapped, toggleMarker('**'))), '«a\nb»')
})

test('carried over from the textarea: italic inside bold unwraps one star', () => {
  // `*` sits directly outside both ends of `x` in `**x**`, so Ctrl+I turns
  // bold into italic, as handleFormatHotkey did.
  assert.equal(show(run(stateFrom('**«x»**'), toggleMarker('*'))), '*«x»*')
})

test('each format toggle is one undo step, apart from the typing before it', () => {
  let state = stateFrom('‸', { undoable: true })
  state = type(state, 'hey ')
  state = state.apply(state.tr.setSelection(TextSelection.create(state.doc, 1, 4)))
  const wrapped = run(state, toggleMarker('**'))
  assert.equal(show(wrapped), '**«hey»** ')
  const undone = undoOnce(wrapped)
  assert.ok(undone.doc.eq(state.doc))
  const unwrapped = run(wrapped, toggleMarker('**'))
  assert.ok(undoOnce(unwrapped).doc.eq(wrapped.doc))
})

// ── Shift+Enter ─────────────────────────────────────────────────────────────

test('Shift+Enter at the end adds an empty last line that is sent', () => {
  const once = run(stateFrom('a‸'), splitLine)
  assert.equal(show(once), 'a\n‸')
  const twice = run(once, splitLine)
  assert.equal(toWire(twice.doc), 'a\n\n')
  assert.ok(fromWire(toWire(twice.doc), schema).eq(twice.doc))
})

test('Shift+Enter splits the line at the caret', () => {
  assert.equal(show(run(stateFrom('ab‸cd'), splitLine)), 'ab\n‸cd')
  assert.equal(show(run(stateFrom('‸ab'), splitLine)), '\n‸ab')
  assert.equal(show(run(stateFrom('<@1>‸<@2>'), splitLine)), '<@1>\n‸<@2>')
})

test('Shift+Enter replaces the selection with the line break', () => {
  assert.equal(show(run(stateFrom('a«bc»d'), splitLine)), 'a\n‸d')
  assert.equal(show(run(stateFrom('a«b\nc»d'), splitLine)), 'a\n‸d')
  assert.equal(show(run(stateFrom('a«<@1>»b'), splitLine)), 'a\n‸b')
  assert.equal(show(run(selectAll(stateFrom('a\nb')), splitLine)), '\n‸')
})

// ── Drafts ──────────────────────────────────────────────────────────────────

test('a draft stored as wire text restores to the same document', () => {
  const drafts = new Map()
  let a = stateFrom('‸')
  a = type(a, 'hey ')
  a = pick(type(a, '@al'), '1')
  a = run(a, insertText('👍🏽'))
  a = run(a, splitLine)
  a = pick(type(a, '@ev'), EVERYONE_ID)
  a = type(a, 'and @bob, **bold**\ttab')
  a = run(a, splitLine)
  a = run(a, splitLine)
  drafts.set('channel-a', toWire(a.doc))

  let b = type(stateFrom('‸'), 'other ')
  b = pick(type(b, '@x'), '2')
  drafts.set('channel-b', toWire(b.doc))

  assert.equal(drafts.get('channel-a'), 'hey <@1> 👍🏽\n@everyone and @bob, **bold**\ttab\n\n')
  assert.ok(fromWire(drafts.get('channel-a'), schema).eq(a.doc))
  assert.ok(fromWire(drafts.get('channel-b'), schema).eq(b.doc))
})

test('a loaded message (unknown mention included) restores to the same document', () => {
  const state = stateFrom('see <@999> and <@1>\n@everyone ‸')
  assert.ok(fromWire(toWire(state.doc), schema).eq(state.doc))
})

test('typed tokens restore to the document that was typed', () => {
  for (const typed of ['a <@999> b', 'a @everyone b', 'x@everyone <@1>@everyone', '<@1><@2>']) {
    const live = type(stateFrom('‸'), typed)
    assert.equal(toWire(live.doc), typed)
    assert.ok(fromWire(toWire(live.doc), schema).eq(live.doc), typed)
  }
  let glued = pick(type(stateFrom('‸'), '@ev'), EVERYONE_ID)
  glued = glued.apply(glued.tr.insertText('!', glued.selection.from - 1, glued.selection.from))
  assert.equal(toWire(glued.doc), '@everyone!')
  assert.ok(fromWire(toWire(glued.doc), schema).eq(glued.doc), 'picked @everyone then "!"')
})
