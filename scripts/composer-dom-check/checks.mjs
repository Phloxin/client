// The composer DOM checks, in order. Each takes the driver from main.mjs and
// returns { ok, detail }. Each name states the condition it holds the editor to.

export const checks = []
const check = (name, run) => checks.push([name, run])

const fail = (detail) => ({ ok: false, detail })
const pass = (detail) => ({ ok: true, detail })
const json = (v) => JSON.stringify(v)

// A 1x1 PNG.
const PNG = Buffer.from(
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==',
  'base64'
)

// The viewport point for document position `pos` in an editor, just inside
// the character after it, so a press or a drop there resolves to `pos`.
const pointAt = (d, which, pos) =>
  d.evaluate(
    (w, p) => {
      const c = window.__dc[w]().editor.view.coordsAtPos(p)
      return { x: c.left + 1, y: (c.top + c.bottom) / 2 }
    },
    which,
    pos
  )

// The selected text, lines joined by \n.
const selectedText = (d, which) =>
  d.evaluate((w) => {
    const { doc, selection } = window.__dc[w]().editor.state
    return doc.textBetween(selection.from, selection.to, '\n')
  }, which)

// Whether HTML has ProseMirror's slice element marked as this app's.
const ownSliceMarked = (html) =>
  !!new DOMParser()
    .parseFromString(html, 'text/html')
    .querySelector('[data-pm-slice][data-pylon-slice]')

const placeholderShown = (which) =>
  getComputedStyle(window.__dc[which]().querySelector('p'), '::before').content

// The composer's box, scroll and caret, and how many text layers it has.
function composerLayout(marker) {
  const el = window.__dc.composer() || window.__dc.probe()
  const cs = getComputedStyle(el)
  const view = el.editor.view
  const caret = view.coordsAtPos(view.state.selection.head)
  const box = el.getBoundingClientRect()
  const bar = el.closest('.chat-input-bar')
  const walker = document.createTreeWalker(bar, NodeFilter.SHOW_TEXT)
  let copies = 0
  for (let n = walker.nextNode(); n; n = walker.nextNode()) if (n.data.includes(marker)) copies++
  const top = box.top + el.clientTop
  return {
    lineHeight: parseFloat(cs.lineHeight),
    padY: parseFloat(cs.paddingTop) + parseFloat(cs.paddingBottom),
    clientHeight: el.clientHeight,
    scrollHeight: el.scrollHeight,
    scrollTop: el.scrollTop,
    overflowY: cs.overflowY,
    // The whole caret line inside the scrollport, to half a pixel.
    caretInView: caret.top >= top - 0.5 && caret.bottom <= top + el.clientHeight + 0.5,
    caretOffset: Math.round((caret.top - top) * 10) / 10,
    editables: bar.querySelectorAll('[contenteditable="true"]').length,
    textareas: bar.querySelectorAll('textarea').length,
    backdrops: bar.querySelectorAll('.chat-input-highlight').length,
    copies
  }
}

check(
  'past the 10-line cap the editable scrolls itself, the caret line stays in view, one text layer',
  async (d) => {
    await d.load('panel')
    await d.focusEnd('composer')
    const text = Array.from({ length: 30 }, (_, i) => `row ${i} of the paste`).join('\n')
    await d.paste({ text })
    const after = await d.evaluate(composerLayout, 'row 29 of')
    const cap = 10 * after.lineHeight + after.padY
    const problems = []
    if (Math.abs(after.clientHeight - cap) > 1)
      problems.push(`height ${after.clientHeight} != cap ${cap}`)
    if (after.overflowY !== 'auto') problems.push(`overflow-y ${after.overflowY}`)
    if (!(after.scrollHeight > after.clientHeight + after.lineHeight))
      problems.push('does not overflow')
    if (!(after.scrollTop > 0)) problems.push('did not scroll to the caret')
    if (!after.caretInView) problems.push('caret out of view after paste')
    if (after.editables !== 1 || after.textareas || after.backdrops) {
      problems.push(
        `layers: ${after.editables} editable, ${after.textareas} textarea, ${after.backdrops} backdrop`
      )
    }
    if (after.copies !== 1) problems.push(`the text is drawn ${after.copies} times`)
    // Typing at the end keeps the caret line in view; going to the top scrolls back.
    await d.type(' more')
    const typed = await d.evaluate(composerLayout, 'row 29 of')
    if (!typed.caretInView) problems.push('caret out of view after typing')
    await d.press('Control+Home')
    const top = await d.evaluate(composerLayout, 'row 29 of')
    if (!top.caretInView) {
      problems.push(
        `Ctrl+Home: caret line cut off (scrollTop ${top.scrollTop}, caret at ${top.caretOffset}px)`
      )
    }
    const numbers = `cap ${cap}px, after paste scrollTop ${Math.round(after.scrollTop)} caret at ${after.caretOffset}px, after Ctrl+Home scrollTop ${top.scrollTop} caret at ${top.caretOffset}px`
    return problems.length ? fail(`${problems.join('; ')} (${numbers})`) : pass(numbers)
  }
)

check('Enter during an IME composition does not send', async (d) => {
  await d.load('probe')
  await d.focusEnd('probe')
  await d.compose('にほ')
  await d.compose('にほん')
  const composing = await d.evaluate(() => window.__dc.probe().editor.view.composing)
  // The key an IME reports while it handles Enter itself, then a plain Enter
  // while the composition is still open (the worst case).
  await d.press('Process')
  await d.press('Enter')
  const during = (await d.log('enter')).length
  const stillComposing = await d.evaluate(() => window.__dc.probe().editor.view.composing)
  await d.insertText('日本')
  await d.sleep(60)
  const events = (await d.log()).filter((e) => e.type.startsWith('composition')).map((e) => e.type)
  const st = await d.state('probe')
  await d.press('Enter')
  const afterCommit = (await d.log('enter')).length
  const detail = `composing=${composing} enter-during=${during} still-composing=${stillComposing} after-commit=${afterCommit} wire=${json(st.wire)} events=${events.join(',')}`
  if (!composing) return fail(`composition did not start: ${detail}`)
  if (during !== 0) return fail(detail)
  if (st.wire !== '日本') return fail(`the composition was disturbed: ${detail}`)
  if (afterCommit !== 1)
    return fail(`control: Enter after the commit should call onEnter: ${detail}`)
  return pass(detail)
})

check(
  'IME text spelling @everyone or <@123> is not rewritten mid-composition, and becomes a pill once it ends',
  async (d) => {
    await d.load('probe')
    const results = []
    for (const [token, id] of [
      ['@everyone', 'everyone'],
      ['<@123>', '123']
    ]) {
      await d.evaluate(() => window.__dc.handle.setWire('hi '))
      await d.focusEnd('probe')
      // Composed in steps, as an IME shows its candidate growing.
      for (let i = 1; i <= token.length; i++) await d.compose(token.slice(0, i))
      const mid = await d.state('probe')
      const midPills = await d.evaluate(
        () => window.__dc.probe().querySelectorAll('.chat-mention').length
      )
      const composing = await d.evaluate(() => window.__dc.probe().editor.view.composing)
      await d.insertText(token)
      await d.sleep(80)
      await d.frames()
      const after = await d.state('probe')
      results.push({ token, id, mid, midPills, composing, after })
    }
    const problems = []
    for (const { token, id, mid, midPills, composing, after } of results) {
      if (!composing) problems.push(`${token}: composition did not start`)
      if (mid.ids.length || midPills)
        problems.push(`${token}: rewritten mid-composition (${json(mid.ids)})`)
      if (mid.wire !== `hi ${token}`)
        problems.push(`${token}: mid-composition text ${json(mid.wire)}`)
      if (json(after.ids) !== json([id]))
        problems.push(`${token}: not normalised after (${json(after.ids)})`)
      if (after.wire !== `hi ${token}`) problems.push(`${token}: text after ${json(after.wire)}`)
    }
    const detail = results
      .map((r) => `${r.token}: mid ${json(r.mid.ids)} → after ${json(r.after.ids)}`)
      .join('; ')
    return problems.length ? fail(`${problems.join('; ')} [${detail}]`) : pass(detail)
  }
)

// Paste of the composer's own past bug: a block ending in a newline, more
// lines than the cap.
check(
  'a pasted 30-line block ending in a newline keeps every line, the empty last one included',
  async (d) => {
    await d.load('panel')
    await d.focusEnd('composer')
    const text = `${Array.from({ length: 30 }, (_, i) => `line ${i}`).join('\n')}\n`
    await d.paste({ text })
    const st = await d.state('composer')
    const lay = await d.evaluate(composerLayout, 'line 29')
    const problems = []
    if (st.wire !== text) problems.push(`wire ${json(st.wire.slice(-30))} != pasted`)
    if (st.lines !== 31) problems.push(`${st.lines} lines, expected 31`)
    if (st.from !== st.size - 1) problems.push(`caret at ${st.from}, not on the empty last line`)
    if (!lay.caretInView) problems.push('caret line out of view')
    return problems.length
      ? fail(problems.join('; '))
      : pass(`${st.lines} lines, caret on the last`)
  }
)

