import { useEffect, useRef } from 'react'

// A slider over a list of stops whose track is a radio wave: left of the thumb two sine
// waves that grow taller, denser, faster and more coloured the higher the stop, right of it
// a flat line. A canvas lies behind a native range input with a transparent track, so
// dragging, the keyboard and screen readers stay the browser's.
//
//   stops         the values, in order; the input runs over their indexes, so they are
//                 evenly spaced and the thumb only rests on a stop
//   value         the current stop
//   defaultValue  the stop marked as the default under the track
//   unit          printed in aria-valuetext after the value
//   onChange(stop)
//
// Off (disabled) and with reduced motion the wave does not move; off it is a flat line.

// Half the thumb's width: the thumb's centre travels from here to the width minus this.
const THUMB_INSET = 7
// The wave runs out over this many pixels before the thumb.
const TAPER_PX = 12
// The wave's speed in radians a second (per second, so a faster monitor does not make a
// faster wave): SPEED_MIN at the lowest stop, SPEED_MIN + SPEED_GAIN (about 8) at the top.
// The lowest is the handoff's; the gain is raised so each stop is plainly faster than the last.
const SPEED_MIN = 0.9
const SPEED_GAIN = 17
// How fast the drawn strength follows a change of the stop, per second.
const FOLLOW = 10

function themeColors(element) {
  const style = getComputedStyle(element)
  return {
    quiet: style.getPropertyValue('--color-text-tertiary').trim() || '#888780',
    strong: style.getPropertyValue('--color-primary').trim() || '#1d9e75'
  }
}

function drawWave(ctx, { width, height, p, target, t, colors, disabled }) {
  const mid = height / 2
  const thumb = THUMB_INSET + target * (width - 2 * THUMB_INSET)
  ctx.clearRect(0, 0, width, height)

  // Right of the thumb (all of it when off): a flat line.
  ctx.globalAlpha = 0.4
  ctx.strokeStyle = colors.quiet
  ctx.lineWidth = 2
  ctx.beginPath()
  ctx.moveTo(disabled ? 0 : thumb, mid)
  ctx.lineTo(width, mid)
  ctx.stroke()
  if (disabled) {
    ctx.globalAlpha = 1
    return
  }

  // From the quiet colour to the theme's accent. An engine that cannot mix keeps the quiet one.
  ctx.strokeStyle = colors.quiet
  ctx.strokeStyle = `color-mix(in srgb, ${colors.strong} ${Math.round(p * 100)}%, ${colors.quiet})`
  const frequency = 0.05 + p * 0.12
  // Low stops get a slow "static" from sines (random numbers flicker).
  const noise = (1 - p) * 2.4
  const reach = mid - 3
  // A faint echo, then the wave itself: [opacity, frequency factor, line width].
  for (const [alpha, factor, lineWidth] of [
    [0.35, 1.3, 1],
    [1, 1, 2]
  ]) {
    ctx.globalAlpha = alpha
    ctx.lineWidth = lineWidth
    ctx.beginPath()
    for (let x = 0; x <= thumb; x += 2) {
      const along = x / width
      const amplitude = Math.min(reach, (0.18 + along * 0.82) * reach * (0.4 + p * 0.6))
      const taper = Math.min(1, (thumb - x) / TAPER_PX)
      const jitter = (Math.sin(x * 0.9 + t * 2.3) + Math.sin(x * 1.7 - t * 1.4)) * 0.5 * noise
      const y = mid + (Math.sin(x * frequency * factor - t) * amplitude + jitter) * taper
      if (x === 0) ctx.moveTo(x, y)
      else ctx.lineTo(x, y)
    }
    ctx.stroke()
  }
  ctx.globalAlpha = 1
}

function BitrateWaveSlider({ id, stops, value, defaultValue, unit, disabled, onChange }) {
  const canvasRef = useRef(null)
  const last = stops.length - 1
  const index = Math.max(0, stops.indexOf(value))
  const target = last > 0 ? index / last : 0
  // What the loop reads, so a new stop or a toggle does not restart it.
  const live = useRef({ target, disabled })
  const redraw = useRef(() => {})

  useEffect(() => {
    const canvas = canvasRef.current
    const ctx = canvas?.getContext('2d')
    if (!ctx) return undefined
    const still = window.matchMedia?.('(prefers-reduced-motion: reduce)')
    let frame = 0
    let before = 0
    let t = 0
    let p = live.current.target
    let colors = themeColors(canvas)
    let colorsAt = 0

    const fit = () => {
      const rect = canvas.getBoundingClientRect()
      const ratio = window.devicePixelRatio || 1
      canvas.width = Math.max(1, Math.round(rect.width * ratio))
      canvas.height = Math.max(1, Math.round(rect.height * ratio))
      ctx.setTransform(ratio, 0, 0, ratio, 0, 0)
    }

    const paint = (now) => {
      frame = 0
      const { target: goal, disabled: off } = live.current
      const moving = !off && !still?.matches
      const dt = before && moving ? Math.min(0.1, (now - before) / 1000) : 0
      before = now
      p = moving ? p + (goal - p) * Math.min(1, dt * FOLLOW) : goal
      t += dt * (SPEED_MIN + p * SPEED_GAIN)
      // The theme can change under an open panel.
      if (now - colorsAt > 500) {
        colors = themeColors(canvas)
        colorsAt = now
      }
      drawWave(ctx, {
        width: canvas.clientWidth,
        height: canvas.clientHeight,
        p,
        target: goal,
        t,
        colors,
        disabled: off
      })
      if (moving) frame = requestAnimationFrame(paint)
      else before = 0
    }
    const schedule = () => {
      if (!frame) frame = requestAnimationFrame(paint)
    }
    redraw.current = schedule

    const observer = new ResizeObserver(() => {
      fit()
      schedule()
    })
    observer.observe(canvas)
    still?.addEventListener?.('change', schedule)
    fit()
    schedule()
    return () => {
      redraw.current = () => {}
      observer.disconnect()
      still?.removeEventListener?.('change', schedule)
      if (frame) cancelAnimationFrame(frame)
    }
  }, [])

  // The loop reads the new state; a stopped one (off, or reduced motion) draws it once.
  useEffect(() => {
    live.current = { target, disabled }
    redraw.current()
  }, [target, disabled])

  return (
    <div className="bitrate-wave">
      <div className="bitrate-wave-track">
        <canvas ref={canvasRef} className="bitrate-wave-canvas" aria-hidden="true" />
        <input
          type="range"
          id={id}
          className="bitrate-wave-input"
          min="0"
          max={last}
          step="1"
          value={index}
          disabled={disabled}
          aria-valuetext={`${value} ${unit}`}
          onChange={(e) => {
            const i = Math.min(last, Math.max(0, Math.round(Number(e.target.value) || 0)))
            onChange(stops[i])
          }}
        />
      </div>
      {/* One mark per stop, under the thumb's resting places. The selected stop's is lit;
          the default's has a dot and the word "Default", lit only when selected. */}
      <div className="bitrate-wave-marks" aria-hidden="true">
        {stops.map((stop, i) => (
          <span
            key={stop}
            className={`bitrate-wave-mark${i === index ? ' is-selected' : ''}${
              stop === defaultValue ? ' is-default' : ''
            }`}
            style={{ left: `${last > 0 ? (i / last) * 100 : 0}%` }}
          >
            <span className="bitrate-wave-notch" />
            <span>{stop}</span>
            {stop === defaultValue && <span className="bitrate-wave-default">Default</span>}
          </span>
        ))}
      </div>
    </div>
  )
}

export default BitrateWaveSlider
