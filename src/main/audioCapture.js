// Main-process manager for native screenshare-audio capture. Owns the
// utilityProcess running the audio-capture addon (see audioCaptureHost.js)
// and bridges it to the renderer:
//   control plane: audiocapture:* IPC (invoke/handle + error events)
//   data plane:    a MessageChannelMain pair - port1 to the host, port2 to
//                  the renderer - carrying 10ms PCM frames as transferables.
import { utilityProcess, MessageChannelMain, ipcMain } from 'electron'
import { join } from 'path'
import { isWayland } from './platform'

let host = null
let capabilitiesPromise = null
// webContents of the renderer that started the active capture, for error events
let activeSender = null
let stoppingHost = false
// Resolvers for host replies: a queue per reply type, oldest first. The host
// answers each request as it takes it, so replies of a type come back in the
// order their requests went out, and overlapping requests each get their own.
const pending = new Map()

// The oldest request waiting on `replyType`, removed from its queue, or undefined.
function takePending(replyType) {
  const queue = pending.get(replyType)
  const waiter = queue?.shift()
  if (queue?.length === 0) pending.delete(replyType)
  return waiter
}

function resolvePending(replyType, value) {
  takePending(replyType)?.resolve(value)
}

function rejectPending(reason) {
  for (const queue of pending.values()) {
    for (const { reject } of queue) reject(new Error(reason))
  }
  pending.clear()
}

function noCapture(reason) {
  return { backend: 'none', perApp: false, excludeSelf: false, system: false, reason }
}

function notifyCaptureError(message) {
  if (activeSender && !activeSender.isDestroyed()) {
    activeSender.send('audiocapture:error', { message })
  }
  activeSender = null
}

function hostRequest(type, replyType, payload = {}, ports = []) {
  return new Promise((resolve, reject) => {
    if (!pending.has(replyType)) pending.set(replyType, [])
    pending.get(replyType).push({ resolve, reject })
    host.postMessage({ type, ...payload }, ports)
  })
}

function ensureHost() {
  if (host) return capabilitiesPromise

  host = utilityProcess.fork(join(__dirname, 'audioCaptureHost.js'), [], {
    serviceName: 'audio-capture'
  })

  host.on('message', (msg) => {
    switch (msg?.type) {
      case 'capabilities':
        resolvePending('capabilities', msg.capabilities)
        break
      case 'apps':
        if (msg.error) console.warn('[audioCapture] Native app enumeration failed:', msg.error)
        resolvePending('apps', msg.apps)
        break
      case 'started':
        resolvePending('started', msg.backend)
        break
      case 'error': {
        console.error('[audioCapture] Native capture host reported an error:', msg.message)
        // A pending start gets the error as its rejection; errors outside a
        // start (capture died mid-share) go to the renderer as an event.
        const start = takePending('started')
        if (start) start.reject(new Error(msg.message))
        else notifyCaptureError(msg.message)
        break
      }
    }
  })

  host.on('exit', (code) => {
    host = null
    capabilitiesPromise = null
    rejectPending(`audio-capture host exited (code ${code})`)
    if (!stoppingHost) {
      console.error('[audioCapture] Host process exited unexpectedly:', { code })
      notifyCaptureError(`audio capture process exited unexpectedly (code ${code})`)
    }
    stoppingHost = false
  })

  capabilitiesPromise = hostRequest('init', 'capabilities').catch((err) => {
    console.error('[audioCapture] host init failed:', err.message)
    return noCapture(err.message)
  })
  return capabilitiesPromise
}

export function setupAudioCapture() {
  // The renderer needs the session type to branch its picker UX: on Wayland the OS
  // portal does the video picking, so the source grid is meaningless there.
  ipcMain.handle('audiocapture:get-capabilities', async () => {
    try {
      const caps = await ensureHost()
      if (caps.backend === 'none' && caps.reason) {
        console.warn('[audioCapture] native capture unavailable:', caps.reason)
      }
      return { ...caps, wayland: isWayland, platform: process.platform }
    } catch (err) {
      console.error('[audioCapture] Failed to query native capture capabilities:', err)
      return {
        ...noCapture(err?.message ?? 'audio capture host unavailable'),
        wayland: isWayland,
        platform: process.platform
      }
    }
  })

  ipcMain.handle('audiocapture:list-apps', async () => {
    try {
      await ensureHost()
      if (!host) return []
      return await hostRequest('list-apps', 'apps')
    } catch (err) {
      console.error('[audioCapture] Failed to enumerate playback applications:', err)
      throw err
    }
  })

  // Start capture: hands the host one end of a fresh MessageChannel and the
  // renderer the other, then tells the host to begin. Resolves with the
  // backend name once frames are flowing.
  ipcMain.handle('audiocapture:start', async (event, options) => {
    await ensureHost()
    if (!host) throw new Error('audio capture unavailable')

    const { port1, port2 } = new MessageChannelMain()
    activeSender = event.sender
    // Renderer must receive the PCM port before frames start so none are
    // dropped by an unattached port.
    event.sender.postMessage('audiocapture:port', null, [port2])
    try {
      const backend = await hostRequest('start', 'started', { options }, [port1])
      return { backend }
    } catch (err) {
      activeSender = null
      console.error('[audioCapture] Failed to start native screen audio:', err)
      throw err
    }
  })

  ipcMain.handle('audiocapture:stop', () => {
    activeSender = null
    if (host) host.postMessage({ type: 'stop' })
  })
}

export function stopAudioCaptureHost() {
  if (host) {
    stoppingHost = true
    host.postMessage({ type: 'stop' })
    host.kill()
    host = null
    capabilitiesPromise = null
  }
}
