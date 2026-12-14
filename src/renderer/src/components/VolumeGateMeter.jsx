/* eslint-disable react/prop-types -- The renderer does not use runtime PropTypes. */
import { useState, useEffect, useRef } from 'react'
import {
  acquireMicCapture,
  buildMicGraph,
  getRawMicStream,
  onRawMicStreamChange,
  readLiveMicMeter,
  setLiveMicTestPlayback,
  setMicTestActive
} from '../lib/soup'
import { speechLevel } from './nativeVoiceAudio'

// What a running Test Mic plays: the call's committed chain, or this meter's own
// graph ({ ctx, graph }) out of a call.
const LIVE_TEST = 'live'

// With native voice, a reading of the voice process older than this (it sends one every 40 ms
// while the input is open, none while it is lost) no longer stands: the bar drops to zero.
const NATIVE_READING_STALE_MS = 200

// Ends a running test's playback. Only refs and soup, so effect cleanups can call it.
function stopTestPlayback(test) {
  if (test === LIVE_TEST) {
    setLiveMicTestPlayback(false)
    return
  }
  try {
    test.graph.output.disconnect(test.ctx.destination)
  } catch {
    // Already detached when its graph stopped.
  }
  setMicTestActive(false)
}

// What the meter draws, whichever path feeds it.
function GateMeterView({
  threshold,
  onThresholdChange,
  audioLevel,
  inCall,
  testPlaying,
  onStartTest,
  onStopTest,
  meterGated,
  meterGateOpen
}) {
  // The gate threshold is stored as a unitless 0-100 level (the same scale the
  // live meter reports). The slider presents it in dB from -50 to +50, a plain
  // linear relabel of that 0-100 range, so nothing downstream has to change.
  const thresholdDb = Math.round(threshold - 50)
  const dbLabel = `${thresholdDb > 0 ? '+' : ''}${thresholdDb} dB`

  return (
    <div className="volume-gate-meter">
      <div className="vg-slider-row">
        <div className="vg-meter">
          {/* Live mic level, behind the slider so the threshold thumb reads
              against your actual input on a shared 0-100 scale. */}
          <div className="vg-track">
            <div className="vg-fill" style={{ width: `${audioLevel}%` }} />
          </div>
          <input
            type="range"
            className="vg-slider"
            min={-50}
            max={50}
            step={1}
            value={thresholdDb}
            onChange={(e) => onThresholdChange(Number(e.target.value) + 50)}
            aria-label="Voice gate threshold"
            aria-valuetext={dbLabel}
          />
        </div>
        <span className="vg-value">{dbLabel}</span>
      </div>
      {inCall && (
        <p className="settings-section-desc" style={{ marginTop: 8 }}>
          You&apos;re in a voice channel, so this shows what your mic is sending with the applied
          settings. Changes preview after you hit Apply.
        </p>
      )}
      <div style={{ display: 'flex', gap: 8, alignItems: 'center', marginTop: 8 }}>
        <button
          className="vg-test-btn"
          onClick={() => (testPlaying ? onStopTest() : onStartTest())}
        >
          {testPlaying ? 'Stop Test' : 'Test Mic'}
        </button>
        {testPlaying && (
          <p className="volume-gate-info" style={{ margin: 0 }}>
            {meterGated ? (
              meterGateOpen ? (
                <span className="vg-status vg-on">Audio transmitting</span>
              ) : (
                <span className="vg-status vg-off">Audio filtered</span>
              )
            ) : (
              <span className="vg-status" style={{ color: 'var(--color-text-secondary)' }}>
                Gate disabled
              </span>
            )}
          </p>
        )}
      </div>
    </div>
  )
}