check(
  '\\r\\n endings, tabs, runs of blank lines and a long line paste exactly; a paste inside a line joins it',
  async (d) => {
    await d.load('panel')
    await d.focusEnd('composer')
    const long = 'x'.repeat(4000)
    const text = `first\r\n\tindented\r\n\r\n\r\nafter two blank\tlines\r\n${long}\r\n\r\n`
    await d.paste({ text })
    const st = await d.state('composer')
    const expected = text.replace(/\r\n/g, '\n')
    const problems = []
    if (st.wire !== expected)
      problems.push(`wire ${json(st.wire.slice(0, 60))} != ${json(expected.slice(0, 60))}`)
    // Into the middle of a line: the first and last pasted lines join it.
    await d.evaluate(() => window.__dc.composer().editor.commands.clearContent(true))
    await d.type('AB')
    await d.press('ArrowLeft')
    await d.paste({ text: 'x\r\n\r\ny' })
    const mid = await d.state('composer')
    if (mid.wire !== 'Ax\n\nyB') problems.push(`mid-line paste gave ${json(mid.wire)}`)
    return problems.length
      ? fail(problems.join('; '))
      : pass(`${st.lines} lines; mid-line ${json(mid.wire)}`)
  }
)

check(
  'foreign HTML (bold, a list, a link, a mention-looking span) pastes as its plain text',
  async (d) => {
    await d.load('panel')
    await d.focusEnd('composer')
    const html =
      '<meta charset="utf-8"><p><b>bold</b> and <i>it</i></p><ul><li>one</li><li>two</li></ul>' +
      '<p><a href="https://example.test">link</a> <span data-type="mention" data-id="4">@bob</span></p>'
    const text = 'bold and it\n\n• one\n• two\n\nlink @bob'
    await d.paste({ text, html })
    const st = await d.state('composer')
    const problems = []
    if (st.wire !== text) problems.push(`wire ${json(st.wire)} != text/plain ${json(text)}`)
    if (st.ids.length) problems.push(`foreign span became a mention ${json(st.ids)}`)
    return problems.length ? fail(problems.join('; ')) : pass(json(st.wire))
  }
)

check('a copy with mentions reads @name as plain text and pastes back as mentions', async (d) => {
  await d.load('probe')
  const wire = 'hi <@2> there\n\nsecond <@99> line'
  await d.evaluate((w) => window.__dc.handle.setWire(w), wire)
  await d.focusEnd('probe')
  await d.press('Control+a')
  const copied = await d.copy()
  await d.evaluate(() => window.__dc.handle.clear())
  await d.press('Control+v')
  const back = await d.state('probe')
  const problems = []
  if (copied.text !== 'hi @alice there\n\nsecond @unknown line')
    problems.push(`text/plain ${json(copied.text)}`)
  if (!copied.html.includes('data-pm-slice')) problems.push('text/html has no editor slice marker')
  if (!(await d.evaluate(ownSliceMarked, copied.html)))
    problems.push('the slice element in text/html is not marked as this app’s')
  if (back.wire !== wire) problems.push(`pasted back as ${json(back.wire)}`)
  if (json(back.ids) !== json(['2', '99'])) problems.push(`mentions ${json(back.ids)}`)
  return problems.length ? fail(problems.join('; ')) : pass(`text/plain ${json(copied.text)}`)
})

check(
  'a copy from another ProseMirror or Tiptap app (data-pm-slice and a mention span, without our marker) pastes as its plain text',
  async (d) => {
    await d.load('panel')
    await d.focusEnd('composer')
    const html =
      '<meta charset="utf-8"><p data-pm-slice="1 1 []">hi <span data-type="mention" class="mention" ' +
      'data-id="4" data-label="bob" data-mention-suggestion-char="@">@bob</span> there</p><p></p><p>next</p>'
    const text = 'hi @bob there\n\nnext'
    await d.paste({ text, html })
    const st = await d.state('composer')
    const problems = []
    if (st.wire !== text) problems.push(`wire ${json(st.wire)} != text/plain ${json(text)}`)
    if (st.ids.length) problems.push(`the other app’s span became a mention ${json(st.ids)}`)
    return problems.length ? fail(problems.join('; ')) : pass(json(st.wire))
  }
)

check(
  'dropped foreign HTML (another ProseMirror app’s included) and dropped plain text land as plain text at the drop point, blank lines kept, one undo step',
  async (d) => {
    const foreign =
      '<meta charset="utf-8"><p data-pm-slice="1 1 []"><b>x</b> <span data-type="mention" ' +
      'data-id="4">@bob</span></p><p></p><p></p><p>y</p>'
    const problems = []
    const seen = []
    // The probe has no ChatPanel around it, whose drop handler would cancel
    // the browser's own drop for the editor.
    for (const [mode, which] of [
      ['panel', 'composer'],
      ['probe', 'probe']
    ]) {
      for (const [label, items, text] of [
        ['foreign HTML', { 'text/html': foreign, 'text/plain': 'x @bob\n\n\ny' }, 'x @bob\n\n\ny'],
        ['plain text', { 'text/plain': 'p\n\n\nq' }, 'p\n\n\nq']
      ]) {
        const name = `${mode} ${label}`
        await d.load(mode)
        await d.focusEnd(which)
        await d.type('leftright')
        // Between "left" and "right"; the caret is at the end.
        const at = await pointAt(d, which, 5)
        await d.drop(at.x, at.y, { items })
        const st = await d.state(which)
        const selected = await selectedText(d, which)
        await d.press('Control+z')
        const undone = await d.state(which)
        const want = `left${text}right`
        seen.push(`${name}: ${json(st.wire)}`)
        if (st.wire !== want) problems.push(`${name}: ${json(st.wire)} != ${json(want)}`)
        if (st.ids.length) problems.push(`${name}: became mentions ${json(st.ids)}`)
        if (selected !== text) problems.push(`${name}: selection after the drop ${json(selected)}`)
        if (undone.wire !== 'leftright') problems.push(`${name}: undo gave ${json(undone.wire)}`)
      }
    }
    return problems.length ? fail(problems.join('; ')) : pass(seen.join('; '))
  }
)

check(
  'own content: a selection dragged inside the box moves with its mention; HTML copied from the box and dropped in keeps its mentions',
  async (d) => {
    await d.load('probe')
    const problems = []
    // A real drag of "<@2> two" from inside the selection to the line's end.
    await d.evaluate(() => window.__dc.handle.setWire('one <@2> two three'))
    await d.focusEnd('probe')
    await d.evaluate(() => window.__dc.select(window.__dc.probe(), 5, 10))
    const end = await d.evaluate(() => window.__dc.probe().editor.state.doc.content.size - 1)
    const data = await d.dragTo(await pointAt(d, 'probe', 8), await pointAt(d, 'probe', end))
    const moved = await d.state('probe')
    const dragged = data.items.find((i) => i.mimeType === 'text/html')?.data || ''
    if (!(await d.evaluate(ownSliceMarked, dragged)))
      problems.push('the drag’s text/html is not marked as this app’s')
    if (moved.wire !== 'one  three<@2> two') problems.push(`moved to ${json(moved.wire)}`)
    if (json(moved.ids) !== json(['2'])) problems.push(`mentions after the move ${json(moved.ids)}`)
    await d.press('Control+z')
    const undone = await d.state('probe')
    if (undone.wire !== 'one <@2> two three') problems.push(`undo gave ${json(undone.wire)}`)
    // Copied out of the box (as from the message editor) and dropped into a line.
    await d.evaluate(() => window.__dc.handle.setWire('hi <@2> and <@99>'))
    await d.evaluate(() => {
      const el = window.__dc.probe()
      window.__dc.select(el, 1, el.editor.state.doc.content.size - 1)
    })
    const copied = await d.copy()
    await d.evaluate(() => window.__dc.handle.setWire('[]'))
    const at = await pointAt(d, 'probe', 2)
    await d.drop(at.x, at.y, { items: { 'text/html': copied.html, 'text/plain': copied.text } })
    const dropped = await d.state('probe')
    if (dropped.wire !== '[hi <@2> and <@99>]') problems.push(`dropped as ${json(dropped.wire)}`)
    if (json(dropped.ids) !== json(['2', '99']))
      problems.push(`dropped mentions ${json(dropped.ids)}`)
    return problems.length
      ? fail(problems.join('; '))
      : pass(`moved ${json(moved.wire)}, dropped ${json(dropped.wire)}`)
  }
)

check(
  'a file drop on the composer attaches through ChatPanel and inserts no text, even when the drag carries text',
  async (d) => {
    await d.load('panel')
    await d.focusEnd('composer')
    await d.type('keep')
    const at = await pointAt(d, 'composer', 3)
    const previews = () => document.querySelectorAll('.chat-attachment-preview').length
    const problems = []
    let n = 0
    for (const [label, withText] of [
      ['a file', false],
      // What a file manager's drag carries besides the file.
      ['a file with its path as text', true]
    ]) {
      const path = d.writeFile(`dropped-${++n}.png`, PNG)
      const items = withText ? { 'text/plain': path, 'text/uri-list': `file://${path}` } : {}
      await d.drop(at.x, at.y, { items, files: [path] })
      const st = await d.state('composer')
      const count = await d.evaluate(previews)
      const overlay = await d.evaluate(() => !!document.querySelector('.chat-drop-overlay'))
      if (count !== n) problems.push(`${label}: ${count} attachments after ${n} drops`)
      if (st.wire !== 'keep') problems.push(`${label}: text became ${json(st.wire)}`)
      if (overlay) problems.push(`${label}: the drop overlay stayed up`)
    }
    return problems.length ? fail(problems.join('; ')) : pass('two attachments, text kept')
  }
)

