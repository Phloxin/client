import { useEffect, useRef, useState } from 'react'
import {
  IconAlertTriangle,
  IconDownload,
  IconLoader2,
  IconPlayerPauseFilled,
  IconPlayerPlayFilled,
  IconVolume,
  IconVolumeOff
} from '@tabler/icons-react'
import { useAnimationCategory, useSettings } from '../context/SettingsContext'
import { useWheelSlider } from '../lib/useWheelSlider'
import {
  barFill,
  claimPlayback,
  knownDuration,
  metaLine,
  publishVolume,
  readVolume,
  releasePlayback,
  SEEK_STEP_S,
  seekLabel,
  subscribeVolume,
  writeVolume
} from '../lib/audioPlayback'
import { chromiumOutputRoute, onChromiumOutputChange } from '../lib/soup/playback'
import './AudioAttachment.css'

const bufferedRanges = (el) =>
  Array.from({ length: el.buffered.length }, (_, i) => [el.buffered.start(i), el.buffered.end(i)])

// The bar's fill, written straight to the element: per frame while playing,
// with no React render and no CSS transition in the way. A drag owns the thumb.
function paintSeekBar(el, bar, dragging) {
  if (!el || !bar) return
  const fill = barFill(el.currentTime, el.duration, bufferedRanges(el))
  bar.style.setProperty('--played', `${fill.played}%`)
  bar.style.setProperty('--buffered', `${fill.buffered}%`)
  if (!dragging && knownDuration(el.duration)) bar.value = String(el.currentTime)
}

