// Electron side of the composer DOM checks; started by run.mjs. Every input
// goes through Chromium's own pipeline: CDP key, mouse, drag and IME events,
// and the system clipboard read by a real Ctrl+V.
import { mkdtempSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'

import { app, BrowserWindow, clipboard, ClipboardItem } from 'electron'

import { checks } from './checks.mjs'

// A throwaway profile, never the user's.
app.setPath('userData', mkdtempSync(join(tmpdir(), 'pylon-composer-dom-check-')))

const KEYS = {
  Enter: { code: 'Enter', keyCode: 13, text: '\r' },
  Backspace: { code: 'Backspace', keyCode: 8 },
  Delete: { code: 'Delete', keyCode: 46 },
  Escape: { code: 'Escape', keyCode: 27 },
  Tab: { code: 'Tab', keyCode: 9 },
  ArrowUp: { code: 'ArrowUp', keyCode: 38 },
  ArrowDown: { code: 'ArrowDown', keyCode: 40 },
  ArrowLeft: { code: 'ArrowLeft', keyCode: 37 },
  ArrowRight: { code: 'ArrowRight', keyCode: 39 },
  Home: { code: 'Home', keyCode: 36 },
  End: { code: 'End', keyCode: 35 },
  // The key an IME reports while it handles the keystroke itself.
  Process: { code: 'Enter', keyCode: 229 }
}
const MODIFIERS = { Alt: 1, Control: 2, Meta: 4, Shift: 8 }

function driver(win) {
  const wc = win.webContents
  const cdp = (method, params = {}) => wc.debugger.sendCommand(method, params)

  const evaluate = (fn, ...args) => wc.executeJavaScript(`(${fn})(...${JSON.stringify(args)})`)
  const frames = (n = 2) =>
    evaluate(
      (count) =>
        new Promise((resolve) => {
          const step = (left) => (left ? requestAnimationFrame(() => step(left - 1)) : resolve())
          step(count)
        }),
      n
    )
  const sleep = (ms) => new Promise((r) => setTimeout(r, ms))

  async function waitFor(fn, args = [], timeout = 3000) {
    const end = Date.now() + timeout
    for (;;) {
      const value = await evaluate(fn, ...args)
      if (value) return value
      if (Date.now() > end) throw new Error(`timed out waiting for ${fn}`)
      await sleep(20)
    }
  }

  async function load(mode) {
    await win.loadFile(process.env.DC_DIST + '/index.html', { query: { mode } })
    await cdp('Emulation.setFocusEmulationEnabled', { enabled: true })
    await waitFor(() => window.__dc?.ready && document.fonts.status === 'loaded')
    await frames()
  }

  // One key, e.g. 'Enter', 'Shift+Backspace', 'Control+v', 'a', '@'.
  async function press(combo) {
    const parts = combo === '+' ? ['+'] : combo.split('+')
    const name = parts.pop()
    const modifiers = parts.reduce((m, p) => m | MODIFIERS[p], 0)
    const named = KEYS[name]
    let event
    if (named) {
      const text = named.text && !(modifiers & ~MODIFIERS.Shift) ? named.text : undefined
      const key = name === 'Process' ? 'Process' : name
      event = { key, code: named.code, windowsVirtualKeyCode: named.keyCode, text }
    } else {
      const upper = name.toUpperCase()
      const letter = /^[a-z]$/i.test(name)
      const text = modifiers & ~MODIFIERS.Shift ? undefined : name
      event = {
        key: name,
        code: letter ? `Key${upper}` : undefined,
        windowsVirtualKeyCode: letter ? upper.charCodeAt(0) : 0,
        text
      }
    }
    const base = { modifiers, nativeVirtualKeyCode: event.windowsVirtualKeyCode, ...event }
    await cdp('Input.dispatchKeyEvent', {
      ...base,
      type: event.text ? 'keyDown' : 'rawKeyDown',
      unmodifiedText: event.text
    })
    await cdp('Input.dispatchKeyEvent', { ...base, type: 'keyUp', text: undefined })
    await frames(1)
  }

  // Typed one key at a time, as a keyboard would.
  async function type(text) {
    for (const ch of text) await press(ch)
    await frames()
  }

  // Text from outside the keyboard (an emoji picker, an IME commit).
  async function insertText(text) {
    await cdp('Input.insertText', { text })
    await frames()
  }

  async function mouse(type, x, y, button = 'left') {
    await cdp('Input.dispatchMouseEvent', {
      type,
      x,
      y,
      button,
      buttons: type === 'mousePressed' ? (button === 'right' ? 2 : 1) : 0,
      clickCount: 1
    })
  }

  async function click(x, y, button = 'left') {
    await mouse('mouseMoved', x, y)
    await mouse('mousePressed', x, y, button)
    await mouse('mouseReleased', x, y, button)
    await frames()
  }

  async function center(selector) {
    return waitFor(
      (sel) => {
        const el = document.querySelector(sel)
        if (!el) return null
        const r = el.getBoundingClientRect()
        return { x: r.left + r.width / 2, y: r.top + r.height / 2 }
      },
      [selector]
    )
  }

  // Real paste: the system clipboard, then Ctrl+V. `png` is image bytes.
  async function paste({ text, html, png }) {
    const items = {}
    if (text != null) items['text/plain'] = text
    if (html != null) items['text/html'] = html
    if (png) items['image/png'] = new Blob([png], { type: 'image/png' })
    clipboard.clear()
    await clipboard.write([new ClipboardItem(items)])
    await press('Control+v')
    await frames()
  }

  async function copy() {
    clipboard.clear()
    await press('Control+c')
    let html = ''
    for (const item of await clipboard.read()) {
      if (item.types.includes('text/html')) html = await (await item.getType('text/html')).text()
    }
    return { text: await clipboard.readText(), html }
  }

  const dragData = (items, files) => ({
    items: Object.entries(items).map(([mimeType, data]) => ({ mimeType, data })),
    ...(files ? { files } : {}),
    dragOperationsMask: 1 | 16
  })

  async function dragEvents(x, y, data) {
    for (const type of ['dragEnter', 'dragOver', 'drop'])
      await cdp('Input.dispatchDragEvent', { type, x, y, data })
  }

  // A drag from outside the page (another app, a file manager) dropped at x, y:
  // the page gets trusted dragenter, dragover and drop events. `items` maps
  // MIME types to their data, `files` are paths on disk.
  async function drop(x, y, { items = {}, files } = {}) {
    await dragEvents(x, y, dragData(items, files))
    await frames()
  }

  // A real drag inside the page: press at `from`, move to `to` with the button
  // held, so Chromium starts the drag (the page's own dragstart fills the drag
  // data). The drag is handed to us instead of the OS's drag loop, and dropped
  // at `to` with exactly the data the page put in it, which is returned.
  async function dragTo(from, to) {
    await cdp('Input.setInterceptDrags', { enabled: true })
    let onMessage
    const intercepted = new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error('the drag never started')), 3000)
      onMessage = (_event, method, params) => {
        if (method !== 'Input.dragIntercepted') return
        clearTimeout(timer)
        resolve(params.data)
      }
      wc.debugger.on('message', onMessage)
    })
    const held = { button: 'left', buttons: 1, clickCount: 1 }
    try {
      await cdp('Input.dispatchMouseEvent', { type: 'mouseMoved', x: from.x, y: from.y })
      await cdp('Input.dispatchMouseEvent', { type: 'mousePressed', x: from.x, y: from.y, ...held })
      for (let i = 1; i <= 8; i++) {
        const x = from.x + ((to.x - from.x) * i) / 8
        const y = from.y + ((to.y - from.y) * i) / 8
        await cdp('Input.dispatchMouseEvent', { type: 'mouseMoved', x, y, ...held })
      }
      const data = await intercepted
      await dragEvents(to.x, to.y, data)
      await cdp('Input.dispatchMouseEvent', { type: 'mouseReleased', x: to.x, y: to.y, ...held })
      await frames()
      return data
    } finally {
      wc.debugger.off('message', onMessage)
      await cdp('Input.setInterceptDrags', { enabled: false })
    }
  }

  // A file for a drop, in the built page's folder (rebuilt on every run).
  function writeFile(name, bytes) {
    const path = join(process.env.DC_DIST, name)
    writeFileSync(path, bytes)
    return path
  }

  async function compose(text) {
    await cdp('Input.imeSetComposition', {
      text,
      selectionStart: text.length,
      selectionEnd: text.length
    })
    await frames()
  }

  // Focus an editor (setup, not under test) with the caret at its end.
  async function focusEnd(which) {
    await evaluate((w) => {
      const el = window.__dc[w]()
      el.editor.view.focus()
      el.editor.commands.setTextSelection(el.editor.state.doc.content.size - 1)
    }, which)
    await frames()
  }

  const state = (which) => evaluate((w) => window.__dc.state(window.__dc[w]()), which)
  const log = (type) => evaluate((t) => window.__dc.log.filter((e) => !t || e.type === t), type)

  return {
    cdp,
    evaluate,
    frames,
    sleep,
    waitFor,
    load,
    press,
    type,
    insertText,
    mouse,
    click,
    center,
    paste,
    copy,
    drop,
    dragTo,
    writeFile,
    compose,
    focusEnd,
    state,
    log,
    clipboard
  }
}

app.whenReady().then(async () => {
  const win = new BrowserWindow({
    width: 900,
    height: 700,
    show: true,
    webPreferences: { backgroundThrottling: false, spellcheck: false }
  })
  win.webContents.debugger.attach('1.3')
  win.webContents.on('console-message', (e) => {
    if (e.level === 'error') console.log(`  [page error] ${e.message}`)
  })
  const d = driver(win)
  const filter = process.env.DC_FILTER
  let failed = 0
  let ran = 0
  for (const [name, run] of checks) {
    if (filter && !name.includes(filter)) continue
    ran++
    let result
    try {
      result = await run(d)
    } catch (err) {
      result = { ok: false, detail: `threw: ${err.stack || err}` }
    }
    if (!result.ok) failed++
    console.log(
      `${result.ok ? 'PASS' : 'FAIL'}  ${name}${result.detail ? `  — ${result.detail}` : ''}`
    )
  }
  console.log(`${ran - failed}/${ran} passed`)
  app.exit(failed ? 1 : 0)
})
