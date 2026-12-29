// The E2EE worker. It owns both the MLS group state and every RTCRtpScriptTransform of this
// client, so secrets never leave it: the main thread only carries group events in and group
// requests out. The one exception is per-sender frame keys, handed to registered native encoders
// (this client's own sending key) and native receivers (the other members' keys of each epoch
// held); group secrets and epoch roots stay in the session.
//
// All of this client's senders share one session (one kid, one counter), so nonces never repeat
// across sources. Keys follow a barrier: an epoch is decryptable as soon as this member enters
// it, but frames are only sent under it after the node's Execute.
//
// Test modes (devtools, see index.js): 'static' derives every key from a shared text root, and
// 'passthrough' touches nothing. Both exist only to look at frames.
import init, {
  E2eeSession,
  FrameSource,
  Receiver,
  Sender,
  codecId,
  senderKey,
  supportedFormats
} from './pkg/pylon_e2ee.js'
import wasmUrl from './pkg/pylon_e2ee_bg.wasm?url'
import { createEngineKids, sendingKeyHash } from './engineKids.js'
import { receiveKeyChanges } from './receiveKeys.js'

const KID = 0
// A client that isn't keyed this long after asking to join sends a fresh key package.
const JOIN_TIMEOUT_MS = 15_000
// Failed joins in a row before giving up on the call.
const MAX_FAILED_JOINS = 3
// A key package refused as RateLimited is resent after the node's refill interval.
const RATE_LIMIT_RETRY_MS = 5_000
// How long an epoch stays decryptable after the Execute that replaced it.
const RETIRE_AFTER_MS = 10_000
// How far behind a sender's newest counter a frame may arrive before it counts as a replay.
const REPLAY_WINDOW = 1024

const STATIC_EPOCH = 0
const STATIC_FORMAT = 1

const DROP_LOG_INTERVAL_MS = 5000

// Capture file layout, read by `cargo run --example capture` in ../pylon-e2ee. Big endian.
//   header: "PE2C" | version u8 | mode u8 (0 passthrough, 1 encrypted) | kid u8 | self u64
//           | started_ms u64 | ended_ms u64 (unix time, so captures can be lined up)
//   record: role u8 | stage u8 | codec u8 | flags u8 | stream u32 | rtp_ts u32 | peer u64
//           | source_len u8 | source (the AAD source binding) | len u32
//           | bytes (the drop reason, utf-8, when flags has DROPPED)
// The capture tool checks encrypted captures with the static root, so capture in 'static'.
const CAPTURE_VERSION = 3
const CAPTURE_HEADER_LEN = 31
const RECORD_FIXED_LEN = 25
const CAPTURE_LIMIT_BYTES = 256 * 1024 * 1024
const ROLE_ID = { send: 0, recv: 1 }
const STAGE_IN = 0
const STAGE_OUT = 1
const FLAG_KEY = 1
const FLAG_DROPPED = 2

const encoder = new TextEncoder()

let mode = 'mls'
let staticRoot = null
let selfId = null
const streams = new Map() // transform id -> per-transform state and counters
const detached = new Set() // ids detached before their transform showed up
let capture = null

// ─── MLS state ───────────────────────────────────────────────────
let session = null // E2eeSession, for selfId
let inVoice = false
let joinTimer = null
let failedJoins = 0
// Waiting for CreateGroup or a Welcome after sending a key package.
let awaitingKeys = false
// The voice socket is down and the session waits to be resumed: no timer about joining runs.
let socketDown = false
// The epoch whose Welcome added us. Its Execute is when video may resume.
let joinedEpoch = null
let mediaReady = false
let fatal = null
const retireTimers = new Set()

// ─── Native encoders ─────────────────────────────────────────────
// A native encoder seals this client's frames itself, with the client's own sender key and a kid
// of its own. Registered engines are told whenever that key changes, found by comparing after
// everything that can change it.
const engineKids = createEngineKids()
let nextEngine = 1
// The hash (sendingKeyHash) of the sending key engines were last told of, or null when not
// sending. The key itself is not kept.
let engineKeySeen = null

