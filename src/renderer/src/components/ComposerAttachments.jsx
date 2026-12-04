/* eslint-disable react/prop-types -- The renderer does not use runtime PropTypes. */
import { useEffect, useImperativeHandle, useLayoutEffect, useRef, useState } from 'react'
import { AnimatePresence, Reorder, animate, motion, useDragControls } from 'motion/react'
import {
  IconChevronLeft,
  IconChevronRight,
  IconFileText,
  IconLock,
  IconPencil,
  IconPlayerPlayFilled,
  IconWorld,
  IconX
} from '@tabler/icons-react'
import { useAnimationCategory } from '../context/SettingsContext'
import { collapseSection, spring } from '../lib/motionPresets'
import { attachmentUsage, formatBytes, moveAttachment, splitFileName } from '../lib/attachments'
import './ComposerAttachments.css'

// Room kept beside a tile scrolled into view, so the chevron and the edge fade
// do not cover it. The stylesheet's scroll-padding-inline matches it.
const EDGE_ROOM_PX = 32
// A chevron scrolls by the visible width less this much (one tile and its gap),
// so the tile at the far edge stays on screen as the first one after the jump.
const TILE_STEP_PX = 137
const PAGE_SCROLL_S = 0.28
const WHEEL_SCROLL_S = 0.12
const SCROLL_EASE = [0.4, 0, 0.2, 1]

const BADGE_TITLES = {
  private: 'Private: only people in this channel',
  public: 'Public: anyone with the link'
}

// One canvas to measure names with, made on first use.
let measureContext = null

// The name cut in the middle so it fits the element on one line with its
// extension whole (`long-file-na….png`). CSS can only cut at the end, and a
// cut base name beside a separate extension leaves a gap that reads as a space.
function fitName(el, base, ext) {
  const style = getComputedStyle(el)
  measureContext ??= document.createElement('canvas').getContext('2d')
  measureContext.font = `${style.fontStyle} ${style.fontWeight} ${style.fontSize} ${style.fontFamily}`
  // A pixel of slack for rounding between the canvas and the page.
  const width = el.clientWidth - 1
  const fits = (text) => measureContext.measureText(text).width <= width
  if (fits(base + ext)) return base + ext
  const chars = [...base]
  let lo = 0
  let hi = chars.length
  while (lo < hi) {
    const mid = Math.ceil((lo + hi) / 2)
    if (fits(`${chars.slice(0, mid).join('')}…${ext}`)) lo = mid
    else hi = mid - 1
  }
  return `${chars.slice(0, lo).join('')}…${ext}`
}

const chevronFade = (on) =>
  on
    ? {
        initial: { opacity: 0 },
        animate: { opacity: 1 },
        exit: { opacity: 0 },
        transition: { duration: 0.15, ease: 'easeOut' }
      }
    : { initial: false }

// The square's contents: the picture, a video's first frame, or a file glyph
// with the extension.
function TileMedia({ attachment }) {
  if (attachment.kind === 'image') {
    return <img src={attachment.url} alt="" draggable={false} decoding="async" />
  }
  if (attachment.kind === 'video') {
    return (
      <>
        <video src={attachment.url} muted preload="metadata" playsInline draggable={false} />
        <span className="composer-attachment-play" aria-hidden="true">
          <IconPlayerPlayFilled size={20} />
        </span>
      </>
    )
  }
  const ext = splitFileName(attachment.name).ext.slice(1, 5).toUpperCase()
  return (
    <span className="composer-attachment-file" aria-hidden="true">
      <IconFileText size={46} stroke={1.5} />
      {ext && <span className="composer-attachment-ext">{ext}</span>}
    </span>
  )
}

