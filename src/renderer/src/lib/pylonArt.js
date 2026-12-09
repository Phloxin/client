// The ASCII pylon: the lattice tower and the radio rings its tip sends out.
// Drawn live on the idle screen (IdleAnimation.jsx) and as one still frame
// across a profile's banner (ClientSummary.jsx).

// Tower art: antenna + beacon on a zig-zag lattice mast that flares into a
// braced base. The 'o' on row 0 is the emitter; every row is centered on it.
export const TOWER = [
  '          o',
  '          |',
  '          |',
  '         _|_',
  '         |\\|',
  '         |/|',
  '         |\\|',
  '         |/|',
  '         |\\|',
  '         |/|',
  '        /___\\',
  '       /\\   /\\',
  '      /  \\ /  \\',
  '     /    X    \\',
  '    /    / \\    \\',
  '   /    /   \\    \\',
  '  /____/_____\\____\\'
]
export const TOWER_MID = TOWER[0].indexOf('o')

// Ring glyph by the cell's angle around the emitter (pixel space, y down),
// eight 45° sectors starting at "right": the char follows the ring's tangent.
const RING_CHARS = [')', '/', '-', '\\', '(', '/', '-', '\\']

export function ringChar(dx, dy) {
  const a = Math.atan2(dy, dx) // -π..π, 0 = right, π/2 = down
  return RING_CHARS[Math.round(a / (Math.PI / 4)) & 7]
}

// The size of one monospace cell in a <pre>'s font, in px.
export function measureCell(pre) {
  const probe = document.createElement('span')
  probe.textContent = '0'.repeat(20)
  // Inline-block, so its box is one line box tall rather than the font's own height.
  probe.style.display = 'inline-block'
  probe.style.visibility = 'hidden'
  pre.appendChild(probe)
  const box = probe.getBoundingClientRect()
  pre.removeChild(probe)
  return { charW: box.width / 20, lineH: box.height }
}

// ── Banner still ────────────────────────────────────────────────────────────

// Ring spacing in grid lines, so the still keeps the idle screen's proportions
// (three rings to a burst, a long quiet stretch between bursts) at any font size.
const RINGS_PER_BURST = 3
const RING_GAP_LINES = 5.6
const BURST_PERIOD_LINES = 30
const FIRST_RING_LINES = 4.2
// Rings fade with distance and are gone by this many grid lines from the tip, so
// a wide banner keeps a quiet far end and a narrow one still shows a full burst.
const REACH_LINES = 84
const TOWER_OPACITY = 0.9
const RING_OPACITY = 0.75

const lit = (ch, op) => `<span style="opacity:${op}">${ch}</span>`

// One frame of the tower mid-broadcast for a <pre> of
// `cols` × `rows` cells: its innerHTML, and where the tip lands in the <pre> (px).
// The tower stands on the bottom row with its tip on
// column `tipCol`; the beacon carries the class `pylon-beacon`.
export function pylonStill({ cols, rows, charW, lineH, tipCol }) {
  const topRow = rows - TOWER.length
  const left = tipCol - TOWER_MID

  // Tower cells by index, spaces inside the silhouette included so rings don't
  // show through the lattice.
  const tower = new Map()
  TOWER.forEach((line, i) => {
    const y = topRow + i
    if (y < 0) return
    for (let j = line.search(/\S/); j < line.length; j++) {
      const x = left + j
      if (x >= 0 && x < cols) tower.set(y * cols + x, line[j])
    }
  })

  const ex = (tipCol + 0.5) * charW
  const ey = (topRow + 0.5) * lineH
  const reach = REACH_LINES * lineH
  const radii = []
  for (let burst = 0; ; burst++) {
    const start = (FIRST_RING_LINES + burst * BURST_PERIOD_LINES) * lineH
    if (start >= reach) break
    for (let i = 0; i < RINGS_PER_BURST; i++) {
      const r = start + i * RING_GAP_LINES * lineH
      if (r < reach) radii.push(r)
    }
  }

  let html = ''
  for (let y = 0; y < rows; y++) {
    const py = (y + 0.5) * lineH - ey
    let blanks = 0
    for (let x = 0; x < cols; x++) {
      let cell = null
      const tc = tower.get(y * cols + x)
      if (tc !== undefined) {
        if (y === topRow && x === tipCol) cell = '<span class="pylon-beacon">*</span>'
        else if (tc !== ' ') cell = lit(tc, TOWER_OPACITY)
      } else {
        const px = (x + 0.5) * charW - ex
        const d = Math.hypot(px, py)
        // Half the cell's extent along the radial direction, so rings stay one
        // cell thick whether they cross columns (narrow) or rows (tall).
        const half = d > 0 ? (0.5 * (Math.abs(px) * charW + Math.abs(py) * lineH)) / d : charW
        const r = radii.find((r) => Math.abs(d - r) <= half)
        const op = r === undefined ? 0 : Math.pow(1 - r / reach, 1.3) * RING_OPACITY
        if (op >= 0.04) cell = lit(ringChar(px, py), op.toFixed(2))
      }
      if (cell === null) {
        blanks++
      } else {
        html += ' '.repeat(blanks) + cell
        blanks = 0
      }
    }
    // A row left empty still gets a space: the HTML parser drops a newline that
    // opens a <pre>, which would lift the whole drawing by one line.
    if (blanks === cols) html += ' '
    if (y < rows - 1) html += '\n'
  }
  return { html, tipX: ex, tipY: ey }
}