check('a drop of HTML, text or a file on a disabled composer changes nothing', async (d) => {
  const path = d.writeFile('dropped-disabled.png', PNG)
  const problems = []
  for (const [label, drag] of [
    ['foreign HTML', { items: { 'text/html': '<p>x <b>y</b></p>', 'text/plain': 'x y' } }],
    ['plain text', { items: { 'text/plain': 'x y' } }],
    ['a file with its path as text', { items: { 'text/plain': path }, files: [path] }]
  ]) {
    await d.load('panel')
    await d.evaluate(() => window.__dc.set.disabled(true))
    await d.frames()
    const at = await d.center('.chat-input-bar .composer-editor > .ProseMirror')
    await d.drop(at.x, at.y, drag)
    const st = await d.state('composer')
    const count = await d.evaluate(
      () => document.querySelectorAll('.chat-attachment-preview').length
    )
    if (st.wire !== '') problems.push(`${label}: text became ${json(st.wire)}`)
    if (count) problems.push(`${label}: ${count} attachments`)
  }
  return problems.length ? fail(problems.join('; ')) : pass('nothing inserted, nothing attached')
})

check('image paste goes to onPasteFiles, the text is untouched', async (d) => {
  await d.load('panel')
  await d.focusEnd('composer')
  await d.type('keep')
  await d.paste({ png: PNG, text: 'ignored' })
  const previews = await d.evaluate(
    () => document.querySelectorAll('.chat-attachment-preview').length
  )
  const st = await d.state('composer')
  if (previews !== 1 || st.wire !== 'keep')
    return fail(`previews ${previews}, wire ${json(st.wire)}`)
  return pass('one attachment, text kept')
})

// Real key events: one keypress removes the pill, one undo brings it back whole.
check(
  'Backspace after a mention and Delete before one, with or without Shift, remove it in one keypress; one undo restores it',
  async (d) => {
    await d.load('probe')
    const problems = []
    const seen = []
    for (const [key, wire, side, left] of [
      ['Backspace', 'a <@2>', 'after', 'a '],
      ['Delete', '<@2> b', 'before', ' b'],
      ['Shift+Backspace', 'a <@2>', 'after', 'a '],
      ['Shift+Delete', '<@2> b', 'before', ' b']
    ]) {
      await d.evaluate((w) => window.__dc.handle.setWire(w), wire)
      await d.focusEnd('probe')
      await d.evaluate((s) => {
        const el = window.__dc.probe()
        window.__dc.select(el, window.__dc.mentionPos(el)[s])
      }, side)
      await d.press(key)
      const after = await d.state('probe')
      const pills = await d.evaluate(
        () => window.__dc.probe().querySelectorAll('.chat-mention').length
      )
      await d.press('Control+z')
      const undone = await d.state('probe')
      seen.push(`${key}: ${json(after.wire)}`)
      if (after.wire !== left || after.ids.length || pills)
        problems.push(`${key} left ${json(after.wire)}`)
      if (undone.wire !== wire || json(undone.ids) !== json(['2'])) {
        problems.push(`${key}: undo gave ${json(undone.wire)} ${json(undone.ids)}`)
      }
    }
    return problems.length ? fail(problems.join('; ')) : pass(seen.join(', '))
  }
)

check(
  'Backspace after a ZWJ sequence, a flag, a skin tone or a keycap removes the whole emoji',
  async (d) => {
    await d.load('probe')
    const problems = []
    for (const emoji of ['👨‍👩‍👧‍👦', '🇯🇵', '👍🏽', '1️⃣', '🏳️‍🌈']) {
      await d.evaluate((w) => window.__dc.handle.setWire(w), `x ${emoji}`)
      await d.focusEnd('probe')
      await d.press('Backspace')
      const st = await d.state('probe')
      if (st.wire !== 'x ') problems.push(`${emoji} left ${json(st.wire)}`)
    }
    return problems.length ? fail(problems.join('; ')) : pass('five emoji, one Backspace each')
  }
)

check('an emoji from the picker inserts at the caret as one undo step', async (d) => {
  await d.load('panel')
  await d.focusEnd('composer')
  await d.type('ab')
  await d.press('ArrowLeft')
  const button = await d.center('.chat-icon-btn[title="Emoji"]')
  await d.click(button.x, button.y)
  const emoji = await d.center('.chat-emoji-btn')
  const glyph = await d.evaluate(() => document.querySelector('.chat-emoji-btn').textContent)
  await d.click(emoji.x, emoji.y)
  const st = await d.state('composer')
  await d.press('Control+z')
  const undone = await d.state('composer')
  const problems = []
  if (st.wire !== `a${glyph}b`) problems.push(`inserted ${json(st.wire)}`)
  if (undone.wire !== 'ab') problems.push(`undo gave ${json(undone.wire)}`)
  return problems.length
    ? fail(problems.join('; '))
    : pass(`${json(st.wire)} → undo ${json(undone.wire)}`)
})

check('Ctrl+B wraps the selection in ** and toggles back, selection kept', async (d) => {
  await d.load('probe')
  await d.evaluate(() => window.__dc.handle.setWire('say hi now'))
  await d.focusEnd('probe')
  await d.evaluate(() => window.__dc.select(window.__dc.probe(), 5, 7))
  await d.press('Control+b')
  const wrapped = await d.state('probe')
  await d.press('Control+b')
  const back = await d.state('probe')
  const problems = []
  if (wrapped.wire !== 'say **hi** now' || wrapped.from !== 7 || wrapped.to !== 9) {
    problems.push(`wrap ${json(wrapped)}`)
  }
  if (back.wire !== 'say hi now' || back.from !== 5 || back.to !== 7)
    problems.push(`unwrap ${json(back)}`)
  return problems.length ? fail(problems.join('; ')) : pass(json(wrapped.wire))
})

const popupItems = () =>
  [...document.querySelectorAll('.chat-mention-pop .chat-mention-item')].map((b) => b.textContent)

check('mousedown on a mention popup item picks it before the blur closes the popup', async (d) => {
  await d.load('panel')
  await d.focusEnd('composer')
  await d.type('@al')
  const items = await d.waitFor(() => {
    const list = [...document.querySelectorAll('.chat-mention-pop .chat-mention-item')]
    return list.length >= 2 && list.map((b) => b.textContent)
  })
  const second = await d.evaluate(() => {
    const r = document
      .querySelectorAll('.chat-mention-pop .chat-mention-item')[1]
      .getBoundingClientRect()
    return { x: r.left + r.width / 2, y: r.top + r.height / 2 }
  })
  await d.mouse('mouseMoved', second.x, second.y)
  await d.mouse('mousePressed', second.x, second.y)
  await d.frames()
  const st = await d.state('composer')
  const focused = await d.evaluate(() => document.activeElement === window.__dc.composer())
  const open = await d.evaluate(popupItems)
  await d.mouse('mouseReleased', second.x, second.y)
  const problems = []
  if (st.wire !== '<@3> ' || json(st.ids) !== json(['3'])) problems.push(`picked ${json(st.wire)}`)
  if (!focused) problems.push('the editor lost focus')
  if (open.length) problems.push('popup still open')
  return problems.length
    ? fail(`${problems.join('; ')} (items ${json(items)})`)
    : pass(`picked ${items[1]}`)
})

check(
  'popup keys: arrows move, Enter/Tab pick, Shift+Enter is a new line, Escape closes and Enter then sends',
  async (d) => {
    await d.load('panel')
    await d.focusEnd('composer')
    const problems = []
    await d.type('@al')
    await d.press('ArrowDown')
    await d.press('Enter')
    const picked = await d.state('composer')
    if (picked.wire !== '<@3> ') problems.push(`ArrowDown+Enter picked ${json(picked.wire)}`)
    await d.type('@bo')
    await d.press('Tab')
    const tabbed = await d.state('composer')
    if (tabbed.wire !== '<@3> <@4> ') problems.push(`Tab picked ${json(tabbed.wire)}`)
    await d.type('@al')
    await d.press('Shift+Enter')
    const newline = await d.state('composer')
    if (newline.wire !== '<@3> <@4> @al\n') problems.push(`Shift+Enter gave ${json(newline.wire)}`)
    await d.press('Backspace')
    await d.waitFor(
      () => document.querySelectorAll('.chat-mention-pop .chat-mention-item').length > 0
    )
    await d.press('Escape')
    const closed = await d.evaluate(popupItems)
    if (closed.length) problems.push('Escape left the popup open')
    await d.press('Enter')
    const sends = await d.log('send')
    // The typed @al was never picked, so it goes out as text and pings nobody.
    if (sends.length !== 1 || sends[0].text !== '<@3> <@4> @al')
      problems.push(`sent ${json(sends)}`)
    await d.press('Enter')
    if ((await d.log('send')).length !== 1) problems.push('Enter on an empty composer sent')
    return problems.length ? fail(problems.join('; ')) : pass(`sent ${json(sends[0]?.text)}`)
  }
)