// The browser's path: the call's committed chain, or a capture and graph of its own.
function BrowserVolumeGateMeter({ threshold, onThresholdChange, micSettings, gateEnabled }) {
  const [audioLevel, setAudioLevel] = useState(0)
  const [ownGraph, setOwnGraph] = useState(null)
  const [testPlaying, setTestPlaying] = useState(false)
  const [meterGated, setMeterGated] = useState(false)
  const [meterGateOpen, setMeterGateOpen] = useState(false)

  // The call's capture, when joined to a voice channel. Chromium binds audio
  // processing to the first capture open on a device, so opening a second one
  // here would both show stale processing and poison the call's next republish.
  // While joined, the meter builds nothing and shows the call's committed chain
  // instead: *applied* settings, not the draft. Out of a call it builds the same
  // graph from the draft, so suppression, the gate and the threshold preview live.
  const [liveMicStream, setLiveMicStream] = useState(() => getRawMicStream())
  useEffect(() => onRawMicStreamChange(setLiveMicStream), [])

  const meterRafRef = useRef(null)
  const testRef = useRef(null)

  const thresholdRef = useRef(threshold)
  useEffect(() => {
    thresholdRef.current = threshold
  }, [threshold])

  // ── stopTest defined early so effects below can reference it ──────
  const stopTest = () => {
    const test = testRef.current
    if (!test) return
    testRef.current = null
    stopTestPlayback(test)
    setTestPlaying(false)
  }

  // Closing settings mid-test only tears down the audio graph, so lift the
  // call mute here too or peers would keep hearing nothing.
  useEffect(
    () => () => {
      const test = testRef.current
      testRef.current = null
      if (test) stopTestPlayback(test)
    },
    []
  )

  // Stop when gate toggle actually changes value (not just re-renders)
  const gateEnabledPrevRef = useRef(gateEnabled)
  useEffect(() => {
    if (gateEnabledPrevRef.current !== gateEnabled) {
      gateEnabledPrevRef.current = gateEnabled
      stopTest()
    }
  }, [gateEnabled])

  // Stop when any mic setting that affects the stream changes, and when the
  // call's capture comes, goes or is replaced.
  useEffect(() => {
    stopTest()
  }, [
    micSettings.deviceId,
    micSettings.echoCancellation,
    micSettings.noiseSuppression,
    micSettings.autoGainControl,
    micSettings.useRnnoise,
    micSettings.hifiVoice,
    liveMicStream
  ])

  // ── Out of a call: own capture and the mic graph, from the draft ──
  useEffect(() => {
    if (liveMicStream) return
    let ctx, stream, graph
    let cancelled = false
    const release = () => {
      graph?.stop()
      stream?.getTracks().forEach((track) => track.stop())
      if (ctx && ctx.state !== 'closed') ctx.close().catch(() => {})
    }
    const init = async () => {
      try {
        ctx = new (window.AudioContext || window.webkitAudioContext)({ sampleRate: 48000 })
        // This meter owns the only capture. Goes through the shared acquire so
        // the previous one is fully released before the new one opens, otherwise
        // Chromium reuses its processing config and toggling AGC here changes
        // nothing.
        stream = await acquireMicCapture(micSettings)
        if (cancelled) {
          release()
          return
        }
        if (ctx.state === 'suspended') await ctx.resume()
        // The live chain's own builder, so the preview is wired as a call is.
        graph = await buildMicGraph(ctx, stream, micSettings, { threshold: thresholdRef.current })
        if (cancelled) {
          release()
          return
        }
        setOwnGraph({ ctx, graph })
      } catch (err) {
        if (!cancelled) console.error('[VolumeGateMeter] init failed', err)
        release()
      }
    }

    init()

    return () => {
      cancelled = true
      // A test playing this graph ends with it.
      const test = testRef.current
      if (test && test !== LIVE_TEST && test.graph === graph) {
        testRef.current = null
        stopTestPlayback(test)
        setTestPlaying(false)
      }
      release()
      setOwnGraph(null)
    }
  }, [
    micSettings.deviceId,
    micSettings.echoCancellation,
    micSettings.noiseSuppression,
    micSettings.autoGainControl,
    micSettings.useRnnoise,
    micSettings.useVolumeGate,
    micSettings.sampleRate,
    micSettings.channelCount,
    // Hi-Fi Voice changes the capture layout and disables the browser DSP, so
    // the meter has to reopen on it like any other constraint-affecting setting.
    micSettings.hifiVoice,
    liveMicStream
  ])

  // ── Level-meter polling loop ──────────────────────────────────────
  // In a call: the committed chain's last reading (its own 25 Hz tick moves the
  // gate). Out of a call: one update of this meter's graph per frame.
  useEffect(() => {
    if (!liveMicStream && !ownGraph) return

    const loop = () => {
      let level = 0
      let gated = false
      let gateOpen = false
      if (liveMicStream) {
        const reading = readLiveMicMeter()
        if (reading) ({ level, gated, gateOpen } = reading)
      } else {
        const reading = ownGraph.graph.update(thresholdRef.current)
        level = reading.level
        gated = ownGraph.graph.gated
        gateOpen = reading.gateOpen
      }
      setAudioLevel(Math.min(100, level))
      setMeterGated(gated)
      setMeterGateOpen(gateOpen)
      meterRafRef.current = requestAnimationFrame(loop)
    }

    loop()
    return () => cancelAnimationFrame(meterRafRef.current)
  }, [liveMicStream, ownGraph])

  // ── Test: play back what is sent (the gate, when on, is in the graph) ─
  const startTest = () => {
    if (testRef.current) return
    if (liveMicStream) {
      setLiveMicTestPlayback(true)
      testRef.current = LIVE_TEST
    } else {
      if (!ownGraph) return
      try {
        ownGraph.graph.output.connect(ownGraph.ctx.destination)
      } catch (err) {
        console.error('[VolumeGateMeter] test connect failed', err)
        return
      }
      testRef.current = ownGraph
      // We are hearing ourselves; peers in a call must not.
      setMicTestActive(true)
    }
    setTestPlaying(true)
  }

  return (
    <GateMeterView
      threshold={threshold}
      onThresholdChange={onThresholdChange}
      audioLevel={audioLevel}
      inCall={liveMicStream != null}
      testPlaying={testPlaying}
      onStartTest={startTest}
      onStopTest={stopTest}
      meterGated={meterGated}
      meterGateOpen={meterGateOpen}
    />
  )
}