// ─── Native receivers ────────────────────────────────────────────
// A native receiver opens the other members' frames itself, with each sender's key of each epoch
// this member holds. Registered receivers are told of every change to that set, found by comparing
// after everything that can change it. When epochs come and go stays decided here (entering,
// the retire timers, eviction, leaving); a receiver only follows.
const receiveEngines = new Set()
// What the receivers were last told (receiveKeyChanges), empty while none is registered.
let receiveKeysTold = new Map()

// ─── Static test mode ────────────────────────────────────────────
let staticSender = null
const staticReceivers = new Map() // owner client id -> Receiver

const ready = init({ module_or_path: wasmUrl }).then(() => {
  // A random start: with the static test root a reload reuses keys.
  staticSender = new Sender(KID, randomCounterStart())
  rekeyStatic()
})

// A random frame counter start in the lower half of the u32 range.
function randomCounterStart() {
  return crypto.getRandomValues(new Uint32Array(1))[0] >>> 1
}

function post(message, transfer) {
  self.postMessage(message, transfer ?? [])
}

function unixSeconds() {
  return Math.floor(Date.now() / 1000)
}

function fromBase64(text) {
  if (typeof Uint8Array.fromBase64 === 'function') return Uint8Array.fromBase64(text)
  const binary = atob(text)
  const bytes = new Uint8Array(binary.length)
  for (let i = 0; i < binary.length; i++) bytes[i] = binary.charCodeAt(i)
  return bytes
}

function toBase64(bytes) {
  if (typeof bytes.toBase64 === 'function') return bytes.toBase64()
  let binary = ''
  for (let i = 0; i < bytes.length; i += 0x8000) {
    binary += String.fromCharCode(...bytes.subarray(i, i + 0x8000))
  }
  return btoa(binary)
}

function errorName(err) {
  return err?.message ?? String(err)
}

// ─── Group protocol ──────────────────────────────────────────────

function ensureSession() {
  if (session || selfId == null) return session
  // A random counter start costs nothing and keeps nonces apart even if a key ever came back.
  session = new E2eeSession(selfId, KID, randomCounterStart(), REPLAY_WINDOW)
  return session
}

function publishStatus() {
  let status = 'idle'
  if (fatal) status = 'failed'
  else if (inVoice && session?.epoch != null && !awaitingKeys)
    status = mediaReady ? 'ready' : 'keyed'
  else if (inVoice) status = 'joining'
  const keyed = status === 'ready' || status === 'keyed'
  post({
    type: 'status',
    status,
    fatal,
    epoch: keyed ? session.epoch : null,
    callCode: keyed ? (session.callCode() ?? null) : null,
    roster: keyed ? session.roster() : [],
    mediaReady: inVoice && mediaReady
  })
}

function sendRequest(request) {
  post({ type: 'request', request })
}

function clearJoinTimer() {
  if (joinTimer != null) clearTimeout(joinTimer)
  joinTimer = null
}

// Asks to join (or rejoin) with a fresh key package, and starts the join timeout.
function sendKeyPackage() {
  if (!inVoice || fatal || !ensureSession()) return
  let keyPackage
  try {
    keyPackage = session.keyPackage(unixSeconds())
  } catch (err) {
    console.error('[E2EE] could not make a key package:', err)
    return failJoin('key-package')
  }
  awaitingKeys = true
  clearJoinTimer()
  // Detached, nothing can answer it until the resume, which starts the join over.
  if (!socketDown) {
    joinTimer = setTimeout(() => {
      joinTimer = null
      if (awaitingKeys) failJoin('join timed out')
    }, JOIN_TIMEOUT_MS)
  }
  sendRequest({ KeyPackage: { key_package: toBase64(keyPackage) } })
  publishStatus()
}

