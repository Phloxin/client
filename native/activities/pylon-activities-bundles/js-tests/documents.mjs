// Runs the whole pages as the client gets them. Not one of the tests `node --test` finds: the crate's own
// tests write the pages to a folder and run this with it as the argument.
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { join } from 'node:path'
import vm from 'node:vm'

import { EMBED, fakeDocument, fakeWindow } from './fakes.mjs'

const folder = process.argv[2]

// The page's module run over stand-ins for the browser, posting to a stand-in for the native
// side.
function run(name, ids) {
  const html = readFileSync(join(folder, name), 'utf8')
  const text = (open) => {
    const at = html.indexOf(open)
    assert.ok(at >= 0, `${name} has ${open}`)
    return html.slice(at + open.length, html.indexOf('</script>', at))
  }
  const start = text('<script id="start" type="application/json">')
  const script = text('<script type="module">')
  assert.ok(!/^\s*(import|export)\b/m.test(script), name)
  const page = fakeDocument(ids)
  const document = {
    ...page,
    getElementById: (id) => (id === 'start' ? { textContent: start } : page.getElementById(id))
  }
  const window = fakeWindow()
  const posted = []
  window.pylonHost = {
    post(json, buffer) {
      assert.ok(buffer === undefined || Object.prototype.toString.call(buffer) === '[object ArrayBuffer]')
      posted.push(JSON.parse(json))
    }
  }
  const console = { warn: assert.fail }
  // A module is strict code with names of its own.
  vm.runInNewContext(`'use strict';{${script}\n}`, {
    window,
    document,
    console,
    navigator: { language: 'en' },
    setTimeout,
    clearTimeout,
    setInterval,
    clearInterval
  })
  return { window, page, posted, start: JSON.parse(start) }
}

for (const id of ['chess', 'watch_together']) {
  const { window, page, posted, start } = run(`${id}.html`, ['bundle', 'player'])
  const bundle = page.getElementById('bundle')
  assert.equal(bundle.srcdoc, readFileSync(join(folder, `${id}.srcdoc`), 'utf8'))
  assert.equal(start.player != null, id === 'watch_together')
  assert.equal(page.vars['--color-background-soft'], 'a "<b>" </script>')
  window.fire('message', { source: bundle.contentWindow, data: { type: 'ready' } })
  assert.deepEqual(posted, [{ from: 'bundle', message: { type: 'ready' } }])
  if (id !== 'watch_together') continue
  assert.deepEqual(start.player, { volume: 100, muted: true, captions: true })
  const load = { type: 'player', op: 'load', videoId: 'M7lc1UVf-VE', startMs: 0, play: true }
  window.fire('message', { source: bundle.contentWindow, data: load })
  assert.ok(page.created[0].src.startsWith(`${EMBED}/embed/M7lc1UVf-VE?`))
}

const { window, page, posted } = run('video.html', ['video'])
const video = page.getElementById('video')
assert.ok(video.src.startsWith(`${EMBED}/embed/M7lc1UVf-VE?`))
const data = JSON.stringify({ event: 'onError', info: 150 })
window.fire('message', { source: video.contentWindow, origin: EMBED, data })
assert.deepEqual(posted[0], { from: 'shell', message: { type: 'error', code: 150 } })