check(
  'after a send Ctrl+Z and Ctrl+Y leave the box empty; typing after a send then undoing takes back only the new typing',
  async (d) => {
    await d.load('panel')
    await d.focusEnd('composer')
    await d.type('hello')
    await d.press('Shift+Enter')
    await d.type('@al')
    await d.press('Enter')
    await d.type('there')
    await d.press('Enter')
    const sends = await d.log('send')
    const problems = []
    if (sends.length !== 1 || sends[0].text !== 'hello\n<@2> there')
      problems.push(`sent ${json(sends)}`)
    const undos = []
    for (let i = 0; i < 4; i++) {
      await d.press('Control+z')
      undos.push((await d.state('composer')).wire)
    }
    await d.press('Control+y')
    const redone = (await d.state('composer')).wire
    if (undos.some((w) => w !== '')) problems.push(`Ctrl+Z after the send gave ${json(undos)}`)
    if (redone !== '') problems.push(`Ctrl+Y after the send gave ${json(redone)}`)
    const focused = await d.evaluate(() => document.activeElement === window.__dc.composer())
    const placeholder = await d.evaluate(placeholderShown, 'composer')
    if (!focused) problems.push('the composer lost focus')
    if (placeholder !== '"Message..."') problems.push(`placeholder ${placeholder}`)
    await d.type('new')
    const steps = []
    for (let i = 0; i < 4; i++) {
      await d.press('Control+z')
      steps.push((await d.state('composer')).wire)
    }
    // Each undo takes back some or all of "new", never more; the box ends empty.
    if (steps[0] === 'new' || steps.some((w) => !'new'.startsWith(w)) || steps.at(-1) !== '')
      problems.push(`undo after typing gave ${json(steps)}`)
    if ((await d.log('send')).length !== 1) problems.push('something was sent again')
    return problems.length
      ? fail(problems.join('; '))
      : pass(`after the send ${json(undos)}, after typing ${json(steps)}`)
  }
)

check(
  'clear() reports one onChange(""), closes an open popup once, keeps focus and the placeholder; clearing an empty box reports nothing; the popup opens again after',
  async (d) => {
    await d.load('probe')
    const since = (mark) =>
      d.evaluate(
        (m) => window.__dc.log.slice(m).filter((e) => e.type === 'change' || e.type === 'mention'),
        mark
      )
    const mark = () => d.evaluate(() => window.__dc.log.length)
    await d.evaluate(() => window.__dc.handle.setWire('abc '))
    await d.focusEnd('probe')
    await d.type('@al')
    await d.waitFor(() => window.__dc.log.some((e) => e.type === 'mention' && e.count > 0))
    const problems = []
    const first = await mark()
    await d.evaluate(() => window.__dc.handle.clear())
    await d.frames()
    const cleared = await since(first)
    const changes = cleared.filter((e) => e.type === 'change')
    const closes = cleared.filter((e) => e.type === 'mention')
    if (json(changes.map((e) => e.arg)) !== json(['']))
      problems.push(`onChange calls ${json(changes)}`)
    if (json(closes.map((e) => e.count)) !== json([0]))
      problems.push(`onMentionState calls ${json(closes)}`)
    const st = await d.state('probe')
    if (st.wire !== '') problems.push(`left ${json(st.wire)}`)
    if (!(await d.evaluate(() => document.activeElement === window.__dc.probe())))
      problems.push('lost focus')
    const placeholder = await d.evaluate(placeholderShown, 'probe')
    if (placeholder !== '"Probe"') problems.push(`placeholder ${placeholder}`)
    // Already empty: nothing to report, and still nothing to undo.
    const second = await mark()
    await d.press('Control+z')
    await d.evaluate(() => window.__dc.handle.clear())
    await d.press('Control+z')
    const quiet = await since(second)
    const after = await d.state('probe')
    if (quiet.length) problems.push(`clearing an empty box reported ${json(quiet)}`)
    if (after.wire !== '') problems.push(`Ctrl+Z after clear() gave ${json(after.wire)}`)
    // The popup still opens and picks.
    const third = await mark()
    await d.type('@bo')
    const reopened = await d
      .waitFor(
        (m) => window.__dc.log.slice(m).some((e) => e.type === 'mention' && e.count > 0),
        [third]
      )
      .catch(() => false)
    if (!reopened) problems.push('the popup did not open again')
    await d.press('Enter')
    const picked = await d.state('probe')
    if (picked.wire !== '<@4> ') problems.push(`after clear() @bo picked ${json(picked.wire)}`)
    return problems.length
      ? fail(problems.join('; '))
      : pass(
          `onChange ${json(changes.map((e) => e.arg))}, popup ${json(closes.map((e) => e.count))}`
        )
  }
)

check('Escape drops a pending reply; an open popup takes Escape first', async (d) => {
  await d.load('panel')
  const row = await d.center('[data-mid="m38"] .chat-message-text')
  await d.click(row.x, row.y, 'right')
  const reply = await d.waitFor(() => {
    const b = [...document.querySelectorAll('.chat-message-menu button')].find((x) =>
      x.textContent.includes('Reply')
    )
    if (!b) return null
    const r = b.getBoundingClientRect()
    return { x: r.left + r.width / 2, y: r.top + r.height / 2 }
  })
  await d.click(reply.x, reply.y)
  const bar = () => !!document.querySelector('.chat-replying-bar')
  const focused = await d.evaluate(() => document.activeElement === window.__dc.composer())
  await d.type('@al')
  await d.press('Escape')
  const afterPopupEscape = await d.evaluate(bar)
  await d.press('Escape')
  const afterSecond = await d.evaluate(bar)
  const problems = []
  if (!focused) problems.push('Reply did not focus the composer')
  if (!afterPopupEscape) problems.push('the first Escape (popup open) dropped the reply')
  if (afterSecond) problems.push('Escape did not drop the reply')
  return problems.length ? fail(problems.join('; ')) : pass('popup first, then the reply')
})

// The message editor's popup, fixed to the window.
async function openEditorOn(d, mid) {
  const row = await d.center(`[data-mid="${mid}"] .chat-message-text`)
  await d.click(row.x, row.y, 'right')
  const edit = await d.waitFor(() => {
    const b = [...document.querySelectorAll('.chat-message-menu button')].find((x) =>
      x.textContent.includes('Edit Message')
    )
    if (!b) return null
    const r = b.getBoundingClientRect()
    return { x: r.left + r.width / 2, y: r.top + r.height / 2 }
  })
  await d.click(edit.x, edit.y)
  await d.waitFor(() => !!window.__dc.messageEditor())
  await d.frames()
}

function listMetrics() {
  const list = document.querySelector('.chat-messages')
  const lr = list.getBoundingClientRect()
  const wrap = document.querySelector('.chat-message-edit')?.getBoundingClientRect()
  return {
    scrollTop: list.scrollTop,
    fromBottom: list.scrollHeight - list.scrollTop - list.clientHeight,
    editorInView: wrap ? wrap.top >= lr.top - 0.5 && wrap.bottom <= lr.bottom + 0.5 : null,
    editorTop: wrap && Math.round(wrap.top - lr.top),
    editorBottom: wrap && Math.round(lr.bottom - wrap.bottom)
  }
}

// Scroll the list so a row sits at `where` ('top', 'middle', or 'bottom', its
// bottom edge on the list's) and let ChatPanel see the user's scroll.
async function scrollRowTo(d, mid, where) {
  await d.evaluate(
    (id, w) => {
      const list = document.querySelector('.chat-messages')
      const row = list.querySelector(`[data-mid="${id}"]`)
      const lr = list.getBoundingClientRect()
      const rr = row.getBoundingClientRect()
      const delta =
        w === 'top'
          ? rr.top - lr.top
          : w === 'bottom'
            ? rr.bottom - lr.bottom
            : rr.top - lr.top - (lr.height - rr.height) / 2
      list.scrollTop += delta
    },
    mid,
    where
  )
  await d.frames(3)
}

check(
  'the message editor mention popup is fixed to the window and not clipped by the list',
  async (d) => {
    const results = []
    for (const [mid, where] of [
      ['m29', 'top'],
      ['m39', 'bottom']
    ]) {
      await d.load('panel')
      await scrollRowTo(d, mid, where)
      await openEditorOn(d, mid)
      await d.type(' @a')
      await d.waitFor(
        () => !!document.querySelector('.chat-message-edit .chat-mention-pop .chat-mention-item')
      )
      await d.frames()
      results.push(
        await d.evaluate(() => {
          const pop = document.querySelector('.chat-message-edit .chat-mention-pop')
          const r = pop.getBoundingClientRect()
          // Points just inside the corners, clear of the rounded border.
          const points = [
            [r.left + 8, r.top + 8],
            [r.right - 8, r.top + 8],
            [r.left + 8, r.bottom - 8],
            [r.right - 8, r.bottom - 8]
          ]
          const hits = points.map(([x, y]) => document.elementFromPoint(x, y))
          const covered = hits
            .filter((el) => !pop.contains(el))
            .map((el) => el?.className || el?.tagName)
          return {
            position: getComputedStyle(pop).position,
            inWindow: r.top >= 0 && r.left >= 0 && r.bottom <= innerHeight && r.right <= innerWidth,
            corners: covered.length === 0,
            covered,
            items: pop.querySelectorAll('.chat-mention-item').length,
            top: Math.round(r.top)
          }
        })
      )
    }
    const problems = results.flatMap((r, i) => {
      const out = []
      if (r.position !== 'fixed') out.push(`case ${i}: position ${r.position}`)
      if (!r.inWindow) out.push(`case ${i}: outside the window`)
      if (!r.corners) out.push(`case ${i}: clipped or covered`)
      return out
    })
    return problems.length ? fail(`${problems.join('; ')} ${json(results)}`) : pass(json(results))
  }
)

