import { useLayoutEffect, useRef, useState } from 'react'
import { createPortal } from 'react-dom'
import { motion } from 'motion/react'
import { IconX } from '@tabler/icons-react'
import EmojiPicker from './EmojiPicker'
import { useAnimationCategory } from '../context/SettingsContext'
import { fitMenuAxis } from '../lib/menuPosition'
import { menuPop } from '../lib/motionPresets'
import { useMenuDismiss } from './useMenuDismiss'
import './EmojiPopover.css'

const MARGIN = 8

// The emoji picker hung off a button (`anchor`, its DOMRect), for picking one
// emoji for something other than the message: a poll option's. Fixed in a body
// portal, so a dialog's or a card's clipping never cuts it. Escape and a press
// outside close it; Escape is kept from the dialog underneath, which would
// close too. `onClear`, when given, adds a way to take the emoji off. Tab stays
// inside the picker while it is open.
export default function EmojiPopover({ anchor, onSelect, onClear, onClose }) {
  const anim = useAnimationCategory('overlays')
  const ref = useRef(null)
  const [place, setPlace] = useState(null)
  useMenuDismiss(ref, onClose)

  // Below the button, or above it when there is no room, kept on screen.
  useLayoutEffect(() => {
    const el = ref.current
    if (!el) return
    const { offsetWidth: w, offsetHeight: h } = el
    setPlace({
      left: Math.max(MARGIN, Math.min(anchor.left, window.innerWidth - w - MARGIN)),
      top: fitMenuAxis(anchor.bottom + 4, h, anchor.top - 4, window.innerHeight)
    })
  }, [anchor])

  // Keys stay here: the dialog or card the popover belongs to in React's tree
  // would otherwise act on them too.
  const onKeyDown = (e) => {
    e.stopPropagation()
    if (e.key === 'Escape') {
      e.preventDefault()
      onClose()
      return
    }
    if (e.key !== 'Tab') return
    const focusable = [...ref.current.querySelectorAll('input, button')].filter(
      (el) => el.tabIndex >= 0 && !el.disabled
    )
    const first = focusable[0]
    const last = focusable[focusable.length - 1]
    if (e.shiftKey && document.activeElement === first) {
      e.preventDefault()
      last.focus()
    } else if (!e.shiftKey && document.activeElement === last) {
      e.preventDefault()
      first.focus()
    }
  }

  return createPortal(
    <motion.div
      ref={ref}
      className="emoji-popover"
      role="dialog"
      aria-label="Choose an emoji"
      style={place ?? { left: anchor.left, top: anchor.bottom + 4, visibility: 'hidden' }}
      onKeyDown={onKeyDown}
      {...menuPop(anim)}
    >
      <div className="emoji-popover-panel">
        {onClear && (
          <button type="button" className="emoji-popover-clear" onClick={onClear}>
            <IconX size={14} aria-hidden="true" />
            No emoji
          </button>
        )}
        <EmojiPicker onSelect={onSelect} />
      </div>
    </motion.div>,
    document.body
  )
}
