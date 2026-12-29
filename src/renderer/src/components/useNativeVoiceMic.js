import { useEffect, useRef, useState, useSyncExternalStore } from 'react'
import { getRawMicStream, micInCall, onMicInCallChange, onRawMicStreamChange } from '../lib/soup'
import {
  currentNativeVoice,
  nativeVoiceStatus,
  onNativeVoiceSession,
  openNativeVoicePreview
} from '../lib/soup/nativeVoice'
import {
  audioPageMode,
  changedFields,
  nativeMicProfile,
  nativeMicSettings,
  previewBusy,
  storedDevice
} from './nativeVoiceAudio'

// The audio settings page's side of native voice (lib/soup/nativeVoice.js). Returns
//   mode       'pending', 'native' or 'chromium' (audioPageMode in nativeVoiceAudio.js)
//   shownMode  the same, with 'pending' drawn as the last answer was (nothing is opened for it)
//   inCall     in 'native', whether a native call holds the microphone: the meter and Test Mic
//              then go through soup (readLiveMicMeter, setLiveMicTestPlayback), as for a call on
//              the browser's path
//   session    in 'native', the voice session: the call's while one is open (the page asks it
//              for the device lists only, and a new one is a replaced call), else the page's own
//              preview once it is open; null otherwise
//   devices    the voice process's lists { inputs, outputs }, or null before the first
//
// Out of a call the page runs a preview of its own for as long as it is shown, from the draft
// settings: the chain's settings reach it with set_mic and the devices with set_devices as the
// draft changes, and Hi-Fi on or off opens another (another profile is another preview). A call
// of this window takes the voice process over (nativeVoice.js closes the preview first), and
// soup gives the call the applied settings: the page sends it nothing itself. When the call
// ends, the page opens a preview again.

// How long to wait before asking again for a preview while the window's voice process is taken
// (previewBusy), or after a call closed the preview's.
const PREVIEW_RETRY_MS = 500

// Last answers, kept module-side so that the page coming back draws them at once instead of
// the empty state for a frame.
let cachedStatus = null
let cachedDevices = null

const isOpenCall = (session) => session?.kind === 'call' && session.state === 'open'

