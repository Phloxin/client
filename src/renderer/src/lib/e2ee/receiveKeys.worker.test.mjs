// Native receivers through index.js and worker.js, both run in this process. The worker's WASM is
// the stand-in of harness/fakePkg.mjs, to go through group changes without a delivery service, or
// the built package (npm run build:e2ee) for the tests of the binding, which are skipped without it.
//   node --test src/renderer/src/lib/e2ee/receiveKeys.worker.test.mjs
import assert from 'node:assert/strict'
import { existsSync } from 'node:fs'
import { mkdtemp, readFile, rm, writeFile } from 'node:fs/promises'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import test from 'node:test'
import { fileURLToPath, pathToFileURL } from 'node:url'

import { counts, fakeKey } from './harness/fakePkg.mjs'

const RETIRE_AFTER_MS = 10_000

const here = new URL('./', import.meta.url)
const pkgDir = fileURLToPath(new URL('./pkg/', import.meta.url))
const builtPkg = existsSync(join(pkgDir, 'pylon_e2ee.js'))
  ? false
  : 'no built package: npm run build:e2ee'

// A node's external sender (a public key and the node's credential), as GroupParams carries it.
// Founding a group only stores it, so any valid one does.
const EXTERNAL_SENDER = Buffer.from(
  '20b58751b5de301ae58742caa9ea8d924ead412d14cba40ea904f980f7c81c9fc200010a70796c6f6e2d6e6f6465',
  'hex'
)
const PARAMS = { ciphersuite: 1, external_sender: EXTERNAL_SENDER.toString('base64'), format: 1 }

const b64 = (text) => Buffer.from(text).toString('base64')
const welcome = (epoch, group, members) => ({
  Welcome: { epoch, welcome: b64(JSON.stringify({ group, members })), ratchet_tree: '' }
})
const commit = (epoch, members) => ({ Commit: { epoch, commit: b64(JSON.stringify({ members })) } })
const execute = (epoch) => ({ Execute: { epoch } })

let scratch
let copies = 0
// Every key any receiver was given, to look for in what was logged.
const keysGiven = new Set()
const logged = []
const consoleMethods = ['log', 'info', 'warn', 'error', 'debug']
const realConsole = {}

test.before(async () => {
  scratch = await mkdtemp(join(tmpdir(), 'pylon-e2ee-receive-'))
  for (const name of consoleMethods) {
    realConsole[name] = console[name]
    console[name] = (...args) => logged.push(args.map(String).join(' '))
  }
})

test.after(async () => {
  for (const name of consoleMethods) console[name] = realConsole[name]
  await rm(scratch, { recursive: true, force: true })
})

function replaceOnce(source, from, to) {
  assert.ok(source.includes(from), `expected ${from}`)
  return source.replace(from, to)
}

// Writes a copy of `file` with its imports pointed at real paths, and returns its URL.
async function copy(file, rewrite) {
  const source = rewrite(await readFile(new URL(file, here), 'utf8')).replace(
    /from '\.\/(\w+\.js)'/g,
    (_, name) => `from '${new URL(name, here).href}'`
  )
  const path = join(scratch, `${copies++}-${file}`)
  await writeFile(path, source)
  return pathToFileURL(path).href
}

function workerCopy(real) {
  return copy('worker.js', (source) => {
    const pkg = real
      ? pathToFileURL(join(pkgDir, 'pylon_e2ee.js')).href
      : new URL('./harness/fakePkg.mjs', here).href
    source = replaceOnce(source, "from './pkg/pylon_e2ee.js'", `from '${pkg}'`)
    const wasm = join(pkgDir, 'pylon_e2ee_bg.wasm')
    return replaceOnce(
      source,
      "import wasmUrl from './pkg/pylon_e2ee_bg.wasm?url'",
      real
        ? `const wasmUrl = await (await import('node:fs/promises')).readFile(${JSON.stringify(wasm)})`
        : 'const wasmUrl = null'
    )
  })
}

function indexCopy() {
  return copy('index.js', (source) => {
    source = replaceOnce(
      source,
      "import E2eeWorker from './worker.js?worker'",
      'const E2eeWorker = globalThis.__pylonTestWorker'
    )
    return replaceOnce(
      source,
      "from '../soup/protocol'",
      `from '${new URL('../soup/protocol.js', here).href}'`
    )
  })
}

// Lets every message in flight between the two sides arrive and be handled.
async function settle() {
  for (let i = 0; i < 50; i++) await new Promise((resolve) => setImmediate(resolve))
}