// A join that failed on our side: a timeout, or a commit or welcome we couldn't process. After
// MAX_FAILED_JOINS in a row the call can't be encrypted, and E2EE is mandatory.
function failJoin(reason) {
  failedJoins++
  console.warn(`[E2EE] join failed (${reason}), attempt ${failedJoins} of ${MAX_FAILED_JOINS}`)
  if (failedJoins >= MAX_FAILED_JOINS) {
    clearJoinTimer()
    failCall('e2ee-failed')
    return
  }
  sendKeyPackage()
}

function failCall(reason) {
  fatal = reason
  publishStatus()
  post({ type: 'fatal', reason })
}

function markKeyed() {
  awaitingKeys = false
  failedJoins = 0
  clearJoinTimer()
}

// A new voice session or channel. `params` is the snapshot's GroupParams.
function joinVoice(params, move) {
  inVoice = true
  fatal = null
  failedJoins = 0
  socketDown = false
  if (!ensureSession()) {
    console.error('[E2EE] no client id yet; cannot join')
    return
  }
  try {
    session.setParams(params.ciphersuite, fromBase64(params.external_sender), params.format)
  } catch (err) {
    console.error('[E2EE] node group params refused:', errorName(err))
    failCall('update-required')
    return
  }
  // The old channel's group is useless in a new one. A reconnect into the same channel keeps it:
  // the rejoin replaces our leaf in the same group, and its keys bridge the gap.
  if (move) {
    session.leave()
    clearRetireTimers()
    mediaReady = false
  }
  joinedEpoch = null
  sendKeyPackage()
}

function leaveVoice() {
  inVoice = false
  awaitingKeys = false
  socketDown = false
  clearJoinTimer()
  clearRetireTimers()
  joinedEpoch = null
  mediaReady = false
  fatal = null
  failedJoins = 0
  session?.leave()
  publishStatus()
}

// A retire names its epoch by number only, and a new group counts its epochs from the start
// again. One left over from a group whose keys are gone would take the new group's epoch of the
// same number, perhaps before its Execute, and then this member never sends.
function clearRetireTimers() {
  for (const timer of retireTimers) clearTimeout(timer)
  retireTimers.clear()
}

function scheduleRetire(epoch) {
  const timer = setTimeout(() => {
    retireTimers.delete(timer)
    try {
      session?.retire(epoch)
    } catch {
      // The session moved on; nothing to retire.
    }
    checkReceiveKeys()
  }, RETIRE_AFTER_MS)
  retireTimers.add(timer)
}

// The encoders' first keyframe under a new key was dropped for lack of one; don't wait for a PLI.
function requestSendKeyframes() {
  for (const stream of streams.values()) {
    if (
      stream.role === 'send' &&
      stream.kind === 'video' &&
      typeof stream.transformer?.generateKeyFrame === 'function'
    ) {
      stream.transformer.generateKeyFrame().catch(() => {})
    }
  }
}

function commitAs(epoch) {
  const out = session.commit()
  const welcome = out.welcome
  sendRequest({
    Commit: {
      epoch,
      commit: toBase64(out.commit),
      welcome: welcome ? toBase64(welcome) : null
    }
  })
  out.free()
}

