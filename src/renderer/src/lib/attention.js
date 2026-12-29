// The unread count on Pylon's taskbar or dock icon. Main puts it there
// (src/main/attention.js) through the preload bridge, window.api.attention; a build
// without it (web) has none, and every call here is then a no-op. The flashing
// taskbar button goes with the popups' rules instead (osNotifications.js).
import { drawBadge } from './badgeImage.js'
import { isNewerId, isChannelUnread } from './channelCursor.js'

// How many conversations wait for us: unread DMs, and server channels with an unread
// mention. Conversations rather than messages, since the server keeps no message
// counts; other unread channels are left to the sidebar's dots. `lastMentions` maps a
// channel id to the newest message that mentioned us there, as seen this session.
export function waitingCount(channels, readStates, lastMentions) {
  let count = 0
  for (const ch of channels) {
    const acked = readStates[ch.id] ?? null
    if (!isChannelUnread(ch.last_message_id, acked)) continue
    const mention = lastMentions[ch.id]
    if (ch.type === 'dm' || (mention != null && (acked == null || isNewerId(mention, acked)))) {
      count++
    }
  }
  return count
}

let enabled = true
// What Main last reported; null until it has, so another window that loads the
// settings (the video popout) never clears the main window's badge.
let count = null
let sent = null

function sync() {
  const api = (typeof window !== 'undefined' && window.api?.attention) || null
  if (!api || count === null) return
  const next = enabled ? count : 0
  if (next === sent) return
  sent = next
  // Windows takes a picture for its taskbar badge; the others take the number.
  api.setBadge(next, next > 0 && window.api.platform === 'win32' ? drawBadge(next) : null)
}

// The setting (Settings → Notifications), mirrored in from SettingsContext.
export function setBadgeEnabled(value) {
  enabled = value !== false
  sync()
}

export function setWaitingCount(value) {
  count = value
  sync()
}