// A fresh index.js and worker.js joined by a message channel as a browser's would be. `t` mocks
// setTimeout for the test, so the retire timer runs when the test says and no timer outlives it.
async function start(t, { real = false } = {}) {
  t.mock.timers.enable({ apis: ['setTimeout'] })
  counts.exported = 0
  counts.freed = 0
  const fromWorker = []
  let main = null
  globalThis.self = globalThis
  globalThis.postMessage = (message) => {
    const data = structuredClone(message)
    fromWorker.push(data)
    setImmediate(() => main?.onmessage?.({ data }))
  }
  await import(await workerCopy(real))
  const handle = globalThis.onmessage
  globalThis.__pylonTestWorker = class {
    constructor() {
      main = this
    }
    postMessage(message) {
      const data = structuredClone(message)
      setImmediate(() => handle({ data }))
    }
  }
  globalThis.RTCRtpScriptTransform ??= class {}
  const e2ee = await import(await indexCopy())

  // What the receivers and the voice session saw, in the order they saw it.
  const timeline = []
  e2ee.setE2eeHandlers({
    request(request) {
      const type = Object.keys(request)[0]
      timeline.push(['request', type, request[type]?.epoch])
      return Promise.resolve()
    }
  })
  e2ee.setE2eeSelf('100')

  async function register(name) {
    const { engine } = await e2ee.e2eeReceiveKeys((change) => {
      if (change.key) keysGiven.add(change.key)
      timeline.push([name, change.type, change.sender, change.epoch])
    })
    return engine
  }
  return { e2ee, timeline, fromWorker, register }
}

// What the timeline shows for the receiver `name` adding the keys of `members` under `epoch`.
function adds(name, epoch, members) {
  return members.map((sender) => [name, 'add', sender, epoch])
}

// Each add carries the key the session holds for its sender and epoch of `group`.
function assertKeys(changes, group) {
  for (const change of changes) {
    if (change.type !== 'add') continue
    assert.equal(change.format, 1)
    assert.equal(
      change.key,
      Buffer.from(fakeKey(group, change.epoch, change.sender)).toString('base64')
    )
  }
}

function assertAllFreed() {
  assert.ok(counts.exported > 0)
  assert.equal(counts.freed, counts.exported)
}

function assertNoKeyLogged() {
  for (const key of keysGiven) {
    const hex = Buffer.from(key, 'base64').toString('hex')
    for (const line of logged) {
      assert.ok(!line.includes(key) && !line.includes(hex), 'a key reached a log')
    }
  }
}

// In a call at epoch 5 of group g1 with 101 and 102, sending under it.
async function inCall(e2ee) {
  e2ee.e2eeJoin(PARAMS)
  await settle()
  e2ee.e2eeGroupEvent(welcome(5, 'g1', ['100', '101', '102']))
  e2ee.e2eeGroupEvent(execute(5))
  await settle()
}

test("a receiver registered mid-call gets the other members' keys held, before its registration resolves", async (t) => {
  const { e2ee, timeline, fromWorker } = await start(t)
  await inCall(e2ee)
  // 103 joins: epoch 6 is entered, not yet sent under.
  e2ee.e2eeGroupEvent(commit(5, ['100', '101', '102', '103']))
  await settle()
  timeline.length = 0

  const changes = []
  const { engine } = await e2ee.e2eeReceiveKeys((change) => changes.push(change))
  // Nothing was awaited after the registration: everything below came before it resolved.
  assert.deepEqual(
    changes.map(({ type, sender, epoch }) => [type, sender, epoch]),
    [
      ['add', '101', 5],
      ['add', '102', 5],
      ['add', '101', 6],
      ['add', '102', 6],
      ['add', '103', 6]
    ]
  )
  for (const change of changes) keysGiven.add(change.key)
  assertKeys(changes, 'g1')
  const reply = fromWorker.find((m) => m.type === 'recv-keys-register')
  assert.equal(reply.engine, engine)

  // The session exported our own keys too (two epochs); the receiver is not given them.
  assert.equal(counts.exported, changes.length + 2)
  assertAllFreed()
  assertNoKeyLogged()
})