// Ends a native test: the call's through soup (LIVE_TEST), or the preview's monitor. Only soup and
// the session, so effect cleanups can call it.
function stopNativeTest(test) {
  if (test === LIVE_TEST) {
    stopTestPlayback(test)
    return
  }
  test.setMonitor(false).catch(() => {})
  setMicTestActive(false)
}

// Native voice (lib/soup/nativeVoice.js). In a call, as the browser's meter in a call: soup's
// reading of the call (readLiveMicMeter, from its mic_level) each frame, so the meter shows the
// applied settings, and Test Mic through soup (setLiveMicTestPlayback, which turns the call's
// monitor on and holds our speaking signal off). Out of a call, the settings page's preview,
// which follows the draft: its mic_level readings, and Test Mic as its monitor, our speaking
// signal held off meanwhile as for the browser's path.
//   session  the voice session: the preview's, or the call's (a new one is a replaced call, which
//            ends a running test); null while there is none (the bar rests)
//   inCall   whether a native call holds the microphone
function NativeVolumeGateMeter({
  session,
  inCall,
  threshold,
  onThresholdChange,
  micSettings,
  gateEnabled
}) {
  const [audioLevel, setAudioLevel] = useState(0)
  const [callGated, setCallGated] = useState(false)
  const [meterGateOpen, setMeterGateOpen] = useState(false)
  const [testPlaying, setTestPlaying] = useState(false)
  const testRef = useRef(null)

  const stopTest = () => {
    const test = testRef.current
    if (!test) return
    testRef.current = null
    stopNativeTest(test)
    setTestPlaying(false)
  }

  // Closing settings mid-test stops the monitor and lifts the test's hold on our speaking.
  useEffect(
    () => () => {
      const test = testRef.current
      testRef.current = null
      if (test) stopNativeTest(test)
    },
    []
  )

  // The same stops as the browser's meter: the gate switched, a setting that changes what is
  // captured, and the call or the preview coming, going or being replaced (a call starting ends
  // the test).
  const gateEnabledPrevRef = useRef(gateEnabled)
  useEffect(() => {
    if (gateEnabledPrevRef.current !== gateEnabled) {
      gateEnabledPrevRef.current = gateEnabled
      stopTest()
    }
  }, [gateEnabled])

  useEffect(() => {
    stopTest()
  }, [
    micSettings.nativeInputDeviceId,
    micSettings.echoCancellation,
    micSettings.noiseSuppression,
    micSettings.autoGainControl,
    micSettings.useRnnoise,
    micSettings.hifiVoice,
    session,
    inCall
  ])

  // ── In a call: soup's reading of the call, each frame ──
  useEffect(() => {
    if (!inCall) return
    let frame = null
    const loop = () => {
      const reading = readLiveMicMeter()
      setAudioLevel(speechLevel(reading?.level))
      setCallGated(reading?.gated === true)
      setMeterGateOpen(reading?.gateOpen === true)
      frame = requestAnimationFrame(loop)
    }
    loop()
    return () => {
      cancelAnimationFrame(frame)
      // The call's last reading is not the microphone's once the call is gone: silence until
      // the preview's first.
      setAudioLevel(0)
      setMeterGateOpen(false)
    }
  }, [inCall])

  // ── Out of a call: the preview's readings, every 40 ms while its input is open ──
  useEffect(() => {
    if (inCall || !session) return
    let stale = null
    const rest = () => {
      clearTimeout(stale)
      setAudioLevel(0)
      setMeterGateOpen(false)
    }
    const take = (reading) => {
      if (!reading) return
      setAudioLevel(speechLevel(reading.level))
      setMeterGateOpen(reading.gate_open === true)
      clearTimeout(stale)
      stale = setTimeout(rest, NATIVE_READING_STALE_MS)
    }
    take(session.lastMicLevel)
    const stopLevels = session.on('mic_level', take)
    const stopDevices = session.on('mic_device', (device) => {
      if (device?.state === 'lost') rest()
    })
    return () => {
      stopLevels()
      stopDevices()
      rest()
    }
  }, [session, inCall])

  const startTest = () => {
    if (testRef.current) return
    if (inCall) {
      setLiveMicTestPlayback(true)
      testRef.current = LIVE_TEST
    } else {
      if (!session) return
      session.setMonitor(true).catch((err) => {
        console.error('[VolumeGateMeter] test monitor failed', err)
      })
      testRef.current = session
      // We are hearing ourselves; peers in a call must not.
      setMicTestActive(true)
    }
    setTestPlaying(true)
  }

  return (
    <GateMeterView
      threshold={threshold}
      onThresholdChange={onThresholdChange}
      audioLevel={audioLevel}
      inCall={inCall}
      testPlaying={testPlaying}
      onStartTest={startTest}
      onStopTest={stopTest}
      meterGated={inCall ? callGated : micSettings.useVolumeGate === true}
      meterGateOpen={meterGateOpen}
    />
  )
}

// The settings' voice gate meter and Test Mic. `mode` says which path feeds it
// (useNativeVoiceMic): 'chromium', the browser's; 'native', the voice process (`session`,
// `inCall`); 'pending', neither yet (main has not said whether native voice is on), so nothing
// is opened.
function VolumeGateMeter({ mode = 'chromium', session = null, inCall = false, ...props }) {
  if (mode === 'native') {
    return <NativeVolumeGateMeter session={session} inCall={inCall} {...props} />
  }
  if (mode === 'pending') {
    return (
      <GateMeterView
        threshold={props.threshold}
        onThresholdChange={props.onThresholdChange}
        audioLevel={0}
        inCall={false}
        testPlaying={false}
        onStartTest={() => {}}
        onStopTest={() => {}}
        meterGated={false}
        meterGateOpen={false}
      />
    )
  }
  return <BrowserVolumeGateMeter {...props} />
}

export default VolumeGateMeter
