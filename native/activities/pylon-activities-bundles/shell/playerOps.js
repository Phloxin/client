// The checks on a bundle's `player` ops, which the page acts on itself. Pure.

import { isVideoId } from './youtube.js'

const drop = (why) => ({ type: 'drop', why })

const MAX_ID = 2 ** 32 - 1
const MAX_POSITION_MS = 86_400_000
const RATES = new Set([25, 50, 75, 100, 125, 150, 175, 200])
const isPosition = (v) => Number.isInteger(v) && v >= 0 && v <= MAX_POSITION_MS
const isLength = (v) => typeof v === 'number' && Number.isFinite(v) && v >= 0
export const isId = (v) => Number.isInteger(v) && v >= 0 && v <= MAX_ID

// The op, with its known fields only, or { type: 'drop', why }.
export function readPlayerOp(data) {
  const player = (fields) => ({ type: 'player', op: data.op, ...fields })
  switch (data.op) {
    case 'place': {
      if (data.rect === null) return player({ rect: null })
      const r = data.rect
      if (!r || typeof r !== 'object' || ![r.x, r.y, r.width, r.height].every(isLength)) {
        return drop('player place rect is not null or four finite numbers that are not negative')
      }
      return player({ rect: { x: r.x, y: r.y, width: r.width, height: r.height } })
    }
    case 'load':
      if (!isVideoId(data.videoId)) return drop('player load videoId is not a video id')
      if (!isPosition(data.startMs)) return drop('player load startMs is not a position')
      if (typeof data.play !== 'boolean') return drop('player load play is not a boolean')
      return player({ videoId: data.videoId, startMs: data.startMs, play: data.play })
    case 'play':
    case 'pause':
    case 'unload':
      return player({})
    case 'seek':
      if (!isPosition(data.positionMs)) return drop('player seek positionMs is not a position')
      return player({ positionMs: data.positionMs })
    case 'volume':
      if (!isLength(data.volume) || data.volume > 100) return drop('player volume is not 0 to 100')
      if (typeof data.muted !== 'boolean') return drop('player volume muted is not a boolean')
      return player({ volume: data.volume, muted: data.muted })
    case 'rate':
      if (!RATES.has(data.rate)) return drop('player rate is not one of the eight')
      return player({ rate: data.rate })
    case 'captions':
      if (typeof data.on !== 'boolean') return drop('player captions on is not a boolean')
      return player({ on: data.on })
    case 'describe':
      if (!isId(data.id)) return drop('player describe id is not an integer from 0 to 2^32 - 1')
      if (!isVideoId(data.videoId)) return drop('player describe videoId is not a video id')
      return player({ id: data.id, videoId: data.videoId })
    default:
      return drop(`unknown player op ${String(data.op).slice(0, 40)}`)
  }
}
