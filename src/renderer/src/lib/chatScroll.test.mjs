import assert from 'node:assert/strict'
import test from 'node:test'

import { DEFAULT_WINDOW } from './messageWindow.js'
import {
  anchoredTop,
  EDGE_LOAD_PX,
  edgeToLoad,
  landingTop,
  pickAnchor,
  UNREAD_LANDING_AT
} from './chatScroll.js'

// Rows of the given heights stacked from `start`, ids r0, r1, ...
function stack(heights, start = 0) {
  let top = start
  return heights.map((h, i) => {
    const row = { id: `r${i}`, top, bottom: top + h }
    top += h
    return row
  })
}

test('the anchor is the first row crossing the top edge, with its offset', () => {
  const rows = stack([40, 60, 30, 80], 100)
  // r0 spans 100..140, r1 140..200: a top edge at 150 cuts through r1.
  assert.deepEqual(pickAnchor(rows, 150), { id: 'r1', offset: -10 })
  // An edge exactly on a row's bottom belongs to the next row.
  assert.deepEqual(pickAnchor(rows, 140), { id: 'r1', offset: 0 })
  assert.deepEqual(pickAnchor(rows, 205), { id: 'r2', offset: -5 })
})

test("while older pages can land, the list's first row hands the anchor to the next", () => {
  const rows = stack([40, 60, 30, 80], 100)
  // The edge cuts through r0, or sits above every row: r1 holds still instead.
  assert.deepEqual(pickAnchor(rows, 120), { id: 'r1', offset: 20 })
  assert.deepEqual(pickAnchor(rows, 0), { id: 'r1', offset: 140 })
  assert.deepEqual(pickAnchor(rows, 0, undefined, { atStart: false }), { id: 'r1', offset: 140 })
  // A lone row is its own anchor.
  assert.deepEqual(pickAnchor(stack([40], 100), 120), { id: 'r0', offset: -20 })
})

test("at the channel's start, the first row is the anchor", () => {
  const rows = stack([40, 60, 30, 80], 100)
  const atStart = { atStart: true }
  assert.deepEqual(pickAnchor(rows, 120, undefined, atStart), { id: 'r0', offset: -20 })
  assert.deepEqual(pickAnchor(rows, 0, undefined, atStart), { id: 'r0', offset: 100 })
  // Further down nothing changes.
  assert.deepEqual(pickAnchor(rows, 150, undefined, atStart), { id: 'r1', offset: -10 })
})

test('there is no anchor without rows, or with every row above the top edge', () => {
  assert.equal(pickAnchor([], 0), null)
  assert.equal(pickAnchor(stack([40, 40]), 500), null)
})

test('the anchor is found through a measuring function, without measuring every row', () => {
  const rows = stack(Array.from({ length: 1000 }, () => 20))
  let measured = 0
  const measure = (row) => {
    measured++
    return row
  }
  assert.deepEqual(pickAnchor(rows, 10_005, measure), { id: 'r500', offset: -5 })
  assert.ok(measured < 20, `measured ${measured} rows`)
})

test('restoring puts the anchor row back at its offset', () => {
  // A page of 900 px landed above: the row moved from 120 to 1020.
  const top = anchoredTop({
    scrollTop: 300,
    rowTop: 1020,
    viewTop: 0,
    offset: 120,
    maxScrollTop: 5000
  })
  assert.equal(top, 1200)
  // The same in client coordinates, with the scrollport 64 px down the window.
  assert.equal(
    anchoredTop({ scrollTop: 300, rowTop: 1084, viewTop: 64, offset: 120, maxScrollTop: 5000 }),
    1200
  )
  // Rows deleted above: the row moved up.
  assert.equal(
    anchoredTop({ scrollTop: 300, rowTop: 40, viewTop: 0, offset: 120, maxScrollTop: 5000 }),
    220
  )
})

test('a scroll since the anchor was taken is kept, not undone', () => {
  // Taken at scrollTop 300 with the row 120 px down; the user then scrolled to
  // 340 (the row now 80 px down) before a 900 px page landed above.
  const top = anchoredTop({
    scrollTop: 340,
    rowTop: 980,
    viewTop: 0,
    offset: 120,
    takenAt: 300,
    maxScrollTop: 5000
  })
  assert.equal(top, 1240)
  // Nothing landed: the scroll position is already right.
  assert.equal(
    anchoredTop({
      scrollTop: 340,
      rowTop: 80,
      viewTop: 0,
      offset: 120,
      takenAt: 300,
      maxScrollTop: 5000
    }),
    340
  )
})