function handleGroupEvent(event) {
  if (!inVoice || fatal || !session) return
  const type = typeof event === 'string' ? event : Object.keys(event ?? {})[0]
  const data = typeof event === 'string' ? null : event[type]

  switch (type) {
    case 'CreateGroup': {
      let info
      try {
        info = session.found(fromBase64(data.group_id), unixSeconds())
      } catch (err) {
        console.error('[E2EE] could not found the group:', errorName(err))
        return failJoin('found')
      }
      clearRetireTimers()
      requestSendKeyframes()
      markKeyed()
      joinedEpoch = 0
      // The founder is alone and already sending.
      mediaReady = true
      sendRequest({ GroupCreated: { group_info: toBase64(info) } })
      break
    }

    case 'Proposals': {
      try {
        session.proposals(data.epoch, data.proposals.map(fromBase64))
      } catch (err) {
        // While waiting for a welcome, our old leaf may still see the old group's traffic.
        if (awaitingKeys) return
        console.warn('[E2EE] rejected proposals:', errorName(err))
        return failJoin('proposals')
      }
      if (String(data.committer) === selfId) {
        try {
          commitAs(data.epoch)
        } catch (err) {
          console.error('[E2EE] could not commit:', errorName(err))
        }
      }
      break
    }

    case 'CommitRequested':
      try {
        commitAs(data.epoch)
      } catch (err) {
        console.error('[E2EE] could not commit:', errorName(err))
      }
      break

    case 'Commit': {
      let next
      try {
        next = session.applyCommit(data.epoch, fromBase64(data.commit))
      } catch (err) {
        if (awaitingKeys) return
        console.warn('[E2EE] rejected a commit:', errorName(err))
        return failJoin('commit')
      }
      if (next == null) {
        // The commit removed us while we're still in the channel.
        clearRetireTimers()
        if (!awaitingKeys) failJoin('removed')
        return
      }
      // The new epoch's keys go to native receivers ahead of Ready: the node's Execute waits for
      // it, so they are posted before anyone may send under that epoch.
      checkReceiveKeys()
      sendRequest({ Ready: { epoch: next } })
      break
    }

    case 'Welcome': {
      const rejoin = session.epoch != null && mediaReady
      try {
        session.join(data.epoch, fromBase64(data.welcome), fromBase64(data.ratchet_tree))
      } catch (err) {
        console.warn('[E2EE] rejected a welcome:', errorName(err))
        // A welcome for the wrong epoch drops the group it joined, and the old keys with it.
        if (session.sendingEpoch == null) clearRetireTimers()
        return failJoin('welcome')
      }
      // Nothing being sent under after a welcome means another group's keys were dropped for it.
      if (session.sendingEpoch == null) clearRetireTimers()
      markKeyed()
      joinedEpoch = data.epoch
      // A rejoin into the group we were already sending in keeps video flowing. A first join
      // waits for this epoch's Execute, so the first keyframe is one it can decrypt.
      mediaReady = rejoin
      break
    }

    case 'Execute': {
      let replaced
      try {
        replaced = session.execute(data.epoch)
      } catch {
        // We never entered this epoch, e.g. its Welcome went to our replaced leaf.
        return
      }
      requestSendKeyframes()
      if (replaced != null) scheduleRetire(replaced)
      if (!mediaReady && data.epoch === joinedEpoch) mediaReady = true
      break
    }

    case 'Rejoin':
      // The node asked (lost events, or a refound). Not a failure of ours.
      sendKeyPackage()
      break

    default:
      console.warn('[E2EE] unknown group event:', type)
      return
  }
  publishStatus()
}

// ─── Static test keys ────────────────────────────────────────────

function staticKey(clientId) {
  if (!staticRoot || clientId == null) return null
  try {
    return senderKey(staticRoot, clientId)
  } catch {
    return null
  }
}

function rekeyStatic() {
  if (!staticSender) return
  const key = staticKey(selfId)
  if (key) staticSender.setKey(STATIC_FORMAT, STATIC_EPOCH, key)
  else staticSender.clearKey()

  for (const receiver of staticReceivers.values()) receiver.free()
  staticReceivers.clear()
}

function staticReceiverFor(owner) {
  let receiver = staticReceivers.get(owner)
  if (receiver) return receiver

  const key = staticKey(owner)
  if (!key) return null
  receiver = new Receiver(REPLAY_WINDOW)
  receiver.setKey(STATIC_FORMAT, STATIC_EPOCH, key)
  staticReceivers.set(owner, receiver)
  return receiver
}

// ─── Native encoder keys ─────────────────────────────────────────

// { format, epoch, key } this client sends under now, or null. `epoch` is the trailer's byte.
function currentSendingKey() {
  if (mode === 'passthrough') return null
  if (mode === 'static') {
    const key = staticKey(selfId)
    return key ? { format: STATIC_FORMAT, epoch: STATIC_EPOCH, key } : null
  }
  const sending = session?.sendingKey()
  if (!sending) return null
  const current = { format: sending.format, epoch: sending.epoch, key: sending.key }
  sending.free()
  return current
}