// An audio attachment with its own controls over a hidden <audio>. The card
// has the same height in every state, so the feed's anchor row never moves
// when metadata arrives or the file fails.
// eslint-disable-next-line react/prop-types -- The renderer does not use runtime PropTypes.
export default function AudioAttachment({ attachment, onDownload }) {
  // eslint-disable-next-line react/prop-types -- The renderer does not use runtime PropTypes.
  const { url, name, size, description } = attachment
  const motion = useAnimationCategory('messages')
  const chosenOutputId = useSettings().micSettings?.outputDeviceId || 'default'
  // With native voice on, Chromium's sounds follow the native output (playback.js).
  const [route, setRoute] = useState(() => chromiumOutputRoute())
  useEffect(() => onChromiumOutputChange(() => setRoute(chromiumOutputRoute())), [])
  const outputDeviceId = route.following ? route.deviceId : chosenOutputId
  const audioRef = useRef(null)
  const seekRef = useRef(null)
  const draggingRef = useRef(false)
  // 'idle' (at 0, not started), 'playing', 'paused' (mid-way) or 'error'.
  const [status, setStatus] = useState('idle')
  const [busy, setBusy] = useState(false)
  const [duration, setDuration] = useState(NaN)
  // Whole seconds are enough for the text; the bar is drawn per frame below.
  const [clock, setClock] = useState(0)
  const [volume, setVolume] = useState(() => readVolume(localStorage))
  const [downloading, setDownloading] = useState(false)
  const canSeek = knownDuration(duration) && status !== 'error'

  const paintBar = () => paintSeekBar(audioRef.current, seekRef.current, draggingRef.current)

  useEffect(() => {
    if (status !== 'playing') return
    let frame = requestAnimationFrame(function tick() {
      paintSeekBar(audioRef.current, seekRef.current, draggingRef.current)
      frame = requestAnimationFrame(tick)
    })
    return () => cancelAnimationFrame(frame)
  }, [status])

  // One player sounds at a time; a card that goes away stops.
  useEffect(() => {
    const el = audioRef.current
    const player = { pause: () => el.pause() }
    const onPlay = () => claimPlayback(player)
    const onStop = () => releasePlayback(player)
    el.addEventListener('play', onPlay)
    el.addEventListener('pause', onStop)
    el.addEventListener('ended', onStop)
    return () => {
      el.removeEventListener('play', onPlay)
      el.removeEventListener('pause', onStop)
      el.removeEventListener('ended', onStop)
      el.pause()
      releasePlayback(player)
      // Drop the source so the decoder and any open range request end with
      // the card, not when the element is collected.
      el.removeAttribute('src')
      el.load()
    }
  }, [])

  // One volume for every card: a change on any card reaches the one that is
  // sounding, and every card's controls, at once.
  useEffect(
    () =>
      subscribeVolume((next) => {
        setVolume(next)
        const el = audioRef.current
        if (!el) return
        el.volume = next.volume / 100
        el.muted = next.muted
      }),
    []
  )

  // A device change applies to a card that is already playing.
  useEffect(() => {
    const el = audioRef.current
    if (typeof el?.setSinkId !== 'function' || el.sinkId === outputDeviceId) return
    el.setSinkId(outputDeviceId).catch((err) => console.error('[audio] setSinkId failed:', err))
  }, [outputDeviceId])

  const applyVolume = (next) => {
    const el = audioRef.current
    if (!el) return
    el.volume = next.volume / 100
    el.muted = next.muted
  }

  // This card hears its own change through the subscription above.
  const changeVolume = (next) => {
    writeVolume(localStorage, next)
    publishVolume(next)
  }

  const togglePlay = async () => {
    const el = audioRef.current
    if (!el || status === 'error') return
    if (!el.paused) {
      el.pause()
      return
    }
    // Another card may have changed the shared volume since this one mounted.
    const saved = readVolume(localStorage)
    setVolume(saved)
    applyVolume(saved)
    setBusy(true)
    try {
      await el.play()
    } catch (err) {
      // A pause before playback began is not a failure.
      if (err?.name !== 'AbortError') {
        console.error('[audio] play failed:', err)
        setStatus('error')
      }
      setBusy(false)
    }
  }

  const seekTo = (t) => {
    const el = audioRef.current
    if (!el || !canSeek) return
    el.currentTime = Math.min(duration, Math.max(0, t))
    setClock(el.currentTime)
    if (status === 'idle') setStatus('paused')
    paintBar()
  }

  const onSeekKey = (e) => {
    // Arrows with a modifier are left to app shortcuts.
    if (e.altKey || e.ctrlKey || e.metaKey || e.shiftKey) return
    const step = {
      ArrowLeft: -SEEK_STEP_S,
      ArrowDown: -SEEK_STEP_S,
      ArrowRight: SEEK_STEP_S,
      ArrowUp: SEEK_STEP_S
    }[e.key]
    if (step == null) return
    e.preventDefault()
    seekTo((audioRef.current?.currentTime ?? 0) + step)
  }

  const wheelRef = useWheelSlider((e) =>
    changeVolume({ volume: Number(e.target.value), muted: false })
  )

  const download = async () => {
    setDownloading(true)
    try {
      await onDownload(attachment)
    } finally {
      setDownloading(false)
    }
  }

  const started = status === 'playing' || status === 'paused'
  const failed = status === 'error'
  const playLabel = status === 'playing' ? 'Pause' : 'Play'
  const PlayIcon = status === 'playing' ? IconPlayerPauseFilled : IconPlayerPlayFilled
  const muted = volume.muted || volume.volume === 0

  return (
    <div
      className="audio-attachment"
      data-status={status}
      data-motion={motion ? 'on' : undefined}
      data-tooltip={description || undefined}
    >
      <audio
        ref={audioRef}
        src={url}
        preload="metadata"
        onLoadedMetadata={(e) => {
          setDuration(e.currentTarget.duration)
          applyVolume(volume)
          paintBar()
        }}
        onDurationChange={(e) => setDuration(e.currentTarget.duration)}
        onProgress={paintBar}
        onPlay={() => setStatus('playing')}
        onPlaying={() => setBusy(false)}
        onWaiting={() => setBusy(true)}
        onPause={(e) => {
          setBusy(false)
          // Another card's start pauses a failed one too; it stays failed.
          if (!e.currentTarget.ended && !e.currentTarget.error) setStatus('paused')
          paintBar()
        }}
        onTimeUpdate={(e) => setClock(Math.floor(e.currentTarget.currentTime))}
        onEnded={(e) => {
          e.currentTarget.currentTime = 0
          setBusy(false)
          setClock(0)
          setStatus('idle')
          paintBar()
        }}
        onError={() => {
          setBusy(false)
          setStatus('error')
        }}
      />
      <div className="audio-attachment-row">
        <button
          type="button"
          className="audio-attachment-play"
          aria-label={failed ? `Can't play ${name}` : `${playLabel} ${name}`}
          data-tooltip={failed ? undefined : playLabel}
          aria-busy={busy || undefined}
          disabled={failed}
          onClick={togglePlay}
        >
          {failed ? (
            <IconAlertTriangle size={18} />
          ) : busy ? (
            motion ? (
              <span className="audio-attachment-ring" aria-hidden="true" />
            ) : (
              <IconLoader2 size={18} aria-hidden="true" />
            )
          ) : (
            <PlayIcon
              key={status === 'playing' ? 'pause' : 'play'}
              size={18}
              className="audio-attachment-icon"
            />
          )}
        </button>
        <div className="audio-attachment-info">
          <span className="audio-attachment-name" data-tooltip={name}>
            {name}
          </span>
          <span className="audio-attachment-meta">
            {failed
              ? "Can't play this file"
              : metaLine({ started, currentTime: clock, duration, size })}
          </span>
        </div>
        {!failed && (
          <div className="audio-attachment-volume">
            <button
              type="button"
              className="chat-attachment-file-action"
              aria-label={muted ? 'Unmute' : 'Mute'}
              data-tooltip={muted ? 'Unmute' : 'Mute'}
              onClick={() =>
                changeVolume({
                  volume: muted && volume.volume === 0 ? 100 : volume.volume,
                  muted: !muted
                })
              }
            >
              {muted ? <IconVolumeOff size={18} /> : <IconVolume size={18} />}
            </button>
            <input
              ref={wheelRef}
              type="range"
              className="audio-attachment-volume-slider"
              min={0}
              max={100}
              step={1}
              value={muted ? 0 : volume.volume}
              aria-label="Volume"
              style={{ '--level': `${muted ? 0 : volume.volume}%` }}
              onChange={(e) => changeVolume({ volume: Number(e.target.value), muted: false })}
            />
          </div>
        )}
        <button
          type="button"
          className="chat-attachment-file-action"
          aria-label={`Download ${name}`}
          data-tooltip="Download"
          onClick={download}
          disabled={downloading}
        >
          <IconDownload size={18} />
        </button>
      </div>
      <input
        ref={seekRef}
        type="range"
        className="audio-attachment-seek"
        min={0}
        max={canSeek ? duration : 1}
        step={0.1}
        defaultValue={0}
        disabled={!canSeek}
        aria-label="Seek"
        aria-valuetext={seekLabel(clock, duration)}
        onKeyDown={onSeekKey}
        onPointerDown={() => {
          draggingRef.current = true
        }}
        onPointerUp={() => {
          draggingRef.current = false
        }}
        onPointerCancel={() => {
          draggingRef.current = false
        }}
        onInput={(e) => seekTo(Number(e.currentTarget.value))}
      />
    </div>
  )
}
