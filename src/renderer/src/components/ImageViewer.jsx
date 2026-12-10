import { useState, useEffect, useRef, useCallback } from 'react'
import { motion } from 'motion/react'
import {
  IconX,
  IconDownload,
  IconZoomReset,
  IconChevronLeft,
  IconChevronRight,
  IconPhotoOff
} from '@tabler/icons-react'
import { useAnimationCategory } from '../context/SettingsContext'
import { lightboxScrim, lightboxImage } from '../lib/motionPresets'
import { galleryStep, shouldPreload } from '../lib/gallery'
import { formatShortDateTime } from '../lib/timeFormat'
import './ImageViewer.css'

const MIN_SCALE = 1
const MAX_SCALE = 8
const ZOOM_STEP = 0.0015
// A backdrop press that moves farther than this is a pan, not a click.
const CLICK_SLOP_PX = 5
// A fast load shows no loader at all.
const LOADER_DELAY_MS = 150
// How far a new image slides in from the side it comes from.
const STEP_SLIDE_PX = 24
const STEP_KEYS = { ArrowLeft: -1, ArrowRight: 1, Home: 'first', End: 'last' }

const focusables = (root) => [...root.querySelectorAll('button:not(:disabled)')]

// A lightbox for one image (`src`, `name`), or for a set (`items` from
// lib/gallery, opened at `startKey`) that steps with arrows and keys. The set
// is live: when the shown item leaves it, the image stays and the next step
// counts from where it was.
// eslint-disable-next-line react/prop-types -- The renderer does not use runtime PropTypes.
function ImageViewer({ src, name, items, startKey, onClose }) {
  const list = items ?? null
  const [currentKey, setCurrentKey] = useState(startKey ?? null)
  const listIndex = list ? list.findIndex((it) => it.key === currentKey) : -1
  // The shown item, kept while it is missing from a changed list.
  const [held, setHeld] = useState(() => (listIndex >= 0 ? list[listIndex] : null))
  const [lastIndex, setLastIndex] = useState(Math.max(0, listIndex))
  if (listIndex >= 0 && (list[listIndex] !== held || listIndex !== lastIndex)) {
    setHeld(list[listIndex])
    setLastIndex(listIndex)
  }
  const item = listIndex >= 0 ? list[listIndex] : held
  const gallery = !!list && list.length > 1
  const shownSrc = item?.url ?? src
  const shownName = item?.name ?? name

  const [scale, setScale] = useState(1)
  const [offset, setOffset] = useState({ x: 0, y: 0 })
  const [downloading, setDownloading] = useState(false)
  // Which way the last step went (-1 older, 1 newer), for the slide; 0 on open.
  const [stepDir, setStepDir] = useState(0)
  // The shown image's load: 'loading' | 'loaded' | 'error', and whether the
  // loader has waited long enough to show.
  const [load, setLoad] = useState({ src: shownSrc, state: 'loading', slow: false })
  if (load.src !== shownSrc) setLoad({ src: shownSrc, state: 'loading', slow: false })
  const draggingRef = useRef(null)
  const pressRef = useRef(null)
  const imageRef = useRef(null)
  const overlayRef = useRef(null)

  const reset = useCallback(() => {
    setScale(1)
    setOffset({ x: 0, y: 0 })
  }, [])

  const prevKey = gallery ? galleryStep(list, currentKey, lastIndex, -1) : null
  const nextKey = gallery ? galleryStep(list, currentKey, lastIndex, 1) : null

  const step = useCallback(
    (move) => {
      if (!gallery) return
      const key = galleryStep(list, currentKey, lastIndex, move)
      if (key == null) return
      const to = list.findIndex((it) => it.key === key)
      setStepDir(to < lastIndex || (to === lastIndex && move === -1) ? -1 : 1)
      setCurrentKey(key)
      reset()
    },
    [gallery, list, currentKey, lastIndex, reset]
  )

  useEffect(() => {
    const onKey = (e) => {
      if (e.key === 'Escape') onClose?.()
    }
    document.addEventListener('keydown', onKey)
    return () => document.removeEventListener('keydown', onKey)
  }, [onClose])

  // The latest step, for the one key listener below; null with nothing to step.
  const stepRef = useRef(null)
  useEffect(() => {
    stepRef.current = gallery ? step : null
  })

  // One listener for as long as the viewer is open, ahead of anything behind
  // it: the stepping keys, and Tab kept inside the dialog, also after the
  // focused control disabled itself and focus fell back to the page.
  useEffect(() => {
    const onKey = (e) => {
      // Ctrl / Meta / Alt + Tab are the app's tab shortcuts, not focus moves.
      if (e.key === 'Tab' && !e.ctrlKey && !e.metaKey && !e.altKey) {
        e.preventDefault()
        e.stopPropagation()
        const overlay = overlayRef.current
        if (!overlay) return
        const stops = focusables(overlay)
        if (!stops.length) return overlay.focus({ preventScroll: true })
        const at = stops.indexOf(document.activeElement)
        const next = e.shiftKey ? (at <= 0 ? stops.length - 1 : at - 1) : (at + 1) % stops.length
        stops[next].focus()
        return
      }
      const move = STEP_KEYS[e.key]
      if (move == null || !stepRef.current || e.ctrlKey || e.metaKey || e.altKey) return
      e.preventDefault()
      e.stopPropagation()
      stepRef.current(move)
    }
    window.addEventListener('keydown', onKey, true)
    return () => window.removeEventListener('keydown', onKey, true)
  }, [])

  // A dialog: focus moves in on open and goes back to where it was on close.
  useEffect(() => {
    const opener = document.activeElement
    overlayRef.current?.focus({ preventScroll: true })
    return () => {
      if (opener?.isConnected) opener.focus({ preventScroll: true })
    }
  }, [])

  // The loader appears only for a load that takes a while.
  useEffect(() => {
    if (load.state !== 'loading' || load.slow) return
    const t = setTimeout(
      () => setLoad((l) => (l.src === shownSrc ? { ...l, slow: true } : l)),
      LOADER_DELAY_MS
    )
    return () => clearTimeout(t)
  }, [load.state, load.slow, shownSrc])

  // The neighbours are fetched ahead so a step shows at once.
  useEffect(() => {
    if (!gallery) return
    for (const key of [prevKey, nextKey]) {
      const it = key != null ? list.find((x) => x.key === key) : null
      if (it && shouldPreload(it.size)) new Image().src = it.url
    }
  }, [gallery, list, prevKey, nextKey])

  // Zoom toward the cursor on wheel scroll
  const handleWheel = (e) => {
    e.preventDefault()
    const rect = imageRef.current?.getBoundingClientRect()
    if (!rect) return
    const next = Math.min(MAX_SCALE, Math.max(MIN_SCALE, scale - e.deltaY * ZOOM_STEP * scale))
    if (next === scale) return

    if (next === MIN_SCALE) {
      reset()
      return
    }

    // Keep the point under the cursor stationary as we scale
    const cx = e.clientX - (rect.left + rect.width / 2)
    const cy = e.clientY - (rect.top + rect.height / 2)
    const ratio = next / scale
    setOffset((prev) => ({
      x: prev.x - cx * (ratio - 1),
      y: prev.y - cy * (ratio - 1)
    }))
    setScale(next)
  }

  const handlePointerDown = (e) => {
    // Remember where the press started so a click on the backdrop (outside the
    // image) can close the viewer, but a pan that ends there, or a press that
    // began on the image, doesn't.
    pressRef.current = {
      onBackdrop: e.target === e.currentTarget,
      x: e.clientX,
      y: e.clientY
    }
    if (scale <= 1) return
    e.preventDefault()
    draggingRef.current = { startX: e.clientX, startY: e.clientY, origin: offset }
    e.currentTarget.setPointerCapture(e.pointerId)
  }

  const handlePointerMove = (e) => {
    const drag = draggingRef.current
    if (!drag) return
    setOffset({
      x: drag.origin.x + (e.clientX - drag.startX),
      y: drag.origin.y + (e.clientY - drag.startY)
    })
  }

  const handlePointerUp = () => {
    draggingRef.current = null
  }

  // The stage fills the overlay, so it has to handle backdrop clicks itself.
  const handleStageClick = (e) => {
    e.stopPropagation()
    const press = pressRef.current
    pressRef.current = null
    if (!press?.onBackdrop || e.target !== e.currentTarget) return
    const moved = Math.hypot(e.clientX - press.x, e.clientY - press.y)
    if (moved <= CLICK_SLOP_PX) onClose?.()
  }

  const handleDownload = async () => {
    setDownloading(true)
    try {
      await window.electron.ipcRenderer.invoke('download-file', {
        url: shownSrc,
        filename: shownName
      })
    } finally {
      setDownloading(false)
    }
  }

  const overlayAnim = useAnimationCategory('overlays')
  const isSvg = /^data:image\/svg\+xml/.test(shownSrc ?? '') || /\.svg$/i.test(shownName ?? '')
  const meta = item
    ? [item.author, item.ts != null ? formatShortDateTime(item.ts) : null].filter(Boolean)
    : []
  const stopClick = (e) => e.stopPropagation()
  const arrowClick = (move) => (e) => {
    e.stopPropagation()
    step(move)
  }

  return (
    // Callers render this inside <AnimatePresence> so the exit animations play.
    <motion.div
      ref={overlayRef}
      className="image-viewer-overlay"
      data-gallery={gallery || undefined}
      data-banded={item ? true : undefined}
      role="dialog"
      aria-modal="true"
      aria-label={shownName || 'Image'}
      tabIndex={-1}
      onClick={onClose}
      {...lightboxScrim(overlayAnim)}
    >
      <div className="image-viewer-caption" onClick={stopClick}>
        <span className="image-viewer-caption-name">{shownName}</span>
        {meta.length > 0 && <span className="image-viewer-caption-meta">{meta.join(' · ')}</span>}
      </div>

      <div className="image-viewer-controls" onClick={stopClick}>
        <button
          type="button"
          className="image-viewer-btn"
          aria-label="Download"
          onClick={handleDownload}
          disabled={downloading}
        >
          <IconDownload size={18} />
        </button>
        <button
          type="button"
          className="image-viewer-btn"
          data-tooltip="Reset zoom"
          aria-label="Reset zoom"
          onClick={reset}
          disabled={scale === 1 && offset.x === 0 && offset.y === 0}
        >
          <IconZoomReset size={18} />
        </button>
        <button type="button" className="image-viewer-btn" aria-label="Close" onClick={onClose}>
          <IconX size={18} />
        </button>
      </div>

      <motion.div
        className="image-viewer-stage"
        {...lightboxImage(overlayAnim)}
        onClick={handleStageClick}
        onWheel={handleWheel}
        onPointerDown={handlePointerDown}
        onPointerMove={handlePointerMove}
        onPointerUp={handlePointerUp}
        onPointerCancel={handlePointerUp}
        style={{ cursor: scale > 1 ? (draggingRef.current ? 'grabbing' : 'grab') : 'default' }}
      >
        {/* Keyed by image: the old one goes at once, so held-down keys never queue. */}
        <motion.div
          key={shownSrc}
          className="image-viewer-frame"
          initial={overlayAnim && stepDir ? { opacity: 0, x: stepDir * STEP_SLIDE_PX } : false}
          animate={{ opacity: 1, x: 0 }}
          transition={{ duration: 0.14, ease: 'easeOut' }}
        >
          <img
            ref={imageRef}
            src={shownSrc}
            alt={shownName}
            draggable={false}
            decoding="async"
            data-state={load.state}
            className={`image-viewer-img${isSvg ? ' vector' : ''}`}
            style={{
              transform: `translate(${offset.x}px, ${offset.y}px) scale(${scale})`
            }}
            onLoad={() => setLoad({ src: shownSrc, state: 'loaded', slow: false })}
            onError={() => setLoad({ src: shownSrc, state: 'error', slow: false })}
          />
        </motion.div>
      </motion.div>

      {load.state === 'loading' && load.slow && (
        <span className="image-viewer-status chat-typing-dots" role="status" aria-label="Loading">
          <span />
          <span />
          <span />
        </span>
      )}
      {load.state === 'error' && (
        <div className="image-viewer-status image-viewer-error" role="alert">
          <IconPhotoOff size={48} stroke={1.5} />
          <span>Couldn&apos;t load this image</span>
        </div>
      )}

      {gallery && (
        <>
          <button
            type="button"
            className="image-viewer-btn image-viewer-arrow image-viewer-prev"
            aria-label="Previous image"
            data-tooltip="Previous image"
            aria-disabled={prevKey == null || undefined}
            onClick={arrowClick(-1)}
          >
            <IconChevronLeft size={22} />
          </button>
          <button
            type="button"
            className="image-viewer-btn image-viewer-arrow image-viewer-next"
            aria-label="Next image"
            data-tooltip="Next image"
            aria-disabled={nextKey == null || undefined}
            onClick={arrowClick(1)}
          >
            <IconChevronRight size={22} />
          </button>
          {listIndex >= 0 && (
            <div className="image-viewer-counter" aria-live="polite" onClick={stopClick}>
              {listIndex + 1} / {list.length}
            </div>
          )}
        </>
      )}
    </motion.div>
  )
}

export default ImageViewer