check(
  'opening the message editor does not move the list, and the whole editor is in view',
  async (d) => {
    const problems = []
    const seen = []
    // In the middle, list scrolled up: nothing should move.
    await d.load('panel')
    await scrollRowTo(d, 'm29', 'middle')
    const before = await d.evaluate(listMetrics)
    await openEditorOn(d, 'm29')
    const middle = await d.evaluate(listMetrics)
    seen.push(`middle: scrollTop ${before.scrollTop}→${middle.scrollTop}`)
    if (Math.abs(middle.scrollTop - before.scrollTop) > 0.5)
      problems.push(`middle row moved the list ${json([before, middle])}`)
    if (!middle.editorInView) problems.push(`middle row editor not in view ${json(middle)}`)
    // At the bottom edge, the editor is taller than the row: the list reveals it.
    await d.load('panel')
    await scrollRowTo(d, 'm34', 'bottom')
    await openEditorOn(d, 'm34')
    const edge = await d.evaluate(listMetrics)
    seen.push(`bottom edge: in view ${edge.editorInView}`)
    if (!edge.editorInView) problems.push(`bottom-edge editor cut off ${json(edge)}`)
    // ArrowUp edit-last with the list pinned.
    await d.load('panel')
    await d.focusEnd('composer')
    await d.press('ArrowUp')
    await d.waitFor(() => !!window.__dc.messageEditor())
    await d.frames(3)
    const last = await d.evaluate(listMetrics)
    seen.push(
      `edit-last: in view ${last.editorInView}, ${Math.round(last.fromBottom)}px from bottom`
    )
    if (!last.editorInView) problems.push(`edit-last editor cut off ${json(last)}`)
    return problems.length ? fail(problems.join('; ')) : pass(seen.join('; '))
  }
)

check('growing the composer with the list pinned keeps the list pinned', async (d) => {
  await d.load('panel')
  await d.focusEnd('composer')
  const start = await d.evaluate(listMetrics)
  const height0 = await d.evaluate(() => window.__dc.composer().offsetHeight)
  for (let i = 0; i < 6; i++) {
    await d.type(`line ${i}`)
    await d.press('Shift+Enter')
  }
  await d.frames(3)
  const end = await d.evaluate(listMetrics)
  const height1 = await d.evaluate(() => window.__dc.composer().offsetHeight)
  const problems = []
  if (start.fromBottom > 1) problems.push(`not pinned at the start (${start.fromBottom})`)
  if (!(height1 > height0 + 50)) problems.push(`composer did not grow (${height0}→${height1})`)
  if (end.fromBottom > 1) problems.push(`list left the bottom by ${end.fromBottom}px`)
  return problems.length
    ? fail(problems.join('; '))
    : pass(`composer ${height0}→${height1}px, ${end.fromBottom}px from bottom`)
})

check(
  'a bare ArrowUp in an empty composer edits the last message as its raw text; an unchanged save sends no edit',
  async (d) => {
    await d.load('panel')
    await d.focusEnd('composer')
    const problems = []
    await d.press('Shift+ArrowUp')
    if (await d.evaluate(() => !!window.__dc.messageEditor()))
      problems.push('Shift+ArrowUp opened the editor')
    await d.type(' ')
    await d.press('ArrowUp')
    if (await d.evaluate(() => !!window.__dc.messageEditor()))
      problems.push('ArrowUp in a blank (not empty) composer opened the editor')
    await d.press('Backspace')
    await d.press('ArrowUp')
    await d.waitFor(() => !!window.__dc.messageEditor())
    const loaded = await d.state('messageEditor')
    const pills = await d.evaluate(() =>
      [...window.__dc.messageEditor().querySelectorAll('.chat-mention')].map((p) => p.textContent)
    )
    const original = await d.evaluate(
      () =>
        document.querySelector('[data-mid="m39"]') &&
        window.__dc.state(window.__dc.messageEditor()).wire
    )
    if (!loaded.wire.startsWith('mine 39: hi <@2> and <@99>\n'))
      problems.push(`loaded ${json(loaded.wire.slice(0, 40))}`)
    if (json(loaded.ids) !== json(['2', '99'])) problems.push(`mentions ${json(loaded.ids)}`)
    if (json(pills) !== json(['@alice', '@unknown'])) problems.push(`pills ${json(pills)}`)
    // Unchanged (trailing spaces only): no edit is issued.
    await d.type('   ')
    await d.press('Enter')
    const closed = await d.evaluate(() => !window.__dc.messageEditor())
    if (!closed) problems.push('Enter did not close the editor')
    if ((await d.log('edit')).length) problems.push('an unchanged save issued an edit')
    // Changed: the new wire text, mentions kept.
    await d.focusEnd('composer')
    await d.press('ArrowUp')
    await d.waitFor(() => !!window.__dc.messageEditor())
    await d.type(' x')
    await d.press('Enter')
    const edits = await d.log('edit')
    if (edits.length !== 1 || edits[0].text !== `${original} x`)
      problems.push(`edit ${json(edits)}`)
    return problems.length ? fail(problems.join('; ')) : pass(`pills ${json(pills)}, one edit`)
  }
)

check(
  'a mention pill relabels when the roster renames or adds its user; copy follows',
  async (d) => {
    await d.load('panel')
    await d.focusEnd('composer')
    await d.type('@ali')
    await d.press('Enter')
    await d.type('<@9> ')
    const pills = () =>
      [...window.__dc.composer().querySelectorAll('.chat-mention')].map((p) => p.textContent)
    const before = await d.evaluate(pills)
    await d.evaluate(() =>
      window.__dc.set.roster((r) => [
        ...r.map((c) => (c.id === 2 ? { ...c, name: 'alicia' } : c)),
        { id: 9, name: 'zed' }
      ])
    )
    await d.frames()
    const after = await d.evaluate(pills)
    await d.press('Control+a')
    const copied = await d.copy()
    const problems = []
    if (json(before) !== json(['@alice', '@unknown'])) problems.push(`before ${json(before)}`)
    if (json(after) !== json(['@alicia', '@zed'])) problems.push(`after ${json(after)}`)
    if (copied.text !== '@alicia @zed ') problems.push(`copy ${json(copied.text)}`)
    return problems.length ? fail(problems.join('; ')) : pass(`${json(before)} → ${json(after)}`)
  }
)

check(
  'disabled: not editable, shows the disabled placeholder; enabled again it edits',
  async (d) => {
    await d.load('panel')
    await d.evaluate(() => window.__dc.set.disabled(true))
    await d.frames()
    const placeholder = () => {
      const el = window.__dc.composer()
      return {
        editable: el.getAttribute('contenteditable'),
        text: getComputedStyle(el.querySelector('p'), '::before').content,
        opacity: getComputedStyle(el).opacity
      }
    }
    const off = await d.evaluate(placeholder)
    const box = await d.center('.chat-input-bar .composer-editor > .ProseMirror')
    await d.click(box.x, box.y)
    await d.type('x')
    const typedOff = await d.state('composer')
    await d.evaluate(() => window.__dc.set.disabled(false))
    await d.frames()
    const on = await d.evaluate(placeholder)
    await d.click(box.x, box.y)
    await d.type('y')
    const typedOn = await d.state('composer')
    const problems = []
    if (off.editable !== 'false') problems.push(`disabled contenteditable=${off.editable}`)
    if (off.text !== '"Join a channel to chat"') problems.push(`disabled placeholder ${off.text}`)
    if (off.opacity !== '0.45') problems.push(`disabled opacity ${off.opacity}`)
    if (typedOff.wire !== '') problems.push(`typed while disabled: ${json(typedOff.wire)}`)
    if (on.editable !== 'true' || on.text !== '"Message..."') problems.push(`enabled ${json(on)}`)
    if (typedOn.wire !== 'y') problems.push(`typed when enabled: ${json(typedOn.wire)}`)
    return problems.length ? fail(problems.join('; ')) : pass(`${off.text} → ${on.text}`)
  }
)

check(
  'a channel switch remounts the composer on that channel’s draft, mentions kept',
  async (d) => {
    await d.load('panel')
    await d.focusEnd('composer')
    await d.type('one @bo')
    await d.press('Enter')
    await d.evaluate(() => (window.__dc.composer().__first = true))
    await d.evaluate(() => window.__dc.set.channel('c2'))
    await d.frames()
    const c2 = await d.state('composer')
    const remounted = await d.evaluate(() => !window.__dc.composer().__first)
    await d.focusEnd('composer')
    await d.type('two')
    await d.evaluate(() => window.__dc.set.channel('c1'))
    await d.frames()
    const c1 = await d.state('composer')
    await d.evaluate(() => window.__dc.set.channel('c2'))
    await d.frames()
    const c2again = await d.state('composer')
    const problems = []
    if (!remounted) problems.push('the editor was not remounted')
    if (c2.wire !== '') problems.push(`c2 opened with ${json(c2.wire)}`)
    if (c1.wire !== 'one <@4> ' || json(c1.ids) !== json(['4']))
      problems.push(`c1 draft back as ${json(c1.wire)}`)
    if (c2again.wire !== 'two') problems.push(`c2 draft back as ${json(c2again.wire)}`)
    if (c1.from !== c1.size - 1) problems.push('caret not at the end of the restored draft')
    return problems.length
      ? fail(problems.join('; '))
      : pass(`c1 ${json(c1.wire)}, c2 ${json(c2again.wire)}`)
  }
)