export function useNativeVoiceMic(draft) {
  const [status, setStatus] = useState(null)
  // The window's open voice session (a call's, or this page's preview), the browser's
  // microphone capture of a call, and whether the microphone is in a call on either path.
  const windowSession = useSyncExternalStore(onNativeVoiceSession, currentNativeVoice)
  const browserCall = useSyncExternalStore(onRawMicStreamChange, getRawMicStream)
  const inCall = useSyncExternalStore(onMicInCallChange, micInCall)
  const [preview, setPreview] = useState(null)
  const [previewFailed, setPreviewFailed] = useState(false)
  const [devices, setDevices] = useState(cachedDevices)

  // The latest draft, for a preview opened later, and what the open preview was last told.
  const draftRef = useRef(draft)
  useEffect(() => {
    draftRef.current = draft
  })
  const toldRef = useRef(null)

  useEffect(() => {
    let cancelled = false
    nativeVoiceStatus().then((answer) => {
      cachedStatus = answer
      if (!cancelled) setStatus(answer)
    })
    return () => {
      cancelled = true
    }
  }, [])

  const nativeCall = isOpenCall(windowSession) ? windowSession : null
  const mode = audioPageMode({ status, inCall, browserCall, nativeCall, previewFailed })
  const callShown = mode === 'native' && (inCall || nativeCall != null)
  const previewWanted = mode === 'native' && !callShown
  const profile = nativeMicProfile(draft)

  // ── The preview: open while wanted, closed when not (no voice process outlives the page) ──
  useEffect(() => {
    if (!previewWanted) return
    let cancelled = false
    let handle = null
    let retry = null
    const later = () => {
      clearTimeout(retry)
      retry = setTimeout(attempt, PREVIEW_RETRY_MS)
    }
    function attempt() {
      retry = null
      const current = draftRef.current
      const told = {
        input: storedDevice(current.nativeInputDeviceId),
        output: storedDevice(current.nativeOutputDeviceId),
        settings: nativeMicSettings(current)
      }
      const params = {
        input: { device: told.input },
        output: { device: told.output },
        settings: told.settings,
        opus: profile
      }
      const keep = (session) => {
        handle = session
      }
      openNativeVoicePreview(params, { onSession: keep }).then(
        (session) => {
          handle = session
          if (cancelled) {
            session.close()
            return
          }
          toldRef.current = told
          session.onFailure((reason) => {
            if (cancelled) return
            console.warn('[AudioSettings] The native voice preview failed:', reason)
            setPreviewFailed(true)
          })
          // Closed by a call of this window taking the voice process: once the call is shown,
          // this effect is cleaned up; should the call not open, the preview comes back.
          session.on('exit', () => {
            if (cancelled || session.failure != null) return
            toldRef.current = null
            setPreview(null)
            later()
          })
          setPreview(session)
        },
        (err) => {
          handle = null
          if (cancelled) return
          if (previewBusy(err)) {
            later()
            return
          }
          console.warn(
            '[AudioSettings] The native voice preview did not open:',
            err?.message ?? err
          )
          setPreviewFailed(true)
        }
      )
    }
    attempt()
    return () => {
      cancelled = true
      clearTimeout(retry)
      handle?.close()
      toldRef.current = null
      setPreview(null)
    }
  }, [previewWanted, profile])

  // ── The draft's chain settings and devices reach the open preview ──
  const settingsKey = JSON.stringify(nativeMicSettings(draft))
  const input = storedDevice(draft.nativeInputDeviceId)
  const output = storedDevice(draft.nativeOutputDeviceId)
  const previewOpen = preview != null && preview.state === 'open' ? preview : null

  useEffect(() => {
    const told = toldRef.current
    if (!previewOpen || !told) return
    const changed = changedFields(told.settings, JSON.parse(settingsKey))
    if (!changed) return
    told.settings = { ...told.settings, ...changed }
    previewOpen.setMic(changed).catch((err) => {
      console.warn('[AudioSettings] The native voice preview refused a setting:', err?.message)
      setPreviewFailed(true)
    })
  }, [previewOpen, settingsKey])

  useEffect(() => {
    const told = toldRef.current
    if (!previewOpen || !told) return
    const change = {}
    if (input !== told.input) change.input = { device: input }
    if (output !== told.output) change.output = { device: output }
    if (!change.input && !change.output) return
    told.input = input
    told.output = output
    previewOpen.setDevices(change).catch((err) => {
      console.warn('[AudioSettings] The native voice preview refused a device:', err?.message)
    })
  }, [previewOpen, input, output])

  const session = mode !== 'native' ? null : callShown ? nativeCall : previewOpen

  // ── The device lists of whichever session there is, kept current ──
  useEffect(() => {
    if (!session) return
    let cancelled = false
    const take = (lists) => {
      if (cancelled || !lists) return
      cachedDevices = {
        inputs: Array.isArray(lists.inputs) ? lists.inputs : [],
        outputs: Array.isArray(lists.outputs) ? lists.outputs : []
      }
      setDevices(cachedDevices)
    }
    const stop = session.on('devices_changed', take)
    session.devices().then(take, (err) => {
      if (!cancelled)
        console.warn('[AudioSettings] No device lists from native voice:', err?.message)
    })
    return () => {
      cancelled = true
      stop()
    }
  }, [session])

  return {
    mode,
    shownMode: mode === 'pending' ? pendingMode(cachedStatus) : mode,
    inCall: callShown,
    session,
    devices
  }
}

function pendingMode(lastStatus) {
  return lastStatus?.enabled === true && lastStatus?.available === true ? 'native' : 'chromium'
}