// Tells every registered engine about a change of the sending key, or that there is none now.
// It runs after everything that can change the key, for every user, so nothing it throws may
// get out.
function checkEngineKey() {
  try {
    notifyEngineKey()
  } catch (err) {
    console.warn('[E2EE] native encoder key check failed:', errorName(err))
  }
}

function notifyEngineKey() {
  const current = currentSendingKey()
  const seen = sendingKeyHash(current)
  if (seen === engineKeySeen) return
  engineKeySeen = seen
  engineKids.keyChanged(seen)
  for (const engine of engineKids.engines()) {
    if (current) {
      post({
        type: 'engine-key-changed',
        engine,
        format: current.format,
        epoch: current.epoch,
        key: toBase64(current.key)
      })
    } else {
      post({ type: 'engine-key-lost', engine })
    }
  }
}

// Registers an engine and hands it the key, a kid and a counter start, or refuses.
function registerEngine(request) {
  checkEngineKey()
  const current = currentSendingKey()
  if (!current) {
    post({ type: 'engine-key', request, ok: false, reason: 'not-sending' })
    return
  }
  const engine = nextEngine++
  const kid = engineKids.take(engine, sendingKeyHash(current))
  if (kid == null) {
    post({ type: 'engine-key', request, ok: false, reason: 'no-kid' })
    return
  }
  post({
    type: 'engine-key',
    request,
    ok: true,
    engine,
    format: current.format,
    epoch: current.epoch,
    key: toBase64(current.key),
    kid,
    counter: randomCounterStart()
  })
}

// ─── Native receiver keys ────────────────────────────────────────

// [{ sender, format, epoch, key }] for every other member of every epoch held; `epoch` is the
// trailer's byte. Our own key is left out: our frames never come back to us. None in the test
// modes, which have no group.
function currentReceiveKeys() {
  if (mode !== 'mls' || !session) return []
  const exported = session.receiveKeys()
  try {
    return exported
      .filter((one) => one.sender !== selfId)
      .map((one) => ({ sender: one.sender, format: one.format, epoch: one.epoch, key: one.key }))
  } finally {
    for (const one of exported) one.free()
  }
}

function wipeKeys(keys) {
  for (const { key } of keys) key.fill(0)
}

// What a receiver is posted for a change: the key of an add as base64.
function postedChange(change) {
  if (change.type !== 'add') return change
  const { sender, format, epoch, key } = change.key
  return { type: 'add', sender, format, epoch, key: toBase64(key) }
}

// Tells every registered receiver how the keys held changed. It runs after everything that can
// change them, for every user, so nothing it throws may get out.
function checkReceiveKeys() {
  try {
    notifyReceiveKeys()
  } catch (err) {
    console.warn('[E2EE] native receiver key check failed:', errorName(err))
  }
}

function notifyReceiveKeys() {
  if (receiveEngines.size === 0) return
  const keys = currentReceiveKeys()
  try {
    const { told, changes } = receiveKeyChanges(receiveKeysTold, keys)
    receiveKeysTold = told
    if (changes.length === 0) return
    const posted = changes.map(postedChange)
    for (const engine of receiveEngines) post({ type: 'recv-keys', engine, changes: posted })
  } finally {
    wipeKeys(keys)
  }
}

// Registers a receiver and hands it every key held now, as adds.
function registerReceiveEngine(request) {
  // The receivers already registered catch up first, so all of them hold the same set.
  checkReceiveKeys()
  const engine = nextEngine++
  receiveEngines.add(engine)
  let keys = []
  try {
    keys = currentReceiveKeys()
  } catch (err) {
    console.warn('[E2EE] native receiver keys unavailable:', errorName(err))
  }
  try {
    const { told, changes } = receiveKeyChanges(new Map(), keys)
    receiveKeysTold = told
    post({
      type: 'recv-keys-register',
      request,
      ok: true,
      engine,
      changes: changes.map(postedChange)
    })
  } finally {
    wipeKeys(keys)
  }
}