// ── Markdown styled as it is typed ────────────────────────────────────────

// The computed look of the character after document position `pos` in an
// editor, and of its line.
function lookAt(which, pos) {
  const view = window.__dc[which]().editor.view
  let { node, offset } = view.domAtPos(pos, 1)
  while (node && node.nodeType === Node.ELEMENT_NODE) {
    node = node.childNodes[offset] || null
    offset = 0
  }
  if (node && node.nodeType === Node.TEXT_NODE && offset >= node.data.length) {
    const walker = document.createTreeWalker(view.dom, NodeFilter.SHOW_TEXT)
    walker.currentNode = node
    node = walker.nextNode()
    offset = 0
  }
  if (!node) return null
  const host = node.nodeType === Node.TEXT_NODE ? node.parentElement : node
  const line = host.closest('p')
  const cs = getComputedStyle(host)
  const ls = getComputedStyle(line)
  return {
    ch: node.nodeType === Node.TEXT_NODE ? node.data[offset] : null,
    classes: host.className,
    lineClasses: line.className,
    weight: Number(cs.fontWeight),
    italic: cs.fontStyle === 'italic',
    color: cs.color,
    decoration: cs.textDecorationLine,
    family: cs.fontFamily,
    size: cs.fontSize,
    background: cs.backgroundColor,
    lineBackground: ls.backgroundColor,
    lineFamily: ls.fontFamily,
    lineColor: ls.color,
    lineSize: ls.fontSize,
    bar: `${ls.borderLeftWidth} ${ls.borderLeftStyle}`,
    lineHeight: line.getBoundingClientRect().height
  }
}

// The theme's colours as computed values, to compare with.
function themeColors() {
  const probe = (css) => {
    const span = document.createElement('span')
    span.style.color = css
    document.body.appendChild(span)
    const value = getComputedStyle(span).color
    span.remove()
    return value
  }
  return {
    text: probe('var(--color-text)'),
    muted: probe('var(--color-text-muted)'),
    link: probe('var(--color-primary)'),
    tertiary: probe('var(--color-text-tertiary)'),
    hairline: (() => {
      const span = document.createElement('span')
      span.style.backgroundColor = 'var(--hairline)'
      document.body.appendChild(span)
      const value = getComputedStyle(span).backgroundColor
      span.remove()
      return value
    })()
  }
}

// Every character drawn in an editor, in order, with its width.
function drawnChars(which) {
  const el = window.__dc[which]()
  const out = []
  const walker = document.createTreeWalker(el, NodeFilter.SHOW_TEXT)
  for (let n = walker.nextNode(); n; n = walker.nextNode()) {
    for (let i = 0; i < n.data.length; i++) {
      const range = document.createRange()
      range.setStart(n, i)
      range.setEnd(n, i + 1)
      out.push({ ch: n.data[i], width: range.getBoundingClientRect().width })
    }
  }
  return out
}

const TRANSPARENT = 'rgba(0, 0, 0, 0)'
const mono = (family) => /monospace/.test(family)

// Looks of the characters at wire offsets `at` (indexes into `wire`).
async function looksAt(d, which, at) {
  const out = []
  for (const offset of at) {
    const pos = await d.evaluate(
      (w, o) => window.__dc.posAtWire(window.__dc[w](), o),
      which,
      offset
    )
    out.push(await d.evaluate(lookAt, which, pos))
  }
  return out
}

check(
  'typed **test** shows test in bold with both star pairs drawn and dimmed; the wire text is exactly **test**; deleting a closing star unbolds at once',
  async (d) => {
    await d.load('probe')
    await d.focusEnd('probe')
    await d.type('**test**')
    const st = await d.state('probe')
    const colors = await d.evaluate(themeColors)
    const looks = await looksAt(d, 'probe', [0, 1, 2, 3, 4, 5, 6, 7])
    const drawn = await d.evaluate(drawnChars, 'probe')
    const problems = []
    if (st.wire !== '**test**') problems.push(`wire ${json(st.wire)}`)
    if (drawn.map((c) => c.ch).join('') !== '**test**')
      problems.push(`drawn ${json(drawn.map((c) => c.ch).join(''))}`)
    for (const c of drawn)
      if (!(c.width > 1)) problems.push(`${json(c.ch)} drawn ${c.width}px wide`)
    looks.forEach((l, i) => {
      const star = i < 2 || i > 5
      if (l.weight < 700) problems.push(`${json(l.ch)} at ${i}: weight ${l.weight}`)
      if (star && l.color !== colors.muted)
        problems.push(`star ${i}: ${l.color}, muted is ${colors.muted}`)
      if (!star && l.color !== colors.text)
        problems.push(`${json(l.ch)}: ${l.color}, text is ${colors.text}`)
    })
    // One Backspace takes the last star: no bold in the same frame (the rest
    // is *test*, an italic, as the message would render).
    await d.press('Backspace')
    const after = await d.state('probe')
    const t = (await looksAt(d, 'probe', [2]))[0]
    if (after.wire !== '**test*') problems.push(`after Backspace ${json(after.wire)}`)
    if (t.weight >= 700) problems.push(`still bold after Backspace (weight ${t.weight})`)
    if (!t.italic) problems.push('*test* is not italic')
    return problems.length
      ? fail(problems.join('; '))
      : pass(
          `stars ${looks[0].color}, test weight ${looks[2].weight}; after Backspace weight ${t.weight}`
        )
  }
)

const KINDS_WIRE = [
  '`code` ~~strike~~ __under__ *it* [link](https://example.test)',
  '> quoted line',
  '```js',
  'const a = 1',
  '```',
  '# Heading',
  'plain line'
].join('\n')

check(
  'inline code, strike, underline, italic, a link, a quote line, a three-line fence and a heading each look as they render, at the normal size and line height',
  async (d) => {
    await d.load('probe')
    await d.evaluate((w) => window.__dc.handle.setWire(w), KINDS_WIRE)
    await d.frames()
    const w = KINDS_WIRE
    const at = {
      tick: w.indexOf('`'),
      code: w.indexOf('code'),
      strike: w.indexOf('strike'),
      under: w.indexOf('under'),
      it: w.indexOf('it*'),
      link: w.indexOf('link]'),
      url: w.indexOf('(https'),
      gt: w.indexOf('> quoted'),
      quoted: w.indexOf('quoted'),
      fenceOpen: w.indexOf('```js'),
      lang: w.indexOf('js\n'),
      fenceBody: w.indexOf('const'),
      fenceClose: w.lastIndexOf('```'),
      hash: w.indexOf('# Heading'),
      heading: w.indexOf('Heading'),
      plain: w.indexOf('plain')
    }
    const names = Object.keys(at)
    const looks = Object.fromEntries(
      (await looksAt(d, 'probe', Object.values(at))).map((l, i) => [names[i], l])
    )
    const colors = await d.evaluate(themeColors)
    const plain = looks.plain
    const problems = []
    const expect = (ok, what) => ok || problems.push(what)
    expect(plain.lineClasses === '' && plain.classes === '', `plain line styled: ${json(plain)}`)
    expect(
      mono(looks.code.family) &&
        looks.code.background !== TRANSPARENT &&
        looks.code.background === colors.hairline,
      `code ${json(looks.code)}`
    )
    expect(
      looks.tick.color === colors.muted && mono(looks.tick.family),
      `backtick ${json(looks.tick)}`
    )
    expect(looks.strike.decoration.includes('line-through'), `strike ${looks.strike.decoration}`)
    expect(looks.under.decoration.includes('underline'), `underline ${looks.under.decoration}`)
    expect(looks.it.italic, 'italic is not italic')
    expect(looks.link.color === colors.link, `link colour ${looks.link.color}`)
    expect(looks.url.color === colors.muted, `link url colour ${looks.url.color}`)
    expect(
      looks.quoted.lineClasses.includes('md-quote') &&
        // 3px, snapped to device pixels at the page's zoom.
        parseFloat(looks.quoted.bar) > 2.5 &&
        looks.quoted.bar.endsWith(' solid') &&
        looks.quoted.color === colors.tertiary,
      `quote ${json(looks.quoted)}`
    )
    expect(looks.gt.color === colors.muted, `quote marker ${looks.gt.color}`)
    for (const k of ['fenceOpen', 'fenceBody', 'fenceClose'])
      expect(
        mono(looks[k].lineFamily) &&
          looks[k].lineBackground !== TRANSPARENT &&
          looks[k].lineBackground === colors.hairline,
        `fence line ${k} ${json(looks[k])}`
      )
    expect(looks.fenceBody.color === colors.text, `fence body ${looks.fenceBody.color}`)
    expect(
      looks.fenceOpen.color === colors.muted && looks.lang.color === colors.muted,
      'fence markers'
    )
    expect(looks.heading.weight >= 700, `heading weight ${looks.heading.weight}`)
    expect(looks.hash.color === colors.muted, `heading # ${looks.hash.color}`)
    for (const k of names) {
      expect(
        looks[k].size === plain.size && looks[k].lineSize === plain.lineSize,
        `${k} size ${looks[k].size}`
      )
      expect(
        looks[k].lineHeight === plain.lineHeight,
        `${k} line ${looks[k].lineHeight}px, plain ${plain.lineHeight}px`
      )
    }
    return problems.length
      ? fail(problems.join('; '))
      : pass(`all at ${plain.size}, lines ${plain.lineHeight}px`)
  }
)

