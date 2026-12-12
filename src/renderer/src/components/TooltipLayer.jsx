import { useEffect, useLayoutEffect, useRef, useState } from 'react'
import { createPortal } from 'react-dom'
import { AnimatePresence, motion } from 'motion/react'
import { useAnimationCategory } from '../context/SettingsContext'
import { tooltipPop } from '../lib/motionPresets'
import './Tooltip.css'

// One tooltip for the whole window, mounted once in App. Anything with a
// `data-tooltip` attribute gets one — the same drop-in shape the `title`
// attribute had, minus the OS styling and its ~1s of nothing.
//
// ponytail: disabled buttons are the one gap. Chromium fires no pointer events
// over them, so a disabled control's tooltip has to stay a native `title`
// (the three "why is this off" messages on the activity buttons still do), or
// the control is marked aria-disabled instead and ignores its own clicks.
//
// `data-tooltip-side="right"` puts the bubble beside the anchor instead, for a
// menu item whose neighbours above and below it would otherwise be covered.

// How long the pointer must rest before the first tooltip of a hover run. Once
// one is up, moving to a neighbouring control swaps it instantly — the way a
// native toolbar behaves, and the reason a slow initial delay isn't annoying.
const DELAY_MS = 450
// Between the anchor and the bubble, and between the bubble and the window edge.
const GAP = 8
const MARGIN = 8
// Keeps the arrow off the bubble's rounded ends.
const ARROW_INSET = 14

function TooltipLayer() {
  const anim = useAnimationCategory('overlays')
  // What to show: the text and the anchor's box at the moment we decided to.
  const [tip, setTip] = useState(null)
  // Where to put it, once the bubble has been measured (null = measuring pass).
  const [placed, setPlaced] = useState(null)
  const bubbleRef = useRef(null)
  const timerRef = useRef(0)
  const anchorRef = useRef(null)
  // Whether a tooltip is currently up, which is what makes the next one instant.
  const shownRef = useRef(false)

  useEffect(() => {
    const cancel = () => {
      clearTimeout(timerRef.current)
      timerRef.current = 0
    }

    const hide = () => {
      cancel()
      anchorRef.current = null
      shownRef.current = false
      setTip(null)
      setPlaced(null)
    }

    const show = (el) => {
      // The element can be gone by the time the delay elapses (a row that
      // re-rendered, a menu that closed).
      if (!el.isConnected || !el.dataset.tooltip) return hide()
      setPlaced(null)
      setTip({
        text: el.dataset.tooltip,
        anchor: el.getBoundingClientRect(),
        side: el.dataset.tooltipSide === 'right' ? 'right' : null
      })
      shownRef.current = true
    }

    // pointerover bubbles, so one listener covers entering, leaving and moving
    // between controls: every move reports the element now under the pointer.
    const onOver = (e) => {
      const el = e.target.closest?.('[data-tooltip]')
      if (el === anchorRef.current) return
      if (!el) return hide()
      cancel()
      anchorRef.current = el
      if (shownRef.current) show(el)
      else timerRef.current = setTimeout(() => show(el), DELAY_MS)
    }

    // Anything that moves the anchor or takes the user elsewhere drops it: a
    // bubble pointing at where a control used to be is worse than none.
    document.addEventListener('pointerover', onOver)
    document.addEventListener('pointerdown', hide, true)
    document.addEventListener('keydown', hide, true)
    document.addEventListener('scroll', hide, true)
    window.addEventListener('blur', hide)
    return () => {
      cancel()
      document.removeEventListener('pointerover', onOver)
      document.removeEventListener('pointerdown', hide, true)
      document.removeEventListener('keydown', hide, true)
      document.removeEventListener('scroll', hide, true)
      window.removeEventListener('blur', hide)
    }
  }, [])

  // Measure, then place: above the anchor, flipped below when there is no room
  // up there, and pulled back from the window edges either way. Runs before
  // paint, so the unplaced (hidden) pass is never visible.
  useLayoutEffect(() => {
    const el = bubbleRef.current
    if (!tip || !el) return
    const { offsetWidth: w, offsetHeight: h } = el
    const a = tip.anchor
    // Beside the anchor when asked and there is room, the arrow at the
    // anchor's middle; else the usual above or below.
    if (tip.side === 'right' && a.right + GAP + w <= window.innerWidth - MARGIN) {
      const middle = a.top + a.height / 2
      const top = Math.min(Math.max(MARGIN, middle - h / 2), window.innerHeight - h - MARGIN)
      setPlaced({
        left: a.right + GAP,
        top,
        side: 'right',
        arrow: Math.min(Math.max(ARROW_INSET, middle - top), h - ARROW_INSET)
      })
      return
    }
    const above = a.top - GAP - h >= MARGIN
    const centre = a.left + a.width / 2
    const left = Math.min(Math.max(MARGIN, centre - w / 2), window.innerWidth - w - MARGIN)
    setPlaced({
      left,
      top: above ? a.top - GAP - h : a.bottom + GAP,
      side: above ? 'top' : 'bottom',
      arrow: Math.min(Math.max(ARROW_INSET, centre - left), w - ARROW_INSET)
    })
  }, [tip])

  return createPortal(
    <AnimatePresence>
      {tip && (
        // Keyed by text so swapping between neighbouring controls replays the
        // pop rather than sliding one bubble across.
        <motion.div
          key={tip.text}
          ref={bubbleRef}
          role="tooltip"
          className={`tooltip-bubble${placed ? ` ${placed.side}` : ''}`}
          style={
            placed
              ? { left: placed.left, top: placed.top, '--arrow': `${placed.arrow}px` }
              : { left: 0, top: 0, visibility: 'hidden' }
          }
          {...tooltipPop(anim)}
        >
          {tip.text}
        </motion.div>
      )}
    </AnimatePresence>,
    document.body
  )
}

export default TooltipLayer
