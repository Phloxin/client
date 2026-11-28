import assert from 'node:assert/strict'
import { test } from 'node:test'

import {
  NATIVE_SHARE_BITRATE_STOPS_MBPS,
  NATIVE_SHARE_DEFAULT_BITRATE_MBPS,
  NATIVE_SHARE_MAX_START_BITRATE_BPS,
  nativeShareBitrates,
  nativeShareLimitMbps
} from './nativeShareBitrate.js'
import { screenEncodingFor, screenStartBitrateBps } from './screenVideoProfile.js'

const AV1 = { mimeType: 'video/AV1' }
const H264 = { mimeType: 'video/H264' }
const MBPS = 1_000_000

const ceiling1080p60H264Motion = () =>
  screenEncodingFor({ width: 1920, height: 1080, fps: 60, codec: H264, optimizeFor: 'motion' })
    .maxBitrate

test('the default is one of the stops', () => {
  assert.ok(NATIVE_SHARE_BITRATE_STOPS_MBPS.includes(NATIVE_SHARE_DEFAULT_BITRATE_MBPS))
})

test('a stored stop is kept, anything else is the default', () => {
  for (const stop of NATIVE_SHARE_BITRATE_STOPS_MBPS) {
    assert.equal(nativeShareLimitMbps(stop), stop)
  }
  for (const bad of [undefined, null, '10', '4', NaN, 7, 9.5, 0, -4, 25, Infinity, {}, [10]]) {
    assert.equal(nativeShareLimitMbps(bad), NATIVE_SHARE_DEFAULT_BITRATE_MBPS, String(bad))
  }
})

test('1080p60 H264 Motion with the default sends at most the default, starts at the start cap', () => {
  const ceilingBps = ceiling1080p60H264Motion()
  assert.equal(ceilingBps, 20 * MBPS)
  // 10 Mbps, starting at 5, as the numbers stand.
  for (const limitMbps of [undefined, 'junk', NATIVE_SHARE_DEFAULT_BITRATE_MBPS]) {
    assert.deepEqual(nativeShareBitrates({ ceilingBps, limitMbps }), {
      maxBitrate: NATIVE_SHARE_DEFAULT_BITRATE_MBPS * MBPS,
      startBitrate: NATIVE_SHARE_MAX_START_BITRATE_BPS
    })
  }
})

test('a limit under the start cap starts at the limit', () => {
  assert.deepEqual(nativeShareBitrates({ ceilingBps: ceiling1080p60H264Motion(), limitMbps: 4 }), {
    maxBitrate: 4 * MBPS,
    startBitrate: 4 * MBPS
  })
})

test('the highest limit keeps the full ceiling and still starts at the start cap', () => {
  assert.deepEqual(nativeShareBitrates({ ceilingBps: ceiling1080p60H264Motion(), limitMbps: 20 }), {
    maxBitrate: 20 * MBPS,
    startBitrate: NATIVE_SHARE_MAX_START_BITRATE_BPS
  })
})

test("a small share keeps its ceiling under the limit and today's lower start", () => {
  const encoding = screenEncodingFor({
    width: 1280,
    height: 720,
    fps: 30,
    codec: AV1,
    optimizeFor: 'detail'
  })
  // 5 Mbps ceiling, starting at 2.5 Mbps as Chromium's path does.
  assert.equal(encoding.maxBitrate, 5 * MBPS)
  assert.equal(screenStartBitrateBps(encoding), 2_500_000)
  assert.deepEqual(
    nativeShareBitrates({
      ceilingBps: encoding.maxBitrate,
      limitMbps: NATIVE_SHARE_DEFAULT_BITRATE_MBPS
    }),
    { maxBitrate: 5 * MBPS, startBitrate: 2_500_000 }
  )
})

test('no share starts higher than it does today', () => {
  for (const [width, height, fps, codec, optimizeFor] of [
    [1920, 1080, 60, H264, 'motion'],
    [1920, 1080, 60, AV1, 'motion'],
    [1920, 1080, 30, H264, 'detail'],
    [1280, 720, 30, AV1, 'detail'],
    [2560, 1440, 60, AV1, 'detail']
  ]) {
    const ceilingBps = screenEncodingFor({ width, height, fps, codec, optimizeFor }).maxBitrate
    for (const limitMbps of NATIVE_SHARE_BITRATE_STOPS_MBPS) {
      const { maxBitrate, startBitrate } = nativeShareBitrates({ ceilingBps, limitMbps })
      assert.ok(startBitrate <= screenStartBitrateBps({ maxBitrate: ceilingBps }))
      assert.ok(startBitrate <= maxBitrate)
      assert.ok(maxBitrate <= ceilingBps)
      assert.ok(maxBitrate <= limitMbps * MBPS)
    }
  }
})