function Tile({ ref, attachment, list, anim, onOpen, onRemove, onKeyDown, onKeyboardFocus }) {
  const controls = useDragControls()
  const [dragging, setDragging] = useState(false)
  // The click that ends a drag lands on the tile, and must not open it.
  const draggedRef = useRef(false)
  const nameRef = useRef(null)
  const description = attachment.description.trim()
  const visibility = attachment.public ? 'public' : 'private'

  // The name is written here rather than rendered: the element has no React
  // children, so React leaves its text alone. Measured again once the web
  // font has loaded, since the fallback font is wider or narrower.
  useLayoutEffect(() => {
    const el = nameRef.current
    const { base, ext } = splitFileName(attachment.name)
    let current = true
    const fit = () => {
      if (current) el.textContent = fitName(el, base, ext)
    }
    fit()
    document.fonts?.ready.then(fit)
    return () => {
      current = false
    }
  }, [attachment.name])

  const startDrag = (e) => {
    if (e.button !== 0 || e.target.closest('button')) return
    controls.start(e)
  }
  const open = () => {
    if (!draggedRef.current) onOpen(attachment.id)
  }

  return (
    <Reorder.Item
      as="div"
      ref={ref}
      value={attachment}
      data-attachment-id={attachment.id}
      className={`composer-attachment ${visibility}${dragging ? ' dragging' : ''}`}
      role="group"
      tabIndex={0}
      aria-label={`${attachment.name}, ${visibility}`}
      title={[attachment.name, formatBytes(attachment.file.size), description]
        .filter(Boolean)
        .join('\n')}
      dragListener={false}
      dragControls={controls}
      onPointerDown={startDrag}
      onDragStart={() => {
        draggedRef.current = true
        setDragging(true)
      }}
      onDragEnd={() => {
        setDragging(false)
        // Cleared once the click that ends the drag, if any, has gone by.
        setTimeout(() => (draggedRef.current = false))
      }}
      onClick={open}
      onKeyDown={(e) => onKeyDown(e, attachment.id)}
      // The page scrolls a focused tile into view only once it is wholly out
      // of sight, which can leave it under an edge fade. A press of the mouse
      // is left alone so a drag does not start on a moving strip.
      onFocus={(e) => {
        if (e.target.matches(':focus-visible')) onKeyboardFocus(attachment.id)
      }}
      // Only changes to the list move the tiles. The composer growing as text
      // is typed shifts them too, and that must not replay as a slide.
      layoutDependency={list}
      transition={anim ? spring : { duration: 0 }}
      whileDrag={anim ? { scale: 1.06 } : undefined}
      {...(anim
        ? {
            initial: { opacity: 0, scale: 0.6 },
            animate: { opacity: 1, scale: 1 },
            exit: {
              opacity: 0,
              scale: 0.6,
              pointerEvents: 'none',
              transition: { duration: 0.15, ease: 'easeIn' }
            }
          }
        : { initial: false })}
    >
      <div className="composer-attachment-thumb">
        <div className="composer-attachment-media">
          <TileMedia attachment={attachment} />
        </div>
        <span className="composer-attachment-badge" title={BADGE_TITLES[visibility]}>
          {attachment.public ? (
            <IconWorld size={19} stroke={2} />
          ) : (
            <IconLock size={19} stroke={2} />
          )}
        </span>
        <div className="composer-attachment-actions">
          <button
            type="button"
            className="composer-attachment-action composer-attachment-edit"
            title="Modify"
            aria-label="Modify"
            onClick={(e) => {
              e.stopPropagation()
              open()
            }}
          >
            <IconPencil size={20} stroke={2} />
          </button>
          <button
            type="button"
            className="composer-attachment-action composer-attachment-remove"
            title="Remove"
            aria-label="Remove"
            onClick={(e) => {
              e.stopPropagation()
              if (!draggedRef.current) onRemove(attachment.id)
            }}
          >
            <IconX size={20} stroke={2} />
          </button>
        </div>
      </div>
      <div className="composer-attachment-name" ref={nameRef} aria-hidden="true" />
    </Reorder.Item>
  )
}