function releaseReceiveEngine(engine) {
  receiveEngines.delete(engine)
  if (receiveEngines.size === 0) receiveKeysTold = new Map()
}

// ─── Messages from the main thread ───────────────────────────────

self.onmessage = async ({ data }) => {
  await ready
  switch (data.type) {
    case 'config': {
      mode = data.mode
      staticRoot = data.root ? encoder.encode(data.root) : null
      if (data.selfId !== selfId) {
        // Another account: nothing of the old session applies.
        session?.leave()
        clearRetireTimers()
        session?.free()
        session = null
        selfId = data.selfId
      }
      rekeyStatic()
      checkEngineKey()
      checkReceiveKeys()
      break
    }
    case 'formats':
      post({ type: 'formats', request: data.request, formats: Array.from(supportedFormats()) })
      break
    case 'join':
      joinVoice(data.params, data.move === true)
      checkEngineKey()
      checkReceiveKeys()
      break
    case 'leave':
      leaveVoice()
      checkEngineKey()
      checkReceiveKeys()
      break
    case 'suspend':
      // The session ended. Nothing can be sent until the next one joins again.
      awaitingKeys = false
      socketDown = false
      clearJoinTimer()
      break
    case 'session-detached':
      // The socket is down until a resume: nothing can answer a join, so its timers stop, and a
      // member waiting for keys keeps waiting.
      if (inVoice) socketDown = true
      clearJoinTimer()
      break
    case 'resume':
      // The node has no timer on a key package, and one sent around the drop may never have
      // reached it: a member without a group, or waiting for keys, sends a fresh one.
      socketDown = false
      if (!inVoice || fatal || !session) break
      if (session.epoch == null || awaitingKeys) sendKeyPackage()
      break
    case 'group':
      handleGroupEvent(data.event)
      checkEngineKey()
      checkReceiveKeys()
      break
    case 'engine-key':
      registerEngine(data.request)
      break
    case 'engine-release':
      engineKids.release(data.engine)
      break
    case 'recv-keys-register':
      registerReceiveEngine(data.request)
      break
    case 'recv-keys-release':
      releaseReceiveEngine(data.engine)
      break
    case 'request-failed':
      // A key package the session refused fails like a join: retry, then give up.
      if (data.request !== 'KeyPackage' || !awaitingKeys) break
      if (data.code === 'RateLimited') {
        clearJoinTimer()
        // Detached, the resume sends a fresh one instead.
        if (socketDown) break
        joinTimer = setTimeout(() => {
          joinTimer = null
          sendKeyPackage()
        }, RATE_LIMIT_RETRY_MS)
      } else {
        failJoin(`refused: ${data.message}`)
      }
      break
    case 'capture':
      startCapture(data.ms)
      break
    case 'detach': {
      const stream = streams.get(data.id)
      if (stream) {
        streams.delete(data.id)
        stream.abort.abort()
      } else {
        detached.add(data.id)
      }
      break
    }
    case 'stats':
      post({
        type: 'stats',
        request: data.request,
        streams: [...streams.values()].map(publicStats)
      })
      break
  }
}

// ─── Transforms ──────────────────────────────────────────────────

// The source binding this transform's frames are sealed for, or null if the main thread didn't
// name a valid one (every frame is then dropped).
function frameSource(source) {
  if (!source) return null
  try {
    return new FrameSource(source.tag, source.streamKey ?? undefined)
  } catch {
    return null
  }
}

