import { motion } from 'motion/react'
import { useAnimationCategory } from '../context/SettingsContext'
import { overlayPop } from '../lib/motionPresets'
import { useNow } from '../lib/useNow'
import { IconAlertTriangle, IconPhone, IconPhoneOff } from '@tabler/icons-react'
import './IncomingCallOverlay.css'

// DM calls ringing us, one card per call with Answer and Decline. Closing it
// (Escape, the scrim) declines nothing; Main shows it again when a ring changes.
// A call's `leaving` names the channel or call that answering would leave.
function IncomingCallOverlay({ calls, onAnswer, onDecline, onClose }) {
  const overlayAnim = useAnimationCategory('overlays')
  const now = useNow(1000)

  return (
    <div className="ic-overlay" onClick={onClose}>
      <motion.div
        className="ic-modal"
        onClick={(e) => e.stopPropagation()}
        {...overlayPop(overlayAnim)}
      >
        {calls.map((call) => (
          <div key={call.channelId} className="ic-card">
            <span className="ic-avatar">
              {call.callerAvatar ? (
                <img src={call.callerAvatar} alt="" />
              ) : (
                (call.callerName?.[0] ?? '?').toUpperCase()
              )}
            </span>
            <div className="ic-info">
              <span className="ic-caller">{call.callerName}</span>
              <span className="ic-meta">
                {call.groupName ? `Calling ${call.groupName}` : 'Incoming call'} ·{' '}
                {Math.max(0, Math.ceil((call.deadline - now) / 1000))}s
              </span>
              {call.leaving && (
                <span className="ic-leaving">
                  <IconAlertTriangle size={14} stroke={2} aria-hidden="true" />
                  <span>Answering will disconnect you from {call.leaving}</span>
                </span>
              )}
            </div>
            <div className="ic-actions">
              <button
                type="button"
                className="ic-btn decline"
                aria-label="Decline"
                onClick={() => onDecline(call.channelId)}
              >
                <IconPhoneOff size={18} />
              </button>
              <button
                type="button"
                className="ic-btn answer"
                aria-label="Answer"
                onClick={() => onAnswer(call.channelId)}
              >
                <IconPhone size={18} />
              </button>
            </div>
          </div>
        ))}
      </motion.div>
    </div>
  )
}

export default IncomingCallOverlay