test('an epoch change: its keys come before Ready, and the old epoch goes when the worker retires it', async (t) => {
  const { e2ee, timeline, fromWorker, register } = await start(t)
  await inCall(e2ee)
  await register('r')
  timeline.length = 0

  e2ee.e2eeGroupEvent(commit(5, ['100', '101', '102', '103']))
  await settle()
  assert.deepEqual(timeline, [...adds('r', 6, ['101', '102', '103']), ['request', 'Ready', 6]])
  assertKeys(
    fromWorker.filter((m) => m.type === 'recv-keys').flatMap((m) => m.changes),
    'g1'
  )

  // Execute changes nothing a receiver holds: the old epoch's frames still arrive for a while.
  timeline.length = 0
  e2ee.e2eeGroupEvent(execute(6))
  await settle()
  assert.deepEqual(timeline, [])

  t.mock.timers.tick(RETIRE_AFTER_MS - 1)
  await settle()
  assert.deepEqual(timeline, [])
  t.mock.timers.tick(1)
  await settle()
  assert.deepEqual(timeline, [
    ['r', 'remove', '101', 5],
    ['r', 'remove', '102', 5]
  ])
  assertAllFreed()
  assertNoKeyLogged()
})

test('entering a fifth epoch tells the receiver of the one evicted', async (t) => {
  const { e2ee, timeline, register } = await start(t)
  await inCall(e2ee)
  await register('r')
  const members = ['100', '101']
  // Epochs 6, 7 and 8 entered and sent under; their retire timers do not run yet.
  for (const epoch of [5, 6, 7]) {
    e2ee.e2eeGroupEvent(commit(epoch, members))
    e2ee.e2eeGroupEvent(execute(epoch + 1))
  }
  await settle()
  timeline.length = 0

  e2ee.e2eeGroupEvent(commit(8, members))
  await settle()
  assert.deepEqual(timeline, [
    ['r', 'remove', '101', 5],
    ['r', 'remove', '102', 5],
    ...adds('r', 9, ['101']),
    ['request', 'Ready', 9]
  ])
  assertAllFreed()
  assertNoKeyLogged()
})

test('leaving, a removal, a move, another group and another account each tell remove-all', async (t) => {
  const { e2ee, timeline, register } = await start(t)
  await inCall(e2ee)
  await register('r')
  // What the receiver saw since the last look.
  const take = () => {
    const seen = timeline.filter(([who]) => who === 'r')
    timeline.length = 0
    return seen
  }
  timeline.length = 0

  e2ee.e2eeLeave()
  await settle()
  assert.deepEqual(take(), [['r', 'remove-all', undefined, undefined]])

  // Back in, then a commit that removes us.
  e2ee.e2eeJoin(PARAMS)
  e2ee.e2eeGroupEvent(welcome(3, 'g2', ['100', '104']))
  await settle()
  assert.deepEqual(take(), adds('r', 3, ['104']))
  e2ee.e2eeGroupEvent(commit(3, ['104']))
  await settle()
  assert.deepEqual(take(), [['r', 'remove-all', undefined, undefined]])

  // A move to another channel.
  e2ee.e2eeGroupEvent(welcome(4, 'g2', ['100', '104']))
  await settle()
  assert.deepEqual(take(), adds('r', 4, ['104']))
  e2ee.e2eeJoin(PARAMS, { move: true })
  await settle()
  assert.deepEqual(take(), [['r', 'remove-all', undefined, undefined]])

  // A Welcome into another group while in one: same epoch byte, other keys.
  e2ee.e2eeGroupEvent(welcome(1, 'g3', ['100', '105']))
  await settle()
  assert.deepEqual(take(), adds('r', 1, ['105']))
  e2ee.e2eeGroupEvent(welcome(1, 'g4', ['100', '106']))
  await settle()
  assert.deepEqual(take(), [['r', 'remove-all', undefined, undefined], ...adds('r', 1, ['106'])])

  // Another account on this client.
  e2ee.setE2eeSelf('200')
  await settle()
  assert.deepEqual(take(), [['r', 'remove-all', undefined, undefined]])
  assertAllFreed()
  assertNoKeyLogged()
})

test('the test modes hold no keys, and back in mls every key held comes again', async (t) => {
  const { e2ee, timeline, register } = await start(t)
  await inCall(e2ee)
  await register('r')
  timeline.length = 0
  globalThis.pylonE2ee.setMode('static')
  await settle()
  assert.deepEqual(timeline, [['r', 'remove-all', undefined, undefined]])
  timeline.length = 0
  globalThis.pylonE2ee.setMode('mls')
  await settle()
  assert.deepEqual(timeline, adds('r', 5, ['101', '102']))
  assertAllFreed()
  assertNoKeyLogged()
})

