// The bitrate a native screen share may send, and the "Native share bitrate limit"
// setting's stops. Browser-independent, like screenVideoProfile.js, so it can be tested
// without loading mediasoup. Chromium's share path does not use it.

import { screenStartBitrateBps } from './screenVideoProfile.js'

// The slider's stops, in Mbps.
export const NATIVE_SHARE_BITRATE_STOPS_MBPS = Object.freeze([4, 6, 8, 10, 15, 20])
// The limit when nothing (or nothing valid) is stored.
export const NATIVE_SHARE_DEFAULT_BITRATE_MBPS = 10
// No native share starts higher than this. With the engine targeting 0.9 times its
// estimate, 1080p60 starts at 5 Mbps.
export const NATIVE_SHARE_MAX_START_BITRATE_BPS = 5_000_000

// The stored setting if it is exactly one of the stops, else the default.
export function nativeShareLimitMbps(setting) {
  return NATIVE_SHARE_BITRATE_STOPS_MBPS.includes(setting)
    ? setting
    : NATIVE_SHARE_DEFAULT_BITRATE_MBPS
}

// A native share's { maxBitrate, startBitrate } in bits per second. ceilingBps is what
// screenEncodingFor gives the share; limitMbps the setting, raw or already checked.
// The maximum is the lower of the ceiling and the limit. The start is the lowest of where
// Chromium's path starts for the ceiling, NATIVE_SHARE_MAX_START_BITRATE_BPS and the maximum.
export function nativeShareBitrates({ ceilingBps, limitMbps }) {
  const limitBps = nativeShareLimitMbps(limitMbps) * 1_000_000
  const maxBitrate = Math.min(ceilingBps, limitBps)
  const startBitrate = Math.min(
    screenStartBitrateBps({ maxBitrate: ceilingBps }),
    NATIVE_SHARE_MAX_START_BITRATE_BPS,
    maxBitrate
  )
  return { maxBitrate, startBitrate }
}
