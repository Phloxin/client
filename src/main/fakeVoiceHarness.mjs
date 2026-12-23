// A test rig for the voice process: main's voice host (voiceHost.js) running the fake sidecar
// (fakeVoiceSidecar.mjs) as real child processes, and the renderer's nativeVoice.js on top of
// it through an in-process stand-in for the preload's bridge (arguments and events go through
// structuredClone, as over IPC, and events and answers reach the renderer in the order main sent
// them, as over IPC: a process's exit before close's answer). For node tests only.
//
//   const rig = createVoiceRig({ fake: { devices: 'refuse' } })
//   const session = await rig.voice.openCall(callParams())
//   await rig.waitReceived((m) => 'start' in m)
//   rig.control({ emit: { remote_talking: { client: '42', talking: true } } })
//   ...
//   await rig.cleanup()
//
// Everything a test sees: the fake's requests as it read them (received), the errors it sent
// (protocolErrors), every log line of the host and of nativeVoice.js (logs), the processes
// spawned (children) and whether one is alive.
import { spawn as nodeSpawn } from 'node:child_process'
import { existsSync } from 'node:fs'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

import { createNativeVoice } from '../renderer/src/lib/soup/nativeVoice.js'
import { createVoiceHost, voiceVideoStatus } from './voiceHost.js'

export const FAKE_VOICE_SIDECAR = join(
  dirname(fileURLToPath(import.meta.url)),
  'fakeVoiceSidecar.mjs'
)
const OWNER = 7

// A key of 16 bytes in base64 that no real group made.
export const TEST_KEY = 'AAECAwQFBgcICQoLDA0ODw=='
export const TEST_RECV_KEY = 'EBESExQVFhcYGRobHB0eHw=='

export const testTransport = (id) => ({
  id,
  ice_parameters: { usernameFragment: 'u', password: 'p', iceLite: true },
  ice_candidates: [{ foundation: '1', ip: '127.0.0.1', port: 40000, protocol: 'udp' }],
  dtls_parameters: { role: 'auto', fingerprints: [{ algorithm: 'sha-256', value: 'AA:BB' }] }
})

export const testSettings = () => ({
  echo_cancellation: false,
  echo_reference: 'own',
  noise_suppression: 'rnnoise',
  gain_control: false,
  gate: false,
  gate_threshold: 15
})

// open_voice's parameters as a call passes them.
export const callParams = (overrides = {}) => ({
  router_rtp_capabilities: {
    codecs: [{ kind: 'audio', mimeType: 'audio/opus' }],
    headerExtensions: []
  },
  send: {
    transport: testTransport('send-transport'),
    e2ee: { format: 1, epoch: 5, key: TEST_KEY, kid: 2, counter: 811234 },
    opus: 'speech'
  },
  receive: { transport: testTransport('receive-transport') },
  input: 'default',
  output: 'default',
  settings: testSettings(),
  muted: false,
  deafened: false,
  video: false,
  ...overrides
})

export const previewParams = (overrides = {}) => ({
  input: 'default',
  settings: testSettings(),
  ...overrides
})

