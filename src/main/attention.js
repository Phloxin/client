// What Pylon shows on the desktop while it waits for the user: the unread count on
// the taskbar or dock icon, and a flashing taskbar button. The renderer decides the
// count and what is worth a flash (renderer/src/lib/attention.js, osNotifications.js).
// Kept free of Electron so it can be tested under node; index.js hands in the app,
// the window and how to make an image.

const COUNT_MAX = 9999
const KEY_MAX = 100
// The renderer's badge picture is a 32 px PNG, well under this.
const IMAGE_MAX = 20_000
const IMAGE_PREFIX = 'data:image/png;base64,'

const isImage = (value) =>
  typeof value === 'string' && value.startsWith(IMAGE_PREFIX) && value.length <= IMAGE_MAX

// `setBadgeCount(count)`: app.setBadgeCount. `imageFrom(dataUrl)`: a NativeImage.
// `getWindow()`: the main window, or null. `anyWindowFocused()`: whether any Pylon
// window has OS focus. `setTrayUnread(count)`: tray.js. `testMode`: keep the state
// for testState() and leave the desktop alone.
export function createAttention({
  platform,
  getWindow,
  anyWindowFocused,
  setBadgeCount,
  imageFrom,
  setTrayUnread,
  testMode = false
}) {
  // The keys (as osNotifications.js names its popups) the window flashes for.
  const flashing = new Set()
  let shownCount = 0
  let assumeUnfocused = false

  function setFlash(on) {
    if (testMode) return
    const win = getWindow()
    if (win && !win.isDestroyed()) win.flashFrame(on)
  }

  // `image`: the count as a PNG data URL. Windows alone needs it: its taskbar takes a
  // picture, where the others draw the number themselves.
  function setBadge(count, image) {
    if (!Number.isInteger(count) || count < 0) return
    shownCount = Math.min(count, COUNT_MAX)
    if (testMode) return
    if (platform !== 'win32') {
      setBadgeCount(shownCount)
      return
    }
    setTrayUnread(shownCount)
    const win = getWindow()
    if (!win || win.isDestroyed()) return
    const overlay = shownCount > 0 && isImage(image) ? imageFrom(image) : null
    win.setOverlayIcon(overlay, overlay ? `${shownCount} unread` : '')
  }

  // Flashes the taskbar button until a Pylon window gains the focus or every key it
  // flashes for is settled. Windows 11 keeps a button that flashed lit until the window
  // is focused, settled or not; on Wayland Electron's flashFrame does nothing.
  function flash(key) {
    if (typeof key !== 'string' || !key || key.length > KEY_MAX) return
    if (!(testMode && assumeUnfocused) && anyWindowFocused()) return
    flashing.add(key)
    setFlash(true)
  }

  // What `key` flashed for is over: the ring ended, or its chat was read.
  function settle(key) {
    if (flashing.delete(key) && flashing.size === 0) setFlash(false)
  }

  // A Pylon window gained the focus.
  function settleAll() {
    if (flashing.size === 0) return
    flashing.clear()
    setFlash(false)
  }

  const attention = { setBadge, flash, settle, settleAll }
  if (testMode) {
    attention.testState = () => ({ count: shownCount, flashing: [...flashing] })
    attention.setAssumeUnfocused = (value) => {
      assumeUnfocused = value === true
    }
  }
  return attention
}