function Strip({ ref, attachments, anim, onEdit, onRemove, onReorder, onFocusEditor }) {
  const scrollerRef = useRef(null)
  const listRef = useRef(null)
  const tilesRef = useRef(new Map())
  const scrollAnimRef = useRef(null)
  // Where a running scroll animation ends, so chevron clicks and wheel notches
  // in quick succession add up instead of restarting from mid-flight.
  const scrollTargetRef = useRef(null)
  // A tile to focus once the list has re-rendered (after a move or a removal).
  const focusAfterRef = useRef(null)
  const shownIdsRef = useRef([])
  const [edges, setEdges] = useState({ start: false, end: false })

  const usage = attachmentUsage(attachments)
  const full = usage.count >= usage.maxCount || usage.bytes >= usage.maxBytes

  const measureEdges = () => {
    const el = scrollerRef.current
    if (!el) return
    const start = el.scrollLeft > 1
    const end = el.scrollLeft + el.clientWidth < el.scrollWidth - 1
    setEdges((prev) => (prev.start === start && prev.end === end ? prev : { start, end }))
  }

  const scrollToX = (x, duration) => {
    const el = scrollerRef.current
    if (!el) return
    const to = Math.max(0, Math.min(el.scrollWidth - el.clientWidth, x))
    scrollAnimRef.current?.stop()
    scrollAnimRef.current = null
    if (!anim || !duration) {
      scrollTargetRef.current = null
      el.scrollLeft = to
      return
    }
    scrollTargetRef.current = to
    scrollAnimRef.current = animate(el.scrollLeft, to, {
      duration,
      ease: SCROLL_EASE,
      onUpdate: (v) => {
        el.scrollLeft = v
      },
      onComplete: () => {
        scrollTargetRef.current = null
      }
    })
  }

  const page = (dir) => {
    const el = scrollerRef.current
    const from = scrollTargetRef.current ?? el.scrollLeft
    scrollToX(from + dir * Math.max(el.clientWidth - TILE_STEP_PX, TILE_STEP_PX), PAGE_SCROLL_S)
  }

  // Scroll just far enough to show the whole tile clear of the edge fades.
  // Offsets rather than rects, so a tile mid pop-in or mid-slide is placed
  // where it is going to be.
  const reveal = (id) => {
    const el = scrollerRef.current
    const tile = tilesRef.current.get(id)
    if (!el || !tile || !listRef.current) return
    const left = listRef.current.offsetLeft + tile.offsetLeft
    const right = left + tile.offsetWidth
    const view = scrollTargetRef.current ?? el.scrollLeft
    if (left - EDGE_ROOM_PX < view) scrollToX(left - EDGE_ROOM_PX, PAGE_SCROLL_S)
    else if (right + EDGE_ROOM_PX > view + el.clientWidth) {
      scrollToX(right + EDGE_ROOM_PX - el.clientWidth, PAGE_SCROLL_S)
    }
  }

  const focusTile = (id) => {
    const tile = tilesRef.current.get(id)
    if (!tile) return false
    tile.focus({ preventScroll: true })
    reveal(id)
    return true
  }

  useImperativeHandle(ref, () => ({
    // The tile's pencil, where focus goes back to when its dialog closes.
    focusEdit(id) {
      const button = tilesRef.current.get(id)?.querySelector('.composer-attachment-edit')
      if (!button) return false
      button.focus({ preventScroll: true })
      reveal(id)
      return true
    }
  }))

  // New tiles scroll into view. A moved or surviving tile that was asked to
  // keep the focus gets it back: a reordered element can lose it when React
  // moves its node.
  useLayoutEffect(() => {
    const shown = new Set(shownIdsRef.current)
    shownIdsRef.current = attachments.map((a) => a.id)
    const added = attachments.filter((a) => !shown.has(a.id))
    const focusId = focusAfterRef.current
    focusAfterRef.current = null
    if (focusId != null && focusTile(focusId)) return
    if (added.length) reveal(added[added.length - 1].id)
    // Only a change of the list scrolls. The helpers are this render's, so
    // they see the current animation setting.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [attachments])

  // The arrows follow the scroll position, the strip's width and the tiles.
  useLayoutEffect(() => {
    const observer = new ResizeObserver(() => measureEdges())
    observer.observe(scrollerRef.current)
    observer.observe(listRef.current)
    return () => observer.disconnect()
  }, [])

  // A vertical wheel scrolls the strip sideways. React's wheel listener is
  // passive, so this one is added by hand to be able to keep the page still.
  useEffect(() => {
    const el = scrollerRef.current
    const onWheel = (e) => {
      if (e.ctrlKey) return
      if (Math.abs(e.deltaY) <= Math.abs(e.deltaX)) {
        // A sideways trackpad scroll is native, and wins over an animation.
        if (e.deltaX) {
          scrollAnimRef.current?.stop()
          scrollTargetRef.current = null
        }
        return
      }
      if (el.scrollWidth <= el.clientWidth) return
      e.preventDefault()
      const unit = e.deltaMode === 1 ? 16 : e.deltaMode === 2 ? el.clientWidth : 1
      scrollToX((scrollTargetRef.current ?? el.scrollLeft) + e.deltaY * unit, WHEEL_SCROLL_S)
    }
    el.addEventListener('wheel', onWheel, { passive: false })
    return () => el.removeEventListener('wheel', onWheel)
    // scrollToX reads anim, which this listener must follow.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [anim])

  useEffect(() => () => scrollAnimRef.current?.stop(), [])

  const handleKeyDown = (e, id) => {
    // Keys pressed on the tile's own buttons keep their usual meaning.
    if (e.target !== e.currentTarget) return
    const index = attachments.findIndex((a) => a.id === id)
    if (e.key === 'Enter' || e.key === ' ') {
      e.preventDefault()
      onEdit(id)
    } else if (e.key === 'Delete' || e.key === 'Backspace') {
      e.preventDefault()
      remove(id)
    } else if (e.altKey && (e.key === 'ArrowLeft' || e.key === 'ArrowRight')) {
      e.preventDefault()
      const next = moveAttachment(attachments, id, index + (e.key === 'ArrowLeft' ? -1 : 1))
      if (next === attachments) return
      focusAfterRef.current = id
      onReorder(next)
    }
  }

  // Focus moves to the tile that takes the removed one's place, else the one
  // before it, else the message box, so it is never dropped on the page.
  const remove = (id) => {
    const index = attachments.findIndex((a) => a.id === id)
    const neighbour = attachments[index + 1] ?? attachments[index - 1]
    if (neighbour) focusAfterRef.current = neighbour.id
    else onFocusEditor?.()
    onRemove(id)
  }

  return (
    <motion.div
      className={`composer-attachments${anim ? ' animated' : ''}`}
      {...collapseSection(anim)}
    >
      <div className="composer-attachments-inner">
        <div className={`composer-attachments-usage${full ? ' full' : ''}`}>
          {usage.count}/{usage.maxCount} files · {formatBytes(usage.bytes)} of{' '}
          {formatBytes(usage.maxBytes)}
        </div>
        <div className="composer-attachments-viewport">
          <motion.div
            ref={scrollerRef}
            layoutScroll
            className={`composer-attachments-scroller${edges.start ? ' fade-start' : ''}${edges.end ? ' fade-end' : ''}`}
            onScroll={measureEdges}
          >
            <Reorder.Group
              as="div"
              ref={listRef}
              axis="x"
              values={attachments}
              onReorder={onReorder}
              className="composer-attachments-list"
            >
              <AnimatePresence mode="popLayout" initial={false}>
                {attachments.map((a) => (
                  <Tile
                    key={a.id}
                    ref={(el) => {
                      if (el) tilesRef.current.set(a.id, el)
                      else tilesRef.current.delete(a.id)
                    }}
                    attachment={a}
                    list={attachments}
                    anim={anim}
                    onOpen={onEdit}
                    onRemove={remove}
                    onKeyDown={handleKeyDown}
                    onKeyboardFocus={reveal}
                  />
                ))}
              </AnimatePresence>
            </Reorder.Group>
          </motion.div>
          <AnimatePresence>
            {edges.start && (
              <motion.button
                key="start"
                type="button"
                className="composer-attachments-chevron start"
                aria-label="Scroll attachments left"
                tabIndex={-1}
                // Keeps the focus where it was, in the message box usually.
                onMouseDown={(e) => e.preventDefault()}
                onClick={() => page(-1)}
                {...chevronFade(anim)}
              >
                <IconChevronLeft size={16} stroke={2} />
              </motion.button>
            )}
          </AnimatePresence>
          <AnimatePresence>
            {edges.end && (
              <motion.button
                key="end"
                type="button"
                className="composer-attachments-chevron end"
                aria-label="Scroll attachments right"
                tabIndex={-1}
                onMouseDown={(e) => e.preventDefault()}
                onClick={() => page(1)}
                {...chevronFade(anim)}
              >
                <IconChevronRight size={16} stroke={2} />
              </motion.button>
            )}
          </AnimatePresence>
        </div>
      </div>
    </motion.div>
  )
}

// The pending attachments inside the message box: a strip of thumbnails that
// scrolls sideways, reorders by dragging, and opens each file's options.
// `attachments` are the composer's pending entries. `ref` gets focusEdit(id).
export default function ComposerAttachments({ ref, attachments, ...handlers }) {
  const anim = useAnimationCategory('overlays')
  return (
    // initial={false}: a composer that opens with files already pending shows
    // them at once.
    <AnimatePresence initial={false}>
      {attachments.length > 0 && (
        <Strip key="strip" ref={ref} attachments={attachments} anim={anim} {...handlers} />
      )}
    </AnimatePresence>
  )
}