//   fake        the fake's script (FAKE_VOICE, see fakeVoiceSidecar.mjs); may be changed between
//               starts through rig.fake
//   enabled     what the setting says (default on)
//   binary      the sidecar's path (default the fake; a path that is not there for "missing")
//   host        options for createVoiceHost (killAfterMs, helloTimeoutMs)
//   voice       options for createNativeVoice (statsStallMs, answerTimeoutMs, devicesTimeoutMs)
export function createVoiceRig({
  fake = {},
  enabled = true,
  binary = FAKE_VOICE_SIDECAR,
  host: hostOptions = {},
  voice: voiceOptions = {}
} = {}) {
  const children = []
  const received = []
  const protocolErrors = []
  const logs = []
  const watchers = []
  const listeners = new Set()
  let flushes = 0
  const capture =
    (level) =>
    (...parts) =>
      logs.push(`${level} ${parts.map(String).join(' ')}`)
  const log = { log: capture('log'), warn: capture('warn') }
  const rig = { fake: { ...fake }, enabled }

  const spawn = (path, args, options) => {
    const child = nodeSpawn(process.execPath, [path, ...args], {
      ...options,
      stdio: ['pipe', 'pipe', 'pipe', 'ipc'],
      env: { ...process.env, FAKE_VOICE: JSON.stringify(rig.fake) }
    })
    child.exitedAt = null
    child.exitStatus = null
    child.on('exit', (code, signal) => {
      child.exitedAt = Date.now()
      child.exitStatus = { code, signal }
    })
    child.on('message', (message) => {
      if (message?.received) received.push(message.received)
      if (typeof message?.protocol_error === 'string') protocolErrors.push(message.protocol_error)
      for (const watcher of [...watchers]) watcher()
    })
    // A dead child's IPC channel must not throw into the test.
    child.on('error', () => {})
    children.push(child)
    return child
  }

  const host = createVoiceHost({
    binary: () => binary,
    exists: existsSync,
    enabled: () => rig.enabled === true,
    spawn,
    log,
    ...hostOptions
  })

  // The preload's window.api.nativeVoice, in process.
  const bridge = {
    status: async () => ({
      enabled: rig.enabled === true,
      available: rig.enabled === true && existsSync(binary),
      settingShown: existsSync(binary),
      setting: rig.enabled === true,
      override: null,
      voice: host.lastVoice(),
      video: voiceVideoStatus({
        video: host.lastVideo(),
        frameBridge: rig.frameBridge !== false,
        hardwareAcceleration: rig.hardwareAcceleration !== false,
        gpuCompositing: rig.gpuCompositing !== false,
        notShown: rig.notShown ?? null
      })
    }),
    start: () =>
      Promise.resolve().then(() =>
        host.start(OWNER, {
          deliver: (event) => {
            const copy = structuredClone(event)
            queueMicrotask(() => {
              for (const listener of [...listeners]) listener(copy)
            })
          }
        })
      ),
    request: (pid, name, body) =>
      Promise.resolve().then(() => host.request(OWNER, pid, name, structuredClone(body))),
    close: (pid) => Promise.resolve().then(() => host.close(OWNER, pid)),
    onEvent: (cb) => {
      listeners.add(cb)
      return () => listeners.delete(cb)
    }
  }

  const voice = createNativeVoice({ bridge: () => bridge, log, ...voiceOptions })

  const latest = () => children[children.length - 1] ?? null

  // Resolves with the first request read by the fakes that `predicate` holds for (from index
  // `from` on), or rejects after `timeoutMs`.
  function waitReceived(predicate, { from = 0, timeoutMs = 15_000 } = {}) {
    return new Promise((resolve, reject) => {
      const look = () => {
        const found = received.slice(from).find(predicate)
        if (!found) return false
        resolve(found)
        return true
      }
      if (look()) return
      const watcher = () => {
        if (!look()) return
        clearTimeout(timer)
        watchers.splice(watchers.indexOf(watcher), 1)
      }
      const timer = setTimeout(() => {
        watchers.splice(watchers.indexOf(watcher), 1)
        reject(new Error('the fake did not read such a request in time'))
      }, timeoutMs)
      watchers.push(watcher)
    })
  }

  function alive(child) {
    if (!child || child.exitedAt != null) return false
    try {
      process.kill(child.pid, 0)
      return true
    } catch {
      return false
    }
  }

  function waitExit(child, timeoutMs = 15_000) {
    if (!child || child.exitedAt != null) return Promise.resolve(child?.exitStatus ?? null)
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(new Error('the fake did not exit in time')), timeoutMs)
      child.once('exit', (code, signal) => {
        clearTimeout(timer)
        resolve({ code, signal })
      })
    })
  }

  return Object.assign(rig, {
    host,
    voice,
    bridge,
    children,
    received,
    protocolErrors,
    logs,
    latest,
    alive,
    waitExit,
    waitReceived,
    // Sends a message to the newest fake over its IPC channel (see fakeVoiceSidecar.mjs).
    control(message) {
      const child = latest()
      if (child?.connected) child.send(message)
    },
    // Resolves once the newest fake has handled every line written to it before (by the host or
    // by the test) and every message it sends over IPC before that has reached the rig: what it
    // read is in `received`, what it refused in `protocolErrors`. Rejects after `timeoutMs`.
    // A request is written once main's request call ran: requests made through nativeVoice.js are
    // written a turn later, so this lets the turn end first. The fake's own output (its answers
    // and events, read by the host) is another channel, which this does not wait for.
    async flush({ timeoutMs = 15_000 } = {}) {
      await new Promise((resolve) => setImmediate(resolve))
      const child = latest()
      if (!child?.stdin?.writable || child.exitedAt != null) {
        throw new Error('no fake to flush: the newest one is gone')
      }
      const id = ++flushes
      await new Promise((resolve, reject) => {
        const timer = setTimeout(() => {
          child.off('message', on)
          reject(new Error('the fake did not read the lines written before the flush in time'))
        }, timeoutMs)
        const on = (message) => {
          if (message?.flushed !== id) return
          clearTimeout(timer)
          child.off('message', on)
          resolve()
        }
        child.on('message', on)
        child.stdin.write(`${JSON.stringify({ test_flush: { id } })}\n`)
      })
    },
    // Closes everything and kills what is left; resolves once every fake is gone.
    async cleanup() {
      await host.closeAll()
      for (const child of children) {
        if (alive(child)) child.kill('SIGKILL')
      }
      await Promise.all(children.map((child) => waitExit(child).catch(() => {})))
    }
  })
}