test('restoring stays inside the scroll range', () => {
  assert.equal(
    anchoredTop({ scrollTop: 10, rowTop: 0, viewTop: 0, offset: 50, maxScrollTop: 900 }),
    0
  )
  assert.equal(
    anchoredTop({ scrollTop: 800, rowTop: 400, viewTop: 0, offset: 0, maxScrollTop: 900 }),
    900
  )
  // Content shorter than the scrollport has nowhere to scroll.
  assert.equal(
    anchoredTop({ scrollTop: 0, rowTop: 300, viewTop: 0, offset: 0, maxScrollTop: -20 }),
    0
  )
})

const metrics = (scrollTop, scrollHeight = 5000, clientHeight = 800) => ({
  scrollTop,
  scrollHeight,
  clientHeight
})
const win = (patch) => ({ ...DEFAULT_WINDOW, ...patch })

test('near the top an older page is due until the start is held', () => {
  assert.equal(edgeToLoad(metrics(EDGE_LOAD_PX - 1), win({}), true), 'older')
  assert.equal(edgeToLoad(metrics(EDGE_LOAD_PX), win({}), true), null)
  assert.equal(edgeToLoad(metrics(0), win({ atStart: true }), true), null)
})

test('near the bottom a newer page is due until the present is held', () => {
  const nearBottom = metrics(5000 - 800 - (EDGE_LOAD_PX - 1))
  assert.equal(edgeToLoad(nearBottom, win({ atLatest: false }), true), 'newer')
  assert.equal(edgeToLoad(nearBottom, win({ atLatest: true }), true), null)
  assert.equal(edgeToLoad(metrics(5000 - 800 - EDGE_LOAD_PX), win({ atLatest: false }), true), null)
})

test('nothing is due while a load is on its way', () => {
  for (const loading of ['latest', 'older', 'newer', 'jump']) {
    assert.equal(edgeToLoad(metrics(0), win({ atLatest: false, loading }), true), null)
  }
})

test('an edge whose last page failed waits for Retry; the other edge still loads', () => {
  assert.equal(edgeToLoad(metrics(0), win({ error: 'older' }), true), null)
  const short = metrics(0, 600, 800)
  assert.equal(edgeToLoad(short, win({ atLatest: false, error: 'older' }), true), 'newer')
  assert.equal(edgeToLoad(short, win({ atLatest: false, error: 'newer' }), true), 'older')
})

test('content shorter than the scrollport loads at once, nearer end first', () => {
  const short = metrics(0, 600, 800)
  assert.equal(edgeToLoad(short, win({}), true), 'older')
  assert.equal(edgeToLoad(short, win({ atStart: true, atLatest: false }), true), 'newer')
  assert.equal(edgeToLoad(short, win({ atStart: true }), true), null)
  // Both ends within reach: the one nearer the viewport goes first.
  assert.equal(edgeToLoad(metrics(350, 1400, 800), win({ atLatest: false }), true), 'newer')
  assert.equal(edgeToLoad(metrics(250, 1400, 800), win({ atLatest: false }), true), 'older')
  assert.equal(edgeToLoad(metrics(300, 1400, 800), win({ atLatest: false }), true), 'older')
})

test('without rows there is nothing to page from', () => {
  assert.equal(edgeToLoad(metrics(0, 0, 800), win({ atLatest: false }), false), null)
})

test('the unread divider lands 30 % down the scrollport', () => {
  assert.equal(UNREAD_LANDING_AT, 0.3)
  // Scrollport 600 px tall at 100 on screen, scrolled to 2000; the divider
  // sits 1000 px above it. 30 % down is 180 px below the scrollport's top.
  const top = landingTop({
    scrollTop: 2000,
    targetTop: -900,
    viewTop: 100,
    viewHeight: 600,
    maxScrollTop: 5000
  })
  assert.equal(top, 2000 - 1000 - 180)
  // Landed there, the divider is 180 px below the scrollport's top.
  assert.equal(-900 - (top - 2000) - 100, 180)
})

test('a landing stops at either end of the list', () => {
  const at = { viewTop: 0, viewHeight: 600, maxScrollTop: 3000 }
  // Near the top of the list the divider cannot get down to 30 %.
  assert.equal(landingTop({ ...at, scrollTop: 400, targetTop: -300 }), 0)
  // Near the bottom it cannot get up to it.
  assert.equal(landingTop({ ...at, scrollTop: 2900, targetTop: 500 }), 3000)
  // A list shorter than its scrollport never scrolls.
  assert.equal(landingTop({ ...at, maxScrollTop: 0, scrollTop: 0, targetTop: 400 }), 0)
})

test('a landing can put its target elsewhere in the scrollport', () => {
  const at = { scrollTop: 1000, targetTop: 700, viewTop: 0, viewHeight: 600, maxScrollTop: 9000 }
  assert.equal(landingTop({ ...at, at: 0.5 }), 1000 + 700 - 300)
  assert.equal(landingTop({ ...at, at: 0 }), 1700)
})