check(
  'a styled link is not a link: a click places the caret, navigates nowhere and opens nothing',
  async (d) => {
    await d.load('probe')
    const wire = 'see [link](https://example.test) and https://example.test/x'
    await d.evaluate((w) => window.__dc.handle.setWire(w), wire)
    await d.evaluate(() => {
      window.__dc.opened = []
      window.open = (...args) => (window.__dc.opened.push(args), null)
      window.__dc.alive = true
    })
    const before = await d.evaluate(() => location.href)
    const problems = []
    for (const word of ['link', 'example.test/x']) {
      const pos = await d.evaluate(
        (o) => window.__dc.posAtWire(window.__dc.probe(), o),
        wire.indexOf(word) + 1
      )
      const at = await pointAt(d, 'probe', pos)
      await d.click(at.x, at.y)
      await d.sleep(200)
      const after = await d.evaluate(() => ({
        href: location.href,
        alive: window.__dc?.alive === true,
        opened: window.__dc?.opened?.length ?? -1,
        anchors: window.__dc?.probe()?.querySelectorAll('a').length ?? -1,
        head: window.__dc?.probe()?.editor.state.selection.head
      }))
      if (!after.alive || after.href !== before)
        problems.push(`${word}: navigated to ${after.href}`)
      if (after.opened) problems.push(`${word}: opened a window`)
      if (after.anchors) problems.push(`${word}: ${after.anchors} <a> in the editor`)
      if (Math.abs(after.head - pos) > 1)
        problems.push(`${word}: caret at ${after.head}, clicked at ${pos}`)
    }
    const st = await d.state('probe')
    if (st.wire !== wire) problems.push(`text changed to ${json(st.wire)}`)
    return problems.length ? fail(problems.join('; ')) : pass('caret placed, nothing opened')
  }
)

// What the decorations in an editor wrap: [classes, text], in document order.
// Overlapping decorations share an element, their classes in any order.
function styledParts(which) {
  return [...window.__dc[which]().querySelectorAll('[class*="md-"]')].map((el) => [
    [...el.classList].sort().join(' '),
    el.textContent
  ])
}

check('a formatted message opened in the message editor is styled, its pill kept', async (d) => {
  await d.load('panel')
  await scrollRowTo(d, 'm24', 'middle')
  await openEditorOn(d, 'm24')
  const st = await d.state('messageEditor')
  const parts = await d.evaluate(styledParts, 'messageEditor')
  const expected = [
    ['md-marker md-strong', '**'],
    ['md-strong', 'bold'],
    ['md-marker md-strong', '**'],
    ['md-code md-marker', '`'],
    ['md-code', 'code'],
    ['md-code md-marker', '`'],
    ['md-del md-marker', '~~'],
    ['md-del', 'gone'],
    ['md-del md-marker', '~~'],
    ['md-quote', '> quoted'],
    ['md-marker', '>']
  ]
  const problems = []
  if (st.wire !== '**bold** `code` ~~gone~~ <@2>\n> quoted')
    problems.push(`loaded ${json(st.wire)}`)
  if (json(parts) !== json(expected)) problems.push(`styled ${json(parts)}`)
  const pill = await d.evaluate(
    () => window.__dc.messageEditor().querySelector('.chat-mention')?.textContent
  )
  if (pill !== '@alice') problems.push(`pill ${json(pill)}`)
  const b = (await looksAt(d, 'messageEditor', [2]))[0]
  if (b.weight < 700) problems.push(`bold weight ${b.weight}`)
  return problems.length ? fail(problems.join('; ')) : pass(`${parts.length} styled parts`)
})

check(
  'a mention pill inside bold or inline code is still a pill, and one Backspace deletes it, one undo restores it',
  async (d) => {
    await d.load('probe')
    const pillLook = () => {
      const p = window.__dc.probe().querySelector('.chat-mention')
      const cs = getComputedStyle(p)
      return {
        text: p.textContent,
        type: p.dataset.type,
        classes: p.className,
        background: cs.backgroundColor,
        color: cs.color,
        family: cs.fontFamily,
        weight: Number(cs.fontWeight)
      }
    }
    await d.evaluate(() => window.__dc.handle.setWire('<@2>'))
    const bare = await d.evaluate(pillLook)
    const problems = []
    for (const [wire, left, bold] of [
      ['**hi <@2> there**', '**hi  there**', true],
      ['`a <@2> b`', '`a  b`', false]
    ]) {
      await d.evaluate((w) => window.__dc.handle.setWire(w), wire)
      await d.frames()
      const look = await d.evaluate(pillLook)
      if (look.text !== '@alice' || look.type !== 'mention')
        problems.push(`${wire}: pill ${json(look)}`)
      if (
        look.background !== bare.background ||
        look.color !== bare.color ||
        look.family !== bare.family
      )
        problems.push(`${wire}: pill look ${json(look)} != ${json(bare)}`)
      if (bold && look.weight < 700)
        problems.push(`${wire}: pill in bold has weight ${look.weight}`)
      await d.focusEnd('probe')
      await d.evaluate(() => {
        const el = window.__dc.probe()
        window.__dc.select(el, window.__dc.mentionPos(el).after)
      })
      await d.press('Backspace')
      const after = await d.state('probe')
      if (after.wire !== left || after.ids.length)
        problems.push(`${wire}: Backspace left ${json(after.wire)}`)
      await d.press('Control+z')
      const undone = await d.state('probe')
      if (undone.wire !== wire || json(undone.ids) !== json(['2']))
        problems.push(`${wire}: undo gave ${json(undone.wire)}`)
    }
    return problems.length
      ? fail(problems.join('; '))
      : pass(`the pill keeps its look in bold and in code (${bare.background})`)
  }
)

const CARET_WIRE = ['**a** *b* `c` ~~d~~ __e__ [l](u) \\*x', '> q', '# h', '```', 'x', '```'].join(
  '\n'
)

check(
  'the arrow keys stop on both sides of every marker character, and typing there inserts there',
  async (d) => {
    await d.load('probe')
    const wire = CARET_WIRE
    await d.evaluate((w) => window.__dc.handle.setWire(w), wire)
    await d.focusEnd('probe')
    // The start of the box (setup); from there only arrow keys move the caret.
    await d.evaluate(() => window.__dc.select(window.__dc.probe(), 1))
    const caret = () => d.evaluate(() => window.__dc.caret(window.__dc.probe()))
    const problems = []
    for (let k = 0; k <= wire.length && problems.length < 5; k++) {
      if ((await caret()) !== k) {
        problems.push(`ArrowRight reached ${await caret()}, expected ${k}`)
        break
      }
      await d.press('X')
      const typed = await d.state('probe')
      const want = wire.slice(0, k) + 'X' + wire.slice(k)
      if (typed.wire !== want) problems.push(`typed at ${k}: ${json(typed.wire)}`)
      await d.press('Backspace')
      const back = await d.state('probe')
      if (back.wire !== wire) problems.push(`Backspace at ${k + 1}: ${json(back.wire)}`)
      if (k < wire.length) await d.press('ArrowRight')
    }
    for (let k = wire.length; k > 0 && problems.length < 5; k--) {
      await d.press('ArrowLeft')
      if ((await caret()) !== k - 1) problems.push(`ArrowLeft from ${k} reached ${await caret()}`)
    }
    return problems.length
      ? fail(problems.join('; '))
      : pass(`${wire.length + 1} caret positions, typed at each`)
  }
)

check('a selection across styled text copies exactly its source', async (d) => {
  await d.load('probe')
  const wire = 'a **bold** `code` [l](u)\n> q\n```\nx\n```'
  await d.evaluate((w) => window.__dc.handle.setWire(w), wire)
  await d.focusEnd('probe')
  await d.press('Control+a')
  const all = await d.copy()
  const from = wire.indexOf('ld**')
  const to = wire.indexOf('> q') + 2
  await d.evaluate(
    (f, t) => {
      const el = window.__dc.probe()
      window.__dc.select(el, window.__dc.posAtWire(el, f), window.__dc.posAtWire(el, t))
    },
    from,
    to
  )
  const part = await d.copy()
  const problems = []
  if (all.text !== wire) problems.push(`all: ${json(all.text)}`)
  if (part.text !== wire.slice(from, to))
    problems.push(`part: ${json(part.text)} != ${json(wire.slice(from, to))}`)
  return problems.length ? fail(problems.join('; ')) : pass(json(part.text))
})

check('typing **a** then undoing and redoing steps as it does without styling', async (d) => {
  await d.load('probe')
  const walk = async () => {
    await d.evaluate(() => window.__dc.handle.clear())
    await d.focusEnd('probe')
    await d.type('**a**')
    // Past the history's grouping delay, so the typing is two undo steps.
    await d.sleep(700)
    await d.type(' b')
    const seen = [(await d.state('probe')).wire]
    for (let i = 0; i < 4; i++) {
      await d.press('Control+z')
      seen.push((await d.state('probe')).wire)
    }
    for (let i = 0; i < 4; i++) {
      await d.press('Control+y')
      seen.push((await d.state('probe')).wire)
    }
    return seen
  }
  const styledRun = await walk()
  const wasStyled = await d.evaluate(
    () => window.__dc.probe().querySelectorAll('.md-strong').length
  )
  await d.evaluate(() => {
    window.__dc.probe().editor.unregisterPlugin('composerMarkdownStyle')
  })
  const plainRun = await walk()
  const stillStyled = await d.evaluate(
    () => window.__dc.probe().querySelectorAll('.md-strong').length
  )
  const problems = []
  if (!wasStyled) problems.push('the styled run showed no bold')
  if (stillStyled) problems.push('the plain run still styled')
  if (json(styledRun) !== json(plainRun))
    problems.push(`styled ${json(styledRun)} != plain ${json(plainRun)}`)
  return problems.length ? fail(problems.join('; ')) : pass(json(styledRun))
})

