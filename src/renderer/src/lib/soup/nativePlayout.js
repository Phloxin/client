// The others' voices while the native voice process plays them (soup/nativeVoiceCall.js): what
// the process is told of the output (volume, deafen), of each person (volume, mute), of each
// stream's sound it plays (the sharer's stream volume and mute) and of the stream bus (stream
// attenuation), and who it says is talking. playback.js owns the stored settings and calls into this; nothing here touches
// a browser API, so node:test drives it.
//   node --test src/renderer/src/lib/soup/nativePlayout.test.mjs
import { rampPlan } from '../streamAttenuation.js'

// The process's range for every gain (PROTOCOL.md, "Ids and units"): the app's per-user slider
// (0 to 200 %) maps onto it one to one.
export const MAX_NATIVE_GAIN = 2

// A gain the process takes: 0 to 2, `fallback` for anything that is not a number.
export function nativeGain(value, fallback = 1) {
  const number = Number(value)
  if (value == null || !Number.isFinite(number)) return fallback
  return Math.min(MAX_NATIVE_GAIN, Math.max(0, number))
}

// A person's stored setting ({ volume, muted }, or nothing for the default) as add_sink and
// set_stream take it. The output volume and deafen are not in it: the process applies them on
// top (set_output), as playback.js multiplies them in for Chromium's streams.
export function nativeStreamState(override) {
  return { gain: nativeGain(override?.volume ?? 1), muted: override?.muted === true }
}

// The output volume (0 to 1 in the app) and deafen as set_output takes them.
export function nativeOutputState({ volume, deafened } = {}) {
  return { volume: nativeGain(volume), deafened: deafened === true }
}

// A part of a name shorter than this is no evidence of the same device.
const MIN_CONTAINED_LENGTH = 3

// The Chromium output for the OS device named `label`, for the sounds Chromium still plays while
// native voice plays on that device. Whether Chromium's labels and the OS's names agree is not
// known on every platform, so the match is tolerant, in this order:
//   'exact'      the same string
//   'loose'      the same but for case and surrounding space
//   'contains'   Chromium's label contains the OS name (the shortest such label)
//   'contained'  the OS name contains Chromium's label (the longest such label)
//   'none'       no output matched: Chromium's default output
//   'os-default' no label (the native choice is the OS default): Chromium's default output
// Returns { deviceId, match, chromiumLabel }. `devices` is enumerateDevices()'s list. Chromium's
// pseudo-devices ('default', 'communications') never match: they name another device.
export function matchChromiumOutput(devices, label) {
  const none = (match) => ({ deviceId: 'default', match, chromiumLabel: null })
  if (typeof label !== 'string' || label.trim() === '') return none('os-default')
  const outputs = (Array.isArray(devices) ? devices : []).filter(
    (device) =>
      device?.kind === 'audiooutput' &&
      typeof device.deviceId === 'string' &&
      device.deviceId !== '' &&
      device.deviceId !== 'default' &&
      device.deviceId !== 'communications' &&
      typeof device.label === 'string' &&
      device.label.trim() !== ''
  )
  const found = (device, match) => ({
    deviceId: device.deviceId,
    match,
    chromiumLabel: device.label
  })
  const exact = outputs.find((device) => device.label === label)
  if (exact) return found(exact, 'exact')
  const fold = (text) => text.trim().toLowerCase()
  const wanted = fold(label)
  const loose = outputs.find((device) => fold(device.label) === wanted)
  if (loose) return found(loose, 'loose')
  const containing = outputs
    .filter(
      (device) => wanted.length >= MIN_CONTAINED_LENGTH && fold(device.label).includes(wanted)
    )
    .sort((a, b) => a.label.length - b.label.length)
  if (containing.length > 0) return found(containing[0], 'contains')
  const contained = outputs
    .filter((device) => {
      const name = fold(device.label)
      return name.length >= MIN_CONTAINED_LENGTH && wanted.includes(name)
    })
    .sort((a, b) => b.label.length - a.label.length)
  if (contained.length > 0) return found(contained[0], 'contained')
  return none('none')
}

// matchChromiumOutput's device id alone.
export function chromiumOutputForLabel(devices, label) {
  return matchChromiumOutput(devices, label).deviceId
}

// set_stream_bus's linear ramp for one of stream attenuation's exponential moves: the time the
// exponential takes to come within 5 % of where it goes (three time constants).
export function busRampMs(timeConstantSeconds) {
  const seconds = Number(timeConstantSeconds)
  if (!Number.isFinite(seconds) || seconds <= 0) return 0
  return Math.min(10_000, Math.round(seconds * 3 * 1000))
}

