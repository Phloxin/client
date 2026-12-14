// The others' voices while the native voice process plays them (soup/nativeVoiceCall.js): what
// the process is told of the output (volume, deafen) and of each person (volume, mute), and who it
// says is talking. playback.js owns the stored settings and calls into this; nothing here touches
// a browser API, so node:test drives it.
//   node --test src/renderer/src/lib/soup/nativePlayout.test.mjs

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

// What the process is told, kept so that only changes are written. Attached to one call's
// process at a time:
//   target  { sinks() -> iterable of { clientId } (every remote microphone it plays),
//             setStream({ client, gain, muted }), setOutput({ volume, deafened }) }, each write
//             a promise (false or a rejection when it was not written)
export function createNativePlayout({ log = console } = {}) {
  let target = null
  let sentOutput = null
  // client id -> { gain, muted } last written for it
  const sentStreams = new Map()
  // client ids the process last said are talking
  const talking = new Set()

  const write = (promise, request) =>
    Promise.resolve(promise).catch((err) =>
      log.warn(`[nativePlayout] ${request} was refused:`, err?.message ?? err)
    )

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
      sentOutput = null
      sentStreams.clear()
      talking.clear()
    },
    // No process plays the others' voices any more: nothing is written, nobody is talking.
    detach() {
      target = null
      sentOutput = null
      sentStreams.clear()
      talking.clear()
    },
    // Writes what differs from what the process was last told: the output, and each person it
    // plays (`stateOf(clientId)` -> { gain, muted }, nativeStreamState's).
    sync({ volume, deafened, stateOf }) {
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
