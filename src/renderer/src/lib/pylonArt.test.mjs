import { test } from 'node:test'
import assert from 'node:assert/strict'
import { TOWER, TOWER_MID, pylonStill, ringChar } from './pylonArt.js'

// The drawn grid as plain text, one string per row.
const rowsOf = (html) =>
  html
    .replace(/<[^>]+>/g, '')
    .replace(/&[a-z]+;/g, '?')
    .split('\n')

// A banner-sized grid: 7.5px type in a 958 × 144 banner.
const GRID = { cols: 213, rows: 20, charW: 4.5, lineH: 7.5, tipCol: 157 }

test('ring glyphs follow the ring’s tangent around the emitter', () => {
  assert.equal(ringChar(10, 0), ')')
  assert.equal(ringChar(-10, 0), '(')
  assert.equal(ringChar(0, -10), '-')
  assert.equal(ringChar(0, 10), '-')
  assert.equal(ringChar(10, 10), '/')
  assert.equal(ringChar(-10, 10), '\\')
})

test('the still has one row per grid row, none wider than the grid', () => {
  const rows = rowsOf(pylonStill(GRID).html)
  assert.equal(rows.length, GRID.rows)
  for (const row of rows) assert.ok(row.length <= GRID.cols, row)
})

test('the whole tower stands on the bottom row with its tip on the asked column', () => {
  const rows = rowsOf(pylonStill(GRID).html)
  const top = GRID.rows - TOWER.length
  const left = GRID.tipCol - TOWER_MID
  TOWER.forEach((line, i) => {
    const from = line.search(/\S/)
    const want = i === 0 ? '*' : line.slice(from)
    assert.equal(rows[top + i].slice(left + from, left + line.length), want, `tower row ${i}`)
  })
})

test('the beacon is marked for styling', () => {
  assert.match(pylonStill(GRID).html, /<span class="pylon-beacon">\*<\/span>/)
})

test('rings are drawn around the tower and fade with distance', () => {
  const { html } = pylonStill(GRID)
  const top = GRID.rows - TOWER.length
  const line = html.split('\n')[top]
  const opacities = [...line.matchAll(/opacity:([\d.]+)">[()]/g)].map((m) => Number(m[1]))
  assert.ok(opacities.length >= 6, `ring cells on the beacon's row: ${opacities.length}`)
  // Left of the tower the row runs from the far rings in towards the tip.
  const leftHalf = [...line.slice(0, line.indexOf('pylon-beacon')).matchAll(/opacity:([\d.]+)/g)]
  const values = leftHalf.map((m) => Number(m[1]))
  assert.deepEqual(
    values,
    [...values].sort((a, b) => a - b)
  )
  assert.ok(values[0] < values.at(-1))
})

test('the tip position is the centre of the beacon’s cell', () => {
  const { tipX, tipY } = pylonStill(GRID)
  assert.equal(tipX, (GRID.tipCol + 0.5) * GRID.charW)
  assert.equal(tipY, (GRID.rows - TOWER.length + 0.5) * GRID.lineH)
})

test('a row left empty is not dropped from the top of the drawing', () => {
  // Far from the tower the first row of a tall grid has no ring cell in it.
  const { html } = pylonStill({ cols: 12, rows: 40, charW: 4.5, lineH: 7.5, tipCol: 400 })
  assert.ok(!html.startsWith('\n'))
  assert.equal(html.split('\n').length, 40)
})

test('a grid shorter than the tower shows its base and loses the top', () => {
  const rows = rowsOf(pylonStill({ ...GRID, rows: 10 }).html)
  assert.equal(rows.length, 10)
  const base = TOWER.at(-1)
  const left = GRID.tipCol - TOWER_MID
  const from = base.search(/\S/)
  assert.equal(rows[9].slice(left + from, left + base.length), base.slice(from))
})
