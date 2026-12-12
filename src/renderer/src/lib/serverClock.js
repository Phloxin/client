// The server's clock as this machine can tell it: how far the server's time
// was from ours when we logged in. Deadlines the server sets (a poll's expiry)
// are compared with the server's now through this, so a machine whose clock
// is off (dual boot, no NTP) still closes a poll when the server does. The
// main process keeps its own skew for token deadlines; the renderer only ever
// sees the login response, and one reading per login is plenty for a
// countdown that shows seconds.

let offsetMs = 0

// `serverTime` is a login or register response's `server_time` (ms since the
// epoch). The request's own latency stays in the offset: a few hundred ms at
// worst, below what a countdown shows.
export function setServerTime(serverTime, localNow = Date.now()) {
  offsetMs = Number.isFinite(serverTime) ? serverTime - localNow : 0
}

export function clearServerTime() {
  offsetMs = 0
}

// The server's time now, in ms since the epoch.
export function serverNow(localNow = Date.now()) {
  return localNow + offsetMs
}