test('a released receiver hears nothing more, and the others carry on', async (t) => {
  const { e2ee, timeline, fromWorker, register } = await start(t)
  await inCall(e2ee)
  const first = await register('a')
  e2ee.e2eeGroupEvent(commit(5, ['100', '101', '102', '103']))
  await settle()
  // A second receiver gets the whole set held now, the first only the change.
  const second = await register('b')
  assert.deepEqual(
    timeline.filter(([who]) => who === 'a' || who === 'b'),
    [
      ...adds('a', 5, ['101', '102']),
      ...adds('a', 6, ['101', '102', '103']),
      ...adds('b', 5, ['101', '102']),
      ...adds('b', 6, ['101', '102', '103'])
    ]
  )
  timeline.length = 0

  e2ee.e2eeReleaseReceiveKeys(first)
  e2ee.e2eeGroupEvent(commit(6, ['100', '101']))
  e2ee.e2eeLeave()
  await settle()
  assert.deepEqual(
    timeline.filter(([who]) => who === 'a'),
    []
  )
  assert.deepEqual(
    timeline.filter(([who]) => who === 'b'),
    [...adds('b', 7, ['101']), ['b', 'remove-all', undefined, undefined]]
  )
  // The worker stopped posting to the first: the commit's change went to the second only.
  const afterRelease = fromWorker.findIndex((m) => m.type === 'recv-keys' && m.engine === second)
  assert.ok(afterRelease >= 0)
  assert.ok(
    !fromWorker.slice(afterRelease).some((m) => m.type === 'recv-keys' && m.engine === first)
  )
  assertAllFreed()
  assertNoKeyLogged()
})

test('a change already posted when its receiver is released does not reach it', async (t) => {
  const { e2ee, timeline, fromWorker, register } = await start(t)
  await inCall(e2ee)
  const engine = await register('a')
  timeline.length = 0

  e2ee.e2eeGroupEvent(commit(5, ['100', '101', '102', '103']))
  // Released once the worker has posted the change, before the main side has handled it.
  const posted = () => fromWorker.some((m) => m.type === 'recv-keys' && m.engine === engine)
  while (!posted()) await new Promise((resolve) => setImmediate(resolve))
  e2ee.e2eeReleaseReceiveKeys(engine)
  await settle()
  assert.deepEqual(timeline, [['request', 'Ready', 6]])
  assertAllFreed()
  assertNoKeyLogged()
})

test(
  'the WASM export: a founder holds its own key, the same as its sending key, and none after leaving',
  { skip: builtPkg },
  async () => {
    const pkg = await import(pathToFileURL(join(pkgDir, 'pylon_e2ee.js')).href)
    await pkg.default({ module_or_path: await readFile(join(pkgDir, 'pylon_e2ee_bg.wasm')) })
    const session = new pkg.E2eeSession('100', 0, 1, 1024)
    session.setParams(1, EXTERNAL_SENDER, 1)
    assert.deepEqual(session.receiveKeys(), [])

    session.found(new TextEncoder().encode('group'), Math.floor(Date.now() / 1000))
    const keys = session.receiveKeys()
    assert.equal(keys.length, 1)
    const [own] = keys
    assert.equal(own.sender, '100')
    assert.equal(own.format, 1)
    assert.equal(own.epoch, 0)
    assert.ok(own.key instanceof Uint8Array)
    assert.equal(own.key.length, 16)
    const sending = session.sendingKey()
    assert.deepEqual(own.key, sending.key)
    own.free()
    sending.free()

    session.leave()
    assert.deepEqual(session.receiveKeys(), [])
    session.free()
  }
)

test(
  'through the real worker: a founder alone gives its receiver nothing, its own key being left out',
  { skip: builtPkg },
  async (t) => {
    const { e2ee, timeline } = await start(t, { real: true })
    e2ee.e2eeJoin(PARAMS)
    await settle()
    e2ee.e2eeGroupEvent({ CreateGroup: { group_id: b64('group') } })
    await settle()
    assert.ok(timeline.some(([what, type]) => what === 'request' && type === 'GroupCreated'))
    // Keyed: the session holds epoch 0 and sends under it.
    const encoder = await e2ee.e2eeEngineKey(() => {})
    assert.equal(encoder.epoch, 0)
    keysGiven.add(encoder.key)

    const changes = []
    await e2ee.e2eeReceiveKeys((change) => changes.push(change))
    e2ee.e2eeLeave()
    await settle()
    assert.deepEqual(changes, [])
    assertNoKeyLogged()
  }
)