self.onrtctransform = async ({ transformer }) => {
  const { id, role, kind = null, codec = null, owner = null, source = null } = transformer.options
  if (detached.delete(id)) return

  const stream = {
    id,
    role,
    kind,
    transformer,
    owner,
    source,
    binding: null,
    sourceBytes: new Uint8Array(0),
    hint: codec,
    mime: undefined,
    codec: 0,
    frames: 0,
    passed: 0,
    drops: {},
    // Video only: frames were dropped since the last good one, so the decoder needs a keyframe
    // once frames decrypt again.
    failing: false,
    lastDropLog: 0,
    abort: new AbortController()
  }
  streams.set(id, stream)

  await ready
  if (stream.abort.signal.aborted) return
  stream.binding = frameSource(source)
  if (stream.binding) stream.sourceBytes = stream.binding.bytes
  const step = role === 'send' ? encryptFrame : decryptFrame
  try {
    await transformer.readable
      .pipeThrough(
        new TransformStream({ transform: (frame, controller) => step(stream, frame, controller) })
      )
      .pipeTo(transformer.writable, { signal: stream.abort.signal })
  } catch (err) {
    if (!stream.abort.signal.aborted) console.warn(`[E2EE] ${role} #${id} transform ended:`, err)
  } finally {
    if (streams.get(id) === stream) streams.delete(id)
    stream.binding?.free()
    stream.binding = null
    forgetSenderIfUnused(stream)
  }
}

function forgetSenderIfUnused(stream) {
  if (stream.role !== 'recv' || stream.owner == null || !session) return
  for (const other of streams.values()) {
    if (other.role === 'recv' && other.owner === stream.owner) return
  }
  try {
    session.forgetSender(stream.owner)
  } catch {
    // Not a valid client id; nothing was kept for it.
  }
}

function frameInfo(stream, frame) {
  const meta = frame.getMetadata?.() ?? {}
  const mime = meta.mimeType || stream.hint
  if (mime !== stream.mime) {
    stream.mime = mime
    stream.codec = mime ? codecId(mime) : 0
  }
  return {
    codec: stream.codec,
    key: frame.type === 'key',
    rtpTimestamp: meta.rtpTimestamp ?? frame.timestamp ?? 0
  }
}

function encryptFrame(stream, frame, controller) {
  stream.frames++
  const info = frameInfo(stream, frame)
  const data = new Uint8Array(frame.data)
  record(stream, STAGE_IN, info, data)

  if (mode === 'passthrough' || data.byteLength === 0)
    return pass(stream, info, frame, data, controller)
  if (!info.codec) return drop(stream, info, 'no-codec')
  if (!stream.binding) return drop(stream, info, 'no-source')

  let sealed
  try {
    if (mode === 'static') {
      if (!staticSender) return drop(stream, info, 'no-key')
      sealed = staticSender.encrypt(info.codec, stream.binding, data)
    } else {
      if (!session) return drop(stream, info, 'no-key')
      sealed = session.encrypt(info.codec, stream.binding, data)
    }
  } catch (err) {
    return drop(stream, info, errorName(err))
  }
  frame.data = sealed.buffer
  pass(stream, info, frame, sealed, controller)
}

function decryptFrame(stream, frame, controller) {
  stream.frames++
  const info = frameInfo(stream, frame)
  const data = new Uint8Array(frame.data)
  record(stream, STAGE_IN, info, data)

  if (mode === 'passthrough' || data.byteLength === 0)
    return pass(stream, info, frame, data, controller)
  if (!info.codec) return drop(stream, info, 'no-codec')
  if (!stream.binding) return drop(stream, info, 'no-source')
  if (stream.owner == null) return drop(stream, info, 'no-key')

  let opened
  try {
    if (mode === 'static') {
      const receiver = staticReceiverFor(stream.owner)
      if (!receiver) return drop(stream, info, 'no-key')
      opened = receiver.decrypt(info.codec, stream.binding, data)
    } else {
      if (!session) return drop(stream, info, 'no-key')
      opened = session.decrypt(stream.owner, info.codec, stream.binding, data)
    }
  } catch (err) {
    const reason = errorName(err)
    // A replayed frame is a duplicate; the decoder missed nothing.
    if (stream.kind === 'video' && reason !== 'replay') stream.failing = true
    return drop(stream, info, reason)
  }
  frame.data = opened.buffer
  if (stream.failing) {
    stream.failing = false
    // The decoder missed frames; ask the sender for a keyframe.
    post({ type: 'keyframe', id: stream.id })
  }
  pass(stream, info, frame, opened, controller)
}