check('every line is the same height, styled or not', async (d) => {
  await d.load('probe')
  const wire = [
    'plain',
    '**bold**',
    '*italic*',
    '`code`',
    '~~strike~~',
    '__under__',
    '[link](https://example.test)',
    '# heading',
    '> quote',
    '```',
    'fenced',
    '',
    '```',
    '**<@2> in bold**',
    '`<@2> in code`',
    '> `code` in a quote'
  ].join('\n')
  await d.evaluate((w) => window.__dc.handle.setWire(w), wire)
  await d.frames()
  const heights = await d.evaluate(() =>
    [...window.__dc.probe().querySelectorAll('p')].map((p) => [
      p.className,
      p.getBoundingClientRect().height
    ])
  )
  const lines = wire.split('\n')
  const plain = heights[0][1]
  const off = heights
    .map(([c, h], i) => [`${json(lines[i])} ${h}px (${c})`, h])
    .filter(([, h]) => h !== plain)
    .map(([text]) => text)
  const problems = []
  if (heights.length !== lines.length) problems.push(`${heights.length} lines drawn`)
  if (!heights.some(([c]) => c.includes('md-code-block'))) problems.push('the fence is not styled')
  if (off.length) problems.push(`not ${plain}px: ${off.join(', ')}`)
  return problems.length
    ? fail(problems.join('; '))
    : pass(`${heights.length} lines, all ${plain}px`)
})

check(
  'an IME composition inside **…**, and one that types the closing **, complete as typed and end styled',
  async (d) => {
    await d.load('probe')
    const problems = []
    const seen = []
    const cases = [
      // [start wire, caret wire offset, composition steps, commit, result, a bold offset]
      ['**ab**', 3, ['に', 'にほ'], '日本', '**a日本b**', 3],
      ['**test', 6, ['*', '**'], '**', '**test**', 2],
      ['test**', 0, ['*', '**'], '**', '**test**', 2]
    ]
    for (const [start, at, steps, commit, result, boldAt] of cases) {
      await d.evaluate((w) => window.__dc.handle.setWire(w), start)
      await d.focusEnd('probe')
      await d.evaluate((o) => {
        const el = window.__dc.probe()
        window.__dc.select(el, window.__dc.posAtWire(el, o))
      }, at)
      const mark = await d.evaluate(() => window.__dc.log.length)
      for (const step of steps) await d.compose(step)
      const composing = await d.evaluate(() => window.__dc.probe().editor.view.composing)
      const mid = await d.state('probe')
      const midWeight = (await looksAt(d, 'probe', [boldAt]))[0].weight
      await d.insertText(commit)
      await d.sleep(60)
      await d.frames()
      const after = await d.state('probe')
      const events = await d.evaluate(
        (m) =>
          window.__dc.log
            .slice(m)
            .filter((e) => e.type.startsWith('composition'))
            .map((e) => e.type),
        mark
      )
      const look = (await looksAt(d, 'probe', [boldAt]))[0]
      const drawn = (await d.evaluate(drawnChars, 'probe')).map((c) => c.ch).join('')
      const name = `${json(start)} + ${json(commit)}`
      seen.push(`${name} → ${json(after.wire)} (mid ${json(mid.wire)}, weight ${midWeight})`)
      if (!composing) problems.push(`${name}: composition did not start`)
      if (after.wire !== result)
        problems.push(`${name}: ${json(after.wire)}, expected ${json(result)}`)
      if (drawn !== result) problems.push(`${name}: drawn ${json(drawn)}`)
      if (
        events[0] !== 'compositionstart' ||
        events.at(-1) !== 'compositionend' ||
        events.filter((e) => e === 'compositionend').length !== 1
      )
        problems.push(`${name}: events ${events.join(',')}`)
      if (look.weight < 700)
        problems.push(`${name}: not bold after the composition (${look.weight})`)
      if (await d.evaluate(() => window.__dc.probe().editor.view.composing))
        problems.push(`${name}: still composing`)
    }
    return problems.length
      ? fail(`${problems.join('; ')} [${seen.join('; ')}]`)
      : pass(seen.join('; '))
  }
)

// Chat text with markdown on every line, to the server's message limit.
const LONG_WIRE = (() => {
  const block =
    'so **this** is `code` and _that_, ~~gone~~ see [here](https://example.test) <@2>\n> quoted\n```\nconst a = 1\n```\n# heading\n'
  let text = ''
  while (text.length < 16384) text += block
  return text.slice(0, 16384)
})()

// Load `wire` into the probe, type 20 letters at its end, and return the
// time each keystroke's transaction took (sorted, ms). One keystroke and a
// pause first, so a slow first parse (code not yet optimised) does not decide
// whether styling waits.
async function typingTimes(d, wire) {
  await d.evaluate((w) => window.__dc.handle.setWire(w), wire)
  await d.focusEnd('probe')
  await d.type('w')
  await d.sleep(400)
  await d.evaluate(() => {
    const view = window.__dc.probe().editor.view
    const dispatch = view.dispatch.bind(view)
    window.__dc.dispatchTimes = []
    view.dispatch = (tr) => {
      const t0 = performance.now()
      dispatch(tr)
      if (tr.docChanged) window.__dc.dispatchTimes.push(performance.now() - t0)
    }
  })
  await d.type('abcdefghijklmnopqrst')
  return d.evaluate(() => window.__dc.dispatchTimes.slice().sort((a, b) => a - b))
}

const median = (times) => times[Math.floor(times.length / 2)]

const unstyle = (d) =>
  d.evaluate(() => {
    window.__dc.probe().editor.unregisterPlugin('composerMarkdownStyle')
  })

check(
  'typing at the end of a 16,384-character message stays within a frame per keystroke',
  async (d) => {
    await d.load('probe')
    const styled = await typingTimes(d, LONG_WIRE)
    await unstyle(d)
    const plain = await typingTimes(d, LONG_WIRE)
    const detail = `median ${median(styled).toFixed(1)} ms (unstyled ${median(plain).toFixed(1)}), worst ${styled.at(-1).toFixed(1)} ms (unstyled ${plain.at(-1).toFixed(1)}), ${styled.length} keystrokes`
    if (styled.length !== 20) return fail(`${styled.length} keystrokes measured: ${detail}`)
    return median(styled) <= 16 ? pass(detail) : fail(detail)
  }
)

// How long after the last key the character at wire offset `offset` turns
// bold (null if not within `timeout` ms).
function boldAfter(offset, timeout) {
  const el = window.__dc.probe()
  const view = el.editor.view
  const weight = () => {
    let { node, offset: at } = view.domAtPos(window.__dc.posAtWire(el, offset), 1)
    while (node && node.nodeType === Node.ELEMENT_NODE) {
      node = node.childNodes[at] || null
      at = 0
    }
    const host = node?.nodeType === Node.TEXT_NODE ? node.parentElement : node
    return host ? Number(getComputedStyle(host).fontWeight) : 0
  }
  const start = window.__dc.lastKey
  return new Promise((resolve) => {
    const step = () => {
      if (weight() >= 700) resolve(performance.now() - start)
      else if (performance.now() - start > timeout) resolve(null)
      else requestAnimationFrame(step)
    }
    step()
  })
}

check(
  'in one unbroken 16,384-character word a keystroke adds under 8 ms, and bold typed there shows once typing pauses',
  async (d) => {
    await d.load('probe')
    const word = 'a'.repeat(16384)
    const styled = await typingTimes(d, word)
    // Bold typed while the parse waits shows after the pause.
    await d.evaluate(() => {
      window.__dc
        .probe()
        .addEventListener('keydown', () => (window.__dc.lastKey = performance.now()))
    })
    await d.type('**x**')
    const shownAfter = await d.evaluate(boldAfter, word.length + 1 + 20 + 2, 1000)
    const wire = (await d.state('probe')).wire
    await unstyle(d)
    const plain = await typingTimes(d, word)
    const added = median(styled) - median(plain)
    const detail = `added ${added.toFixed(1)} ms (median ${median(styled).toFixed(1)}, unstyled ${median(plain).toFixed(1)}; worst ${styled.at(-1).toFixed(1)}), bold ${shownAfter == null ? 'never' : `${Math.round(shownAfter)} ms`} after the last key`
    const problems = []
    if (styled.length !== 20) problems.push(`${styled.length} keystrokes measured`)
    if (!(added < 8)) problems.push(`a keystroke adds ${added.toFixed(1)} ms`)
    if (!wire.endsWith('**x**')) problems.push(`wire ends ${json(wire.slice(-8))}`)
    if (shownAfter == null || shownAfter > 300) problems.push('the bold did not show within 300 ms')
    return problems.length ? fail(`${problems.join('; ')} (${detail})`) : pass(detail)
  }
)
