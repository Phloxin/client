// The bundles' side of the bridge (ui/shared/bridge.js), loaded through node:vm as the bundle's
// frame would run it.
import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import test from 'node:test'
import vm from 'node:vm'

const PNG = new Uint8Array([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 1, 2, 3])
const bridgeCode = readFileSync(new URL('../ui/shared/bridge.js', import.meta.url), 'utf8')

function loadBridge() {
  const posted = []
  let onMessage = null
  const parent = { postMessage: (m) => posted.push(m) }
  const context = {
    parent,
    TextDecoder,
    TextEncoder,
    addEventListener: (type, fn) => {
      if (type === 'message') onMessage = fn
    }
  }
  context.window = context
  vm.createContext(context)
  vm.runInContext(bridgeCode, context)
  return {
    bridge: context.bridge,
    posted,
    reply: (data, source = parent) => onMessage({ source, data })
  }
}

const watch = (promise) => {
  const out = { state: 'pending', reason: undefined }
  promise.then(
    () => (out.state = 'resolved'),
    (reason) => Object.assign(out, { state: 'rejected', reason })
  )
  return out
}

test('bridge.exportImage posts the export and settles on the shell answer for its id', async () => {
  const b = loadBridge()
  const saved = watch(b.bridge.exportImage('save', 'a.png', PNG))
  const shared = watch(b.bridge.exportImage('share', 'whiteboard.png', PNG))
  const lost = watch(b.bridge.exportImage('save', 'b.png', PNG))
  assert.deepEqual(
    b.posted.map((m) => [m.type, m.op, m.id, m.name, m.data === PNG]),
    [
      ['export', 'save', 1, 'a.png', true],
      ['export', 'share', 2, 'whiteboard.png', true],
      ['export', 'save', 3, 'b.png', true]
    ]
  )
  b.reply({ type: 'export', id: 2, ok: false, error: 'export_too_large' })
  b.reply({ type: 'export', id: 1, ok: true }, {})
  b.reply({ type: 'export', id: 9, ok: true })
  await new Promise((resolve) => setImmediate(resolve))
  assert.deepEqual(shared, { state: 'rejected', reason: 'export_too_large' })
  assert.equal(saved.state, 'pending', 'an answer from anything but the parent is ignored')
  b.reply({ type: 'export', id: 1, ok: true })
  b.reply({ type: 'export', id: 1, ok: false, error: 'canceled' })
  b.reply({ type: 'export', id: 3, ok: false })
  await new Promise((resolve) => setImmediate(resolve))
  assert.equal(saved.state, 'resolved')
  assert.deepEqual(lost, { state: 'rejected', reason: 'export_failed' })
})