function pass(stream, info, frame, bytes, controller) {
  stream.passed++
  record(stream, STAGE_OUT, info, bytes)
  controller.enqueue(frame)
}

// Fail closed: a frame that can't be encrypted is never sent, and one that can't be decrypted
// never reaches the decoder.
function drop(stream, info, reason) {
  stream.drops[reason] = (stream.drops[reason] ?? 0) + 1
  record(stream, STAGE_OUT, info, null, reason)

  const now = Date.now()
  if (now - stream.lastDropLog >= DROP_LOG_INTERVAL_MS) {
    stream.lastDropLog = now
    const from = stream.owner ? ` from ${stream.owner}` : ''
    const counts = Object.entries(stream.drops)
      .map(([reason, count]) => `${reason}=${count}`)
      .join(', ')
    console.warn(
      `[E2EE] ${stream.role} #${stream.id} (${stream.kind}${from}) dropping frames: ${counts}`
    )
  }
}

function publicStats({ id, role, kind, owner, source, mime, frames, passed, drops }) {
  return {
    id,
    role,
    kind,
    owner,
    source: source ? `${source.tag}${source.streamKey ? ` ${source.streamKey}` : ''}` : null,
    codec: mime ?? null,
    frames,
    passed,
    drops: { ...drops }
  }
}

// ─── Capture ─────────────────────────────────────────────────────

function clientIdBits(id) {
  try {
    return BigInt.asUintN(64, BigInt(id))
  } catch {
    return 0n
  }
}

function startCapture(ms) {
  if (capture) clearTimeout(capture.timer)
  capture = {
    chunks: [],
    bytes: CAPTURE_HEADER_LEN,
    startedAt: Date.now(),
    timer: setTimeout(finishCapture, ms)
  }
  console.log(`[E2EE] capturing frames for ${ms / 1000}s`)
}

function record(stream, stage, info, bytes, reason) {
  if (!capture) return

  const payload = reason ? encoder.encode(reason) : (bytes ?? new Uint8Array(0))
  const source = stream.sourceBytes
  const headerLen = RECORD_FIXED_LEN + source.byteLength
  const size = headerLen + payload.byteLength
  if (capture.bytes + size > CAPTURE_LIMIT_BYTES) {
    finishCapture()
    return
  }

  const chunk = new Uint8Array(size)
  const view = new DataView(chunk.buffer)
  view.setUint8(0, ROLE_ID[stream.role])
  view.setUint8(1, stage)
  view.setUint8(2, info.codec)
  view.setUint8(3, (info.key ? FLAG_KEY : 0) | (reason ? FLAG_DROPPED : 0))
  view.setUint32(4, stream.id)
  view.setUint32(8, info.rtpTimestamp >>> 0)
  view.setBigUint64(12, clientIdBits(stream.role === 'send' ? selfId : stream.owner))
  view.setUint8(20, source.byteLength)
  chunk.set(source, 21)
  view.setUint32(21 + source.byteLength, payload.byteLength)
  chunk.set(payload, headerLen)

  capture.chunks.push(chunk)
  capture.bytes += size
}

function finishCapture() {
  if (!capture) return
  const { chunks, startedAt, timer } = capture
  capture = null
  clearTimeout(timer)

  const header = new Uint8Array(CAPTURE_HEADER_LEN)
  const view = new DataView(header.buffer)
  header.set(encoder.encode('PE2C'), 0)
  view.setUint8(4, CAPTURE_VERSION)
  view.setUint8(5, mode === 'passthrough' ? 0 : 1)
  view.setUint8(6, KID)
  view.setBigUint64(7, clientIdBits(selfId))
  view.setBigUint64(15, BigInt(startedAt))
  view.setBigUint64(23, BigInt(Date.now()))

  new Blob([header, ...chunks]).arrayBuffer().then((buffer) => {
    post({ type: 'capture', buffer, mode, records: chunks.length }, [buffer])
  })
}
