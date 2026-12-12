// What main.js reads off Codewords snapshots, with no DOM: whether leaving would cost the viewer
// a seat in a running game, and the sounds the change from one snapshot to the next calls for.
// One global, `cwsteps`.
;(() => {
  const TEAMS = ['red', 'blue']
  // When the cover lands on a revealed card, as `.cw-card.just .cw-cover` in style.css has it.
  const COVER_MS = 360

  const same = (a, b) => a != null && b != null && String(a) === String(b)
  // The words of a board as one string. A new one is a new game.
  const boardOf = (view) => (view?.game ? view.game.cards.map((c) => c.word).join('|') : '')

  // The viewer holds a seat on either team while a game is being played.
  function busy(view, you) {
    if (view?.status?.kind !== 'playing') return false
    return TEAMS.some((team) => {
      const t = view.teams?.[team]
      return !!t && (same(t.spymaster, you) || t.operatives.some((id) => same(id, you)))
    })
  }

  // The sounds from snapshot `a` to snapshot `b`, as [name, delay ms]. A new board shuffles, a
  // card turned over is placed when its cover lands, a clue slides in.
  function sounds(a, b) {
    if (!a || !b?.game) return []
    if (!a.game || boardOf(a) !== boardOf(b)) return [['shuffle', 0]]
    const out = []
    if (b.game.cards.some((c, i) => c.revealed && !a.game.cards[i]?.revealed)) {
      out.push(['place', COVER_MS])
    }
    if (b.game.log.some((t, i) => t.clue != null && a.game.log[i]?.clue == null)) {
      out.push(['slide', 0])
    }
    return out
  }

  window.cwsteps = { COVER_MS, same, boardOf, busy, sounds }
})()