// What the process is told, kept so that only changes are written. Attached to one call's
// process at a time:
//   target  { sinks() -> iterable of { clientId } (every remote microphone it plays),
//             streamSinks() -> iterable of { sinkNode, clientId } (every stream's sound it
//             plays; optional),
//             setStream({ client, gain, muted }), setOutput({ volume, deafened }),
//             setSinkAudio({ sink, gain, muted }), setStreamBus({ gain, ramp_ms }) }, each write
//             a promise (false or a rejection when it was not written)
//   timers  { setTimeout, clearTimeout }: a release of the stream bus waits for its hold
export function createNativePlayout({ log = console, timers = globalThis } = {}) {
  let target = null
  let sentOutput = null
  // client id -> { gain, muted } last written for it
  const sentStreams = new Map()
  // stream sound's sink -> { gain, muted } last written for it
  const sentSinks = new Map()
  // client ids the process last said are talking
  const talking = new Set()
  // The stream bus: the gain last asked of the process (it starts at 1 with the call), and a
  // release waiting for its hold.
  let busTarget = 1
  let busTimer = null

  const write = (promise, request) =>
    Promise.resolve(promise).catch((err) =>
      log.warn(`[nativePlayout] ${request} was refused:`, err?.message ?? err)
    )
  const clearBusTimer = () => {
    if (busTimer != null) timers.clearTimeout(busTimer)
    busTimer = null
  }
  const reset = () => {
    sentOutput = null
    sentStreams.clear()
    sentSinks.clear()
    talking.clear()
    clearBusTimer()
    busTarget = 1
  }
  const streamSinks = () => (typeof target?.streamSinks === 'function' ? target.streamSinks() : [])

  function clients() {
    const present = new Set()
    for (const sink of target.sinks()) {
      if (sink?.clientId != null) present.add(String(sink.clientId))
    }
    return present
  }

  return {
    get attached() {
      return target != null
    },
    // Another call's process from now on: everything is written to it once more at the next sync.
    attach(next) {
      target = next ?? null
      reset()
    },
    // No process plays the others' voices any more: nothing is written, nobody is talking.
    detach() {
      target = null
      reset()
    },
    // Writes what differs from what the process was last told: the output, each person it plays
    // (`stateOf(clientId)` -> { gain, muted }, nativeStreamState's) and each stream's sound it
    // plays (`streamStateOf(clientId)`, the sharer's stream volume and mute, the same shape).
    sync({ volume, deafened, stateOf, streamStateOf }) {
      if (!target) return
      const output = nativeOutputState({ volume, deafened })
      if (sentOutput?.volume !== output.volume || sentOutput?.deafened !== output.deafened) {
        sentOutput = output
        write(target.setOutput(output), 'set_output')
      }
      const present = clients()
      for (const client of present) {
        const state = stateOf(client)
        const sent = sentStreams.get(client)
        if (sent && sent.gain === state.gain && sent.muted === state.muted) continue
        sentStreams.set(client, { gain: state.gain, muted: state.muted })
        write(target.setStream({ client, gain: state.gain, muted: state.muted }), 'set_stream')
      }
      // A person with no sink here has nothing to set; their next sink carries its own state.
      for (const client of [...sentStreams.keys()]) {
        if (!present.has(client)) sentStreams.delete(client)
      }
      const sinksNow = new Set()
      for (const sink of streamSinks()) {
        if (sink?.sinkNode == null || sink.clientId == null || !streamStateOf) continue
        sinksNow.add(sink.sinkNode)
        const state = streamStateOf(String(sink.clientId))
        const sent = sentSinks.get(sink.sinkNode)
        if (sent && sent.gain === state.gain && sent.muted === state.muted) continue
        sentSinks.set(sink.sinkNode, { gain: state.gain, muted: state.muted })
        write(
          target.setSinkAudio({ sink: sink.sinkNode, gain: state.gain, muted: state.muted }),
          'set_sink_audio'
        )
      }
      for (const sink of [...sentSinks.keys()]) {
        if (!sinksNow.has(sink)) sentSinks.delete(sink)
      }
    },
    // A stream's sound added with this state (add_sink carries it): nothing to write for it until
    // the state changes.
    streamSinkAdded(sinkNode, state) {
      if (!target || sinkNode == null || !state) return
      sentSinks.set(sinkNode, { gain: state.gain, muted: state.muted })
    },
    // Stream attenuation: the bus's gain for this moment (duckTarget's). Planned as the app's own
    // bus is (rampPlan, from the last target scheduled): a duck is written at once and a release
    // after its hold, each as one linear ramp (busRampMs); a move during a hold replaces the
    // release waiting. Only changes are written.
    setBus(next) {
      if (!target) return
      const plan = rampPlan(busTarget, next)
      if (!plan) return
      busTarget = plan.target
      clearBusTimer()
      const send = () => {
        busTimer = null
        if (!target) return
        write(
          target.setStreamBus({ gain: plan.target, ramp_ms: busRampMs(plan.timeConstant) }),
          'set_stream_bus'
        )
      }
      const delayMs = Math.max(0, Number(plan.delay) || 0) * 1000
      if (delayMs > 0) busTimer = timers.setTimeout(send, delayMs)
      else send()
    },
    // The gain the bus was last scheduled to reach (1 while nothing was asked).
    get busTarget() {
      return busTarget
    },
    // remote_talking: returns whether it changed who is talking.
    setTalking(client, on) {
      if (!target || client == null) return false
      const id = String(client)
      if (talking.has(id) === (on === true)) return false
      if (on === true) talking.add(id)
      else talking.delete(id)
      return true
    },
    // One { clientId, talking } per remote microphone played, as playback.js lists Chromium's.
    // `detecting`: whether talking is looked for at all (stream attenuation for others on); when
    // it is not, nobody counts as talking, as with Chromium's detectors stopped.
    talkers(detecting) {
      if (!target) return []
      const list = []
      for (const sink of target.sinks()) {
        if (sink?.clientId == null) continue
        const clientId = String(sink.clientId)
        list.push({ clientId, talking: detecting === true && talking.has(clientId) })
      }
      return list
    },
    // The client ids the process last said are talking, whatever attenuation needs.
    talkingClients() {
      return [...talking]
    }
  }
}
