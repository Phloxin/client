// Runs a copy of the E2EE worker in a Node worker thread (see members.mjs): `self` is the global,
// and messages go through parentPort. Each message is handled to the end (the worker's onmessage
// is async) before the next starts, so a `__ping` is answered only after everything sent before
// it, and nothing is lost while the script loads.
import { parentPort, workerData } from 'node:worker_threads'

let loaded
let chain = new Promise((resolve) => (loaded = resolve))
globalThis.self = globalThis
globalThis.postMessage = (message, transfer) => parentPort.postMessage(message, transfer)
parentPort.on('message', (data) => {
  chain = chain.then(async () => {
    if (data.type === '__ping') parentPort.postMessage({ type: '__pong', id: data.id })
    else await globalThis.onmessage?.({ data })
  })
})
await import(workerData.worker)
loaded()
