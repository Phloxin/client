// Runs copies of the Electron client's E2EE worker (worker.js, around the WASM build of
// pylon-e2ee) in Node worker threads, for tests/js.rs to put into one group with Rust members.
//
//   node members.mjs <pkg dir> <worker.js> <scratch dir>
//
// JSON lines on stdin:
//   { spawn: i, selfId }        a new worker, configured for MLS as client `selfId`
//   { to: i, message }          a message for worker i's onmessage, as index.js posts them
//   { ping: i, id }             answered with { pong: i, id } once worker i handled everything
//                               sent to it before
// and on stdout: { from: i, message } for everything a worker posts.
import { Worker } from 'node:worker_threads'
import { readFile, writeFile } from 'node:fs/promises'
import { join } from 'node:path'
import { pathToFileURL } from 'node:url'
import readline from 'node:readline'

const [pkg, workerPath, scratch] = process.argv.slice(2)
const out = (message) => process.stdout.write(JSON.stringify(message) + '\n')

// worker.js imports its WASM and its neighbours the Vite way; point a copy at the files instead.
const dir = join(workerPath, '..')
const source = (await readFile(workerPath, 'utf8'))
  .replace("from './pkg/pylon_e2ee.js'", `from '${pathToFileURL(join(pkg, 'pylon_e2ee.js'))}'`)
  .replace(
    "import wasmUrl from './pkg/pylon_e2ee_bg.wasm?url'",
    `const wasmUrl = await (await import('node:fs/promises')).readFile(${JSON.stringify(join(pkg, 'pylon_e2ee_bg.wasm'))})`
  )
  .replace("from './engineKids.js'", `from '${pathToFileURL(join(dir, 'engineKids.js'))}'`)
const copy = join(scratch, 'worker.mjs')
await writeFile(copy, source)

const workers = new Map()

readline.createInterface({ input: process.stdin }).on('line', (line) => {
  const command = JSON.parse(line)
  if (command.spawn != null) {
    const i = command.spawn
    const worker = new Worker(new URL('./shim.mjs', import.meta.url), {
      workerData: { worker: pathToFileURL(copy).href }
    })
    worker.on('message', (message) => {
      if (message.type === '__pong') out({ pong: i, id: message.id })
      else out({ from: i, message })
    })
    worker.on('error', (err) => {
      process.stderr.write(`[members] worker ${i} error: ${err.stack ?? err}\n`)
      process.exit(1)
    })
    worker.postMessage({ type: 'config', mode: 'mls', root: null, selfId: String(command.selfId) })
    workers.set(i, worker)
  } else if (command.to != null) {
    workers.get(command.to).postMessage(command.message)
  } else if (command.ping != null) {
    workers.get(command.ping).postMessage({ type: '__ping', id: command.id })
  }
})

process.stdin.on('end', () => {
  for (const worker of workers.values()) worker.terminate()
  process.exit(0)
})
