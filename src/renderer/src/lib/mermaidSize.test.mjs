import assert from 'node:assert/strict'
import test from 'node:test'

import { diagramSize, previewLayout } from './mermaidSize.js'

const mermaidRoot = (viewBox) =>
  `<svg id="mermaid-1" width="100%" xmlns="http://www.w3.org/2000/svg" class="flowchart" ` +
  `style="max-width: 120px;" viewBox="${viewBox}" role="graphics-document document" ` +
  `aria-roledescription="flowchart-v2"><style>#mermaid-1{font-size:16px;}</style><g></g></svg>`

test('diagram size is read from the root tag of a Mermaid render', () => {
  assert.deepEqual(diagramSize(mermaidRoot('0 0 120 240')), { width: 120, height: 240 })
})

test('diagram size ignores a non-zero viewBox origin', () => {
  assert.deepEqual(diagramSize(mermaidRoot('-8 -16.5 300 500')), { width: 300, height: 500 })
})

test('diagram size accepts comma-separated viewBox values', () => {
  assert.deepEqual(diagramSize(mermaidRoot('0,0,300,500')), { width: 300, height: 500 })
  assert.deepEqual(diagramSize(mermaidRoot('0, 0, 300, 500')), { width: 300, height: 500 })
})

test('diagram size keeps decimal sizes', () => {
  assert.deepEqual(diagramSize(mermaidRoot('0 0 312.25 987.5')), { width: 312.25, height: 987.5 })
})

test('diagram size ignores a viewBox on an element nested after the root tag', () => {
  const svg =
    '<svg width="100%" viewBox="0 0 400 600"><defs><marker viewBox="0 0 10 10"></marker>' +
    '</defs><svg viewBox="0 0 2000 2000"></svg></svg>'
  assert.deepEqual(diagramSize(svg), { width: 400, height: 600 })
})

test('diagram size is unknown when only a nested element has a viewBox', () => {
  const svg = '<svg width="100%"><defs><marker viewBox="0 0 10 10"></marker></defs></svg>'
  assert.equal(diagramSize(svg), null)
})

test('diagram size is unknown for a zero or non-numeric size', () => {
  assert.equal(diagramSize(mermaidRoot('0 0 0 240')), null)
  assert.equal(diagramSize(mermaidRoot('0 0 120 0')), null)
  assert.equal(diagramSize(mermaidRoot('0 0 NaN 240')), null)
  assert.equal(diagramSize(mermaidRoot('0 0 120 abc')), null)
  assert.equal(diagramSize(mermaidRoot('0 0 120')), null)
})

test('preview layout is absent without a known size', () => {
  assert.equal(previewLayout(null), null)
})

test('preview layout is absent for a diagram that fits the box exactly', () => {
  assert.equal(previewLayout({ width: 614, height: 320 }), null)
  assert.equal(previewLayout({ width: 614, height: 100 }), null)
  assert.equal(previewLayout({ width: 100, height: 320 }), null)
})

test('preview layout applies one pixel past the box in either dimension', () => {
  assert.deepEqual(previewLayout({ width: 615, height: 320 }), { width: 614, cropped: false })
  assert.deepEqual(previewLayout({ width: 614, height: 321 }), { width: 612, cropped: false })
})

test('a moderately tall diagram shrinks to fit the box without a crop', () => {
  assert.deepEqual(previewLayout({ width: 400, height: 500 }), { width: 256, cropped: false })
})

test('a diagram that fits at exactly half size is not cropped', () => {
  assert.deepEqual(previewLayout({ width: 300, height: 640 }), { width: 150, cropped: false })
})

test('a diagram taller than the box at half size is cropped at half size', () => {
  assert.deepEqual(previewLayout({ width: 300, height: 642 }), { width: 150, cropped: true })
})

test('a tall narrow diagram stays at half size instead of becoming a strip', () => {
  assert.deepEqual(previewLayout({ width: 300, height: 3000 }), { width: 150, cropped: true })
})

test('a wide diagram shrinks to the column width without a crop', () => {
  assert.deepEqual(previewLayout({ width: 2000, height: 300 }), { width: 614, cropped: false })
})

test('a wide and tall diagram shrinks to the column width and is cropped', () => {
  assert.deepEqual(previewLayout({ width: 2000, height: 6000 }), { width: 614, cropped: true })
})
