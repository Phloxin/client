// The Codewords screen. It draws a snapshot and reports what the viewer asked for, nothing more:
// codewordsUI.render(model) lays the view out, codewordsUI.onIntent(fn) hands fn an action object
// of the wire contract. The room decides what is allowed. What is kept here is presentation only:
// the covers tilted up for a peek, the open sheet, the clue being typed and the snapshot drawn
// last, which is what turns a reveal into a move.
;(() => {
  const $ = (id) => document.getElementById(id)
  const TEAMS = ['red', 'blue']
  const TEAM = { red: 'Red', blue: 'Blue' }
  const KIND = {
    red: 'Red agent',
    blue: 'Blue agent',
    bystander: 'Bystander',
    assassin: 'Assassin'
  }
  // The operative seats a team panel draws.
  const OPERATIVE_SEATS = 4
  // The timer choices the host is offered, in seconds. null is off.
  const TIMERS = [null, 60, 90, 120, 180]
  // The counts a clue may carry. null is unlimited.
  const COUNTS = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, null]
  const ENDED = {
    passed: 'Stopped guessing',
    miss: 'Wrong card, turn over',
    limit: 'Out of guesses',
    timeout: 'Out of time',
    assassin: 'Found the assassin',
    won: 'Last agent found'
  }
  // How long a card wears its reveal classes.
  const REVEAL_MS = 1500
  // How long Reveal is held down before the card goes. A click is not enough, so a card is never
  // revealed by a slip. The fill in style.css takes as long.
  const HOLD_MS = 550
  const LOW_MS = 10000
  const STALL_MS = 700
  const CONFIRM_MS = 3500
  const MARK_PINS = 3

  const svg = (body, box = 24) =>
    `<svg viewBox="0 0 ${box} ${box}" aria-hidden="true">${body}</svg>`
  // One shape a colour, wherever a colour is shown.
  const GLYPH = {
    red: svg('<path d="M12 1.5 22.5 12 12 22.5 1.5 12z"/>'),
    blue: svg('<circle cx="12" cy="12" r="10"/>'),
    bystander: svg(
      '<rect x="4" y="4" width="16" height="16" rx="2.5" fill="none" stroke="currentColor" stroke-width="3.4"/>'
    ),
    assassin: svg(
      '<path d="M5 5 19 19M19 5 5 19" fill="none" stroke="currentColor" stroke-width="4.4" stroke-linecap="round"/>'
    )
  }
  // The same shapes drawn large, for a cover.
  const EMBLEM = {
    red: svg(
      '<path fill-rule="evenodd" d="M24 2 46 24 24 46 2 24zM24 13.5 13.5 24 24 34.5 34.5 24z"/><path d="M24 19 29 24 24 29 19 24z"/>',
      48
    ),
    blue: svg(
      '<circle cx="24" cy="24" r="17.5" fill="none" stroke="currentColor" stroke-width="7"/><circle cx="24" cy="24" r="5.5"/>',
      48
    ),
    bystander: svg(
      '<rect x="8.5" y="8.5" width="31" height="31" rx="5" fill="none" stroke="currentColor" stroke-width="6"/>',
      48
    ),
    assassin: svg(
      '<path d="M10 10 38 38M38 10 10 38" fill="none" stroke="currentColor" stroke-width="8" stroke-linecap="round"/>',
      48
    )
  }
  const ICON = {
    crown: svg('<path d="M3 18h18v2.5H3zM3 7l4.8 4L12 4l4.2 7L21 7l-1.6 9H4.6z"/>'),
    trophy: svg(
      '<path d="M7 3h10v2h3v3a4 4 0 0 1-3.4 3.95A5 5 0 0 1 13 14.9V18h3v3H8v-3h3v-3.1a5 5 0 0 1-3.6-2.95A4 4 0 0 1 4 8V5h3zm0 4H6v1a2 2 0 0 0 1 1.73zm10 0v2.73A2 2 0 0 0 18 8V7z"/>'
    ),
    close: svg(
      '<path d="M5 5 19 19M19 5 5 19" fill="none" stroke="currentColor" stroke-width="3.4" stroke-linecap="round"/>'
    ),
    lock: svg(
      '<path d="M12 2a5 5 0 0 0-5 5v3H6a2 2 0 0 0-2 2v8a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2v-8a2 2 0 0 0-2-2h-1V7a5 5 0 0 0-5-5zm-2.6 5a2.6 2.6 0 0 1 5.2 0v3H9.4z"/>'
    ),
    plus: svg(
      '<path d="M12 4v16M4 12h16" fill="none" stroke="currentColor" stroke-width="3" stroke-linecap="round"/>'
    ),
    eye: svg(
      '<path d="M12 5c5 0 8.7 3.4 10.5 7-1.8 3.6-5.5 7-10.5 7S3.3 15.6 1.5 12C3.3 8.4 7 5 12 5zm0 2.8a4.2 4.2 0 1 0 0 8.4 4.2 4.2 0 0 0 0-8.4zm0 2.2a2 2 0 1 1 0 4 2 2 0 0 1 0-4z"/>'
    )
  }

  const same = (a, b) => a != null && b != null && String(a) === String(b)
  const el = (tag, className, text) => {
    const node = document.createElement(tag)
    if (className) node.className = className
    if (text != null) node.textContent = text
    return node
  }
  const html = (tag, className, markup) => {
    const node = el(tag, className)
    node.innerHTML = markup
    return node
  }
  const button = (className, key) => {
    const node = el('button', className)
    node.type = 'button'
    if (key) node.dataset.key = key
    return node
  }
  const countText = (count) => (count == null ? '∞' : String(count))
  const clockText = (seconds) =>
    `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, '0')}`

  let emit = () => {}
  // What render was handed last.
  let model = null
  // The snapshot drawn last, to tell a reveal, a new board and the end of a game from a redraw.
  let prev = null
  // The words of the board on screen, as one string. A new one is a new game.
  let boardKey = ''
  // The covered cards tilted up.
  const peeked = new Set()
  // The Reveal button being held down: { i, button, timer }.
  let hold = null
  // The teams panel is up over a finished board.
  let showTeams = false
  // The board whose result sheet the viewer closed.
  let dismissed = null
  // The count picked in the clue form. undefined is none yet.
  let clueCount
  // While the last hidden faces turn at the end of a game, the grid leaves their colour alone.
  let waveUntil = 0
  let clockUntil = null
  let clockTimer = 0
  let stallTimer = 0
  let confirmTimer = 0
  let rulesFrom = null

  const root = $('game')
  const grid = $('grid')
  const logEl = $('log')

  // ── Reading a snapshot ────────────────────────────────────────────────────

  const nameOf = (id) => model.nameOf(id)
  const isYou = (id) => same(id, model.you)
  function seatOf(view, id) {
    for (const team of TEAMS) {
      const t = view.teams[team]
      if (same(t.spymaster, id)) return { team, role: 'spymaster' }
      if (t.operatives.some((o) => same(o, id))) return { team, role: 'operative' }
    }
    return null
  }
  const playing = (view) => view.status.kind === 'playing' && !!view.game?.turn
  const over = (view) => view.status.kind === 'over' && !!view.game
  // The board is up, or the teams panel is.
  const mode = (view) => (!view.game || (over(view) && showTeams) ? 'lobby' : 'board')
  const other = (team) => (team === 'red' ? 'blue' : 'red')
  // What the viewer may do on the board now, as the view has it.
  function powers(view) {
    const me = seatOf(view, model.you)
    const turn = playing(view) ? view.game.turn : null
    const mine = !!turn && !!me && me.team === turn.team
    return {
      me,
      turn,
      mark: mine && turn.phase === 'guess' && me.role === 'operative',
      clue: mine && turn.phase === 'clue' && me.role === 'spymaster'
    }
  }
  // Why a free seat is closed to the viewer while this game runs, as the view's `you` has it, or
  // null when they may take it.
  function barred(view, team, role) {
    const held = view.you?.team ?? null
    if (held && held !== team) return `You are on ${TEAM[held]} for this game`
    if (role === 'operative' && view.you?.saw_key) return 'You have seen the key this game'
    return null
  }
  // The seats a start still waits on, as text.
  function missing(view) {
    const out = []
    for (const team of TEAMS) {
      if (view.teams[team].spymaster == null) out.push(`${TEAM[team]} spymaster`)
      if (!view.teams[team].operatives.length) out.push(`a ${TEAM[team]} operative`)
    }
    return out
  }

  // ── Drawing helpers ───────────────────────────────────────────────────────

  const act = (action) => {
    if (model?.canAct) emit(action)
  }

  // Rebuilds a box only when what it shows has changed, and keeps the keyboard where it was.
  const drawn = new WeakMap()
  function redraw(box, signature, build) {
    if (drawn.get(box) === signature) return false
    drawn.set(box, signature)
    const key = box.contains(document.activeElement) ? document.activeElement.dataset.key : null
    box.replaceChildren(...[].concat(build()).filter(Boolean))
    if (key) box.querySelector(`[data-key="${key}"]`)?.focus()
    return true
  }
  const names = (ids) => ids.map((id) => `${id}:${nameOf(id)}`).join(',')
  const sign = (...parts) => JSON.stringify(parts)

  function avatar(id) {
    const node = model.avatarEl(id)
    node.title = nameOf(id)
    return node
  }

  // ── The bar over the board: agents left, the clue, the clock ──────────────

  function drawScore(view, team) {
    const game = view.game
    const left = game.remaining[team]
    const found = game.cards.filter((c) => c.revealed && c.kind === team).length
    const box = $(`score-${team}`)
    box.classList.toggle('active', game.turn?.team === team)
    box.classList.toggle('won', over(view) && view.status.winner === team)
    redraw(box, sign(left, found), () => {
      const meta = el('div', 'cw-score-meta')
      const name = html('span', 'cw-score-name', `${GLYPH[team]}<span>${TEAM[team]}</span>`)
      name.appendChild(el('small', '', 'left'))
      const pips = el('span', 'cw-pips')
      for (let i = 0; i < found + left; i++) pips.appendChild(el('i', i < found ? 'found' : ''))
      meta.append(name, pips)
      const n = el('b', 'cw-score-n', String(left))
      box.setAttribute('aria-label', `${TEAM[team]}: ${left} agents left, ${found} found`)
      return [n, meta]
    })
  }

  function bannerParts(view, p) {
    const { game, status } = view
    if (over(view)) {
      const loser = other(status.winner)
      return {
        team: status.winner,
        main: [
          html('span', 'cw-banner-glyph', GLYPH[status.winner]),
          `${TEAM[status.winner]} wins`
        ],
        sub: [
          status.reason === 'assassin'
            ? `${TEAM[loser]} picked the assassin`
            : `Every ${TEAM[status.winner]} agent is found`
        ]
      }
    }
    const turn = game.turn
    const team = view.teams[turn.team]
    const yours = p.me?.team === turn.team
    if (turn.phase === 'clue') {
      const spy = team.spymaster
      if (spy == null) {
        return {
          team: turn.team,
          main: [
            html('span', 'cw-banner-glyph', GLYPH[turn.team]),
            `${TEAM[turn.team]} needs a spymaster`
          ],
          sub: ['The seat is open in the team list']
        }
      }
      if (isYou(spy)) {
        return {
          team: turn.team,
          main: [html('span', 'cw-banner-glyph', GLYPH[turn.team]), 'Your move: give a clue'],
          sub: ['One word and a number, in the bar below']
        }
      }
      return {
        team: turn.team,
        main: [avatar(spy), el('span', 'cw-thinking', `${nameOf(spy)} is thinking of a clue`)],
        sub: [`${TEAM[turn.team]} spymaster`]
      }
    }
    const word = turn.clue?.word ?? ''
    const clue = el('span', 'cw-clue-word', word)
    if (word.length > 12) clue.classList.add(word.length > 20 ? 'huge' : 'long')
    const n = el('span', 'cw-clue-n', countText(turn.clue?.count ?? null))
    n.title = turn.clue?.count == null ? 'No limit' : `${turn.clue.count} cards`
    const sub = [el('b', '', yours ? 'Your team is guessing' : `${TEAM[turn.team]} is guessing`)]
    if (!team.operatives.length) sub[0].textContent = `${TEAM[turn.team]} has no operatives`
    if (turn.guesses_left != null) {
      const shots = el('span', 'cw-shots')
      for (let i = 0; i < turn.guessed + turn.guesses_left; i++) {
        shots.appendChild(el('i', i < turn.guessed ? 'spent' : ''))
      }
      const left = turn.guesses_left
      sub.push(shots, `${left} ${left === 1 ? 'guess' : 'guesses'} left`)
    } else {
      sub.push('no limit on guesses')
    }
    return {
      team: turn.team,
      main: [html('span', 'cw-banner-glyph', GLYPH[turn.team]), clue, n],
      sub
    }
  }

  function drawBanner(view, p) {
    const turn = view.game.turn
    const signature = sign(
      view.status,
      turn && [turn.team, turn.phase, turn.clue, turn.guesses_left, turn.guessed],
      turn && view.teams[turn.team].spymaster,
      turn && view.teams[turn.team].operatives.length,
      turn && nameOf(view.teams[turn.team].spymaster),
      p.me?.team
    )
    redraw($('banner'), signature, () => {
      const parts = bannerParts(view, p)
      $('banner').className = `cw-banner ${parts.team}${over(view) ? ' over' : ''}`
      const main = el('div', 'cw-banner-main')
      main.append(
        ...parts.main.map((part) =>
          typeof part === 'string' ? el('span', 'cw-banner-text', part) : part
        )
      )
      const sub = el('div', 'cw-banner-sub')
      sub.append(
        ...parts.sub.map((part) => (typeof part === 'string' ? el('span', '', part) : part))
      )
      return [main, sub]
    })
  }

  function tick() {
    const left = Math.max(0, clockUntil - (Date.now() + model.clockOffsetMs))
    const total = (model.view.timer_s ?? 0) * 1000
    const low = left <= LOW_MS
    $('clock-text').textContent = clockText(Math.ceil(left / 1000))
    $('clock').classList.toggle('low', low)
    $('drain').classList.toggle('low', low)
    $('drain').style.transform = `scaleX(${total ? Math.min(1, left / total) : 0})`
  }

  function drawClock(view) {
    const until = playing(view) ? (view.game.turn.until_ms ?? null) : null
    $('clock').hidden = $('drain').hidden = until == null
    if (until === clockUntil) return
    clockUntil = until
    clearInterval(clockTimer)
    if (until == null) return
    tick()
    clockTimer = setInterval(tick, 250)
  }

  // ── The grid ──────────────────────────────────────────────────────────────

  // A word's width in ems of the card font, so a long one is set smaller and still fits.
  const widths = new Map()
  let measuredFont = ''
  let ruler = null
  function emOf(word, font) {
    if (font !== measuredFont) {
      widths.clear()
      measuredFont = font
    }
    if (!widths.has(word)) {
      ruler ??= document.createElement('canvas').getContext('2d')
      ruler.font = `800 100px ${font}`
      const text = word.toUpperCase()
      widths.set(word, Math.max(3, ruler.measureText(text).width / 100 + text.length * 0.04))
    }
    return widths.get(word)
  }

  function makeCard(i) {
    const card = el('div', 'cw-card')
    card.dataset.i = i
    card.style.setProperty('--cw-i', i)
    const face = button('cw-face', `face-${i}`)
    face.append(el('span', 'cw-key'), el('span', 'cw-tip', 'Mark'), el('span', 'cw-word'))
    const marks = el('span', 'cw-marks')
    const reveal = button('cw-reveal', `reveal-${i}`)
    reveal.innerHTML = `${ICON.eye}<span class="cw-go">Reveal</span><span class="cw-how">Hold down</span>`
    reveal.title = 'Hold down to reveal'
    reveal.hidden = true
    const cover = button('cw-cover', `cover-${i}`)
    cover.appendChild(el('span', 'cw-emblem'))
    cover.hidden = true
    card.append(face, marks, reveal, cover)
    return card
  }

  function drawCard(card, c, i, p, keyNow) {
    const [face, marks, reveal, cover] = card.children
    const kind = c.kind ?? ''
    const marked = !c.revealed && c.marks.length > 0
    const mine = marked && c.marks.some(isYou)
    if (card.dataset.kind !== kind) {
      card.dataset.kind = kind
      face.firstChild.innerHTML = GLYPH[kind] ?? ''
      cover.firstChild.innerHTML = EMBLEM[kind] ?? ''
    }
    card.classList.toggle('covered', c.revealed)
    if (keyNow) card.classList.toggle('keyed', !c.revealed && !!kind)
    card.classList.toggle('marked', marked)
    card.classList.toggle('mine', mine)
    card.classList.toggle('peek', c.revealed && peeked.has(i))

    const word = face.lastChild
    if (word.textContent !== c.word) word.textContent = c.word
    face.disabled = !p.mark || c.revealed
    face.setAttribute('aria-pressed', face.disabled ? 'false' : String(mine))
    face.title = !face.disabled && mine ? 'Take your mark off' : ''
    const by = marked ? `, marked by ${c.marks.map(nameOf).join(', ')}` : ''
    face.setAttribute('aria-label', `${c.word}${!c.revealed && kind ? `, ${KIND[kind]}` : ''}${by}`)

    redraw(marks, marked ? names(c.marks) : '', () => {
      if (!marked) return []
      // The viewer's own pin goes first, where the eye lands.
      const ids = [...c.marks].sort((a, b) => isYou(b) - isYou(a))
      const pins = ids.slice(0, MARK_PINS).map((id) => {
        const pin = avatar(id)
        if (isYou(id)) pin.classList.add('you')
        return pin
      })
      if (ids.length > MARK_PINS) pins.push(el('span', 'cw-more', `+${ids.length - MARK_PINS}`))
      // Laid right to left, so the first is the one on top.
      return pins
    })

    reveal.hidden = !(mine && p.mark)
    if (reveal.hidden && hold?.i === i) endHold(false)
    reveal.setAttribute('aria-label', `Reveal ${c.word}`)

    cover.hidden = !c.revealed
    if (c.revealed) {
      const up = peeked.has(i)
      cover.setAttribute('aria-pressed', String(up))
      cover.setAttribute(
        'aria-label',
        up
          ? `${KIND[kind]}, over the word ${c.word}. Lower the cover`
          : `${KIND[kind]}. Peek at the word`
      )
      cover.title = up ? 'Lower the cover' : 'Peek at the word'
    }
  }

  const wear = (node, className, ms) => {
    node.classList.add(className)
    setTimeout(() => node.classList.remove(className), ms)
  }

  function drawGrid(view, p, fresh) {
    const cards = view.game.cards
    if (grid.children.length !== cards.length) {
      grid.replaceChildren(...cards.map((_c, i) => makeCard(i)))
    }
    const font = getComputedStyle(grid).fontFamily
    const before = !fresh && prev?.game ? prev.game.cards : null
    // The end of a game seen live: the faces still hidden turn to their colour one by one.
    const ended = !!before && prev.status.kind === 'playing' && over(view)
    const now = performance.now()
    // With motion turned down the colours are simply there.
    const calm = matchMedia('(prefers-reduced-motion: reduce)').matches
    cards.forEach((c, i) => {
      const card = grid.children[i]
      card.style.setProperty('--cw-em', emOf(c.word, font).toFixed(3))
      const was = before?.[i]
      const turning = ended && !calm && !c.revealed && c.kind && !was?.kind
      drawCard(card, c, i, p, now >= waveUntil && !turning)
      if (was && !was.revealed && c.revealed) {
        wear(card, 'just', REVEAL_MS)
        if (c.kind === 'assassin') wear(grid, 'shake', REVEAL_MS)
      }
      if (turning) {
        const at = 800 + i * 34
        waveUntil = Math.max(waveUntil, now + at + 50)
        setTimeout(() => {
          card.classList.add('keyed')
          wear(card, 'turn', 500)
        }, at)
      }
    })
    if (!fresh && prev && !before) wear(grid, 'deal', 1100)
  }

  // ── The dock: who the viewer is, what they can do, the buttons for it ─────

  function hintFor(view, p) {
    const { me, turn } = p
    if (over(view)) {
      if (same(view.leader, model.you)) return 'Start a new game, or change the teams first.'
      return view.leader == null
        ? 'The game is over.'
        : `Waiting for <b>${esc(nameOf(view.leader))}</b> to start the next game.`
    }
    if (!turn) return ''
    const team = view.teams[turn.team]
    const theirs = TEAM[turn.team]
    if (p.mark) {
      return 'Click a card to <b>mark</b> it for your team. Hold <kbd>Reveal</kbd> on a card you marked to lock it in.'
    }
    if (!me) {
      return turn.phase === 'clue'
        ? `You are watching. ${theirs} is working on a clue.`
        : `You are watching. ${theirs} is guessing.`
    }
    if (me.team !== turn.team) {
      return turn.phase === 'clue'
        ? `${theirs} is working on a clue. Your team is up next.`
        : `${theirs} is guessing. Marks show what they are thinking about.`
    }
    if (me.role === 'spymaster') {
      return team.operatives.length
        ? 'Your operatives are guessing. Keep a straight face.'
        : 'Your team has no operatives to guess.'
    }
    return team.spymaster == null
      ? 'Your team has no spymaster. Someone has to take the seat.'
      : `Waiting for <b>${esc(nameOf(team.spymaster))}</b> to give your clue.`
  }
  const esc = (text) =>
    String(text).replace(
      /[&<>"]/g,
      (ch) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;' })[ch]
    )

  function drawDock(view, p) {
    const lobby = mode(view) === 'lobby'
    const leads = same(view.leader, model.you)
    const me = p.me

    $('me').className = `cw-me ${me?.team ?? ''}`
    redraw($('me'), sign(me, playing(view)), () => {
      if (!me) return [el('small', '', playing(view) ? 'Spectating' : 'No seat yet')]
      return [html('span', '', GLYPH[me.team]), el('span', '', `${TEAM[me.team]} ${me.role}`)]
    })

    // The clue form, for the spymaster to move.
    const form = !lobby && p.clue
    if (form && $('clue-form').hidden) {
      $('clue-word').value = ''
      clueCount = undefined
      drawCounts()
      if (document.hasFocus()) setTimeout(() => $('clue-word').focus())
    }
    $('clue-form').hidden = !form
    root.toggleAttribute('data-form', form)
    drawSend()

    // The timer: the host's to set, everyone's to read.
    $('timer-ctl').hidden = !(lobby && leads)
    redraw($('timer-seg'), sign(view.timer_s), () =>
      // A timer set by other means than these five still shows, as a sixth.
      [...new Set([...TIMERS, view.timer_s])].map((seconds) => {
        const b = button('', `timer-${seconds}`)
        b.setAttribute('role', 'radio')
        b.setAttribute('aria-checked', String(seconds === view.timer_s))
        b.dataset.seconds = String(seconds)
        b.textContent = seconds == null ? 'Off' : clockText(seconds)
        return b
      })
    )

    const hint = $('hint')
    let text = ''
    if (lobby) {
      const timer =
        view.timer_s == null ? 'No turn timer.' : `Turn timer ${clockText(view.timer_s)}.`
      if (!leads) {
        text =
          view.leader == null
            ? timer
            : `<b>${esc(nameOf(view.leader))}</b> is the host and starts the game. ${timer}`
      }
    } else if (!form) {
      text = hintFor(view, p)
    }
    hint.hidden = !text
    if (hint.innerHTML !== text) hint.innerHTML = text

    const show = (id, on) => ($(id).hidden = !on)
    show('end-guessing', !lobby && p.mark)
    $('end-guessing').disabled = !p.turn || p.turn.guessed === 0
    $('end-guessing').title = $('end-guessing').disabled ? 'Make a guess first' : 'Pass the turn'
    show('view-board', lobby && over(view))
    show('view-teams', !lobby && over(view))
    show('randomize', lobby && leads)
    $('randomize').title = 'Shuffles the seated players into two teams'
    show('reset', lobby && leads)
    show('start', leads && !playing(view))
    $('start').textContent = over(view) ? 'New game' : 'Start game'
    $('start').disabled = missing(view).length > 0
    $('start').title = $('start').disabled ? 'Each team needs a spymaster and an operative' : ''

    show('end-game', leads && playing(view))
  }

  function drawCounts() {
    redraw($('clue-count'), sign(clueCount), () =>
      COUNTS.map((count) => {
        const b = button('', `count-${count}`)
        b.setAttribute('role', 'radio')
        b.setAttribute('aria-checked', String(count === clueCount))
        b.setAttribute('aria-label', count == null ? 'No limit' : `${count}`)
        b.title = count == null ? 'No limit' : count === 0 ? 'Zero: none of ours, no limit' : ''
        b.dataset.count = String(count)
        b.textContent = countText(count)
        return b
      })
    )
  }

  function drawSend() {
    $('clue-send').disabled = !$('clue-word').value.trim() || clueCount === undefined
  }

  // ── The side: the teams, then the log ─────────────────────────────────────

  function personChip(view, id, on) {
    const chip = el('span', 'cw-person')
    chip.title = nameOf(id)
    chip.classList.toggle('you', isYou(id))
    chip.classList.toggle('on', on)
    const face = el('span', 'cw-face-wrap')
    face.appendChild(model.avatarEl(id))
    if (same(view.leader, id)) {
      chip.title += ', host'
      face.appendChild(html('span', 'cw-crown', ICON.crown))
    }
    chip.append(face, el('span', 'cw-person-name', nameOf(id)))
    if (isYou(id)) {
      const x = button('cw-x', 'stand')
      x.dataset.stand = ''
      x.title = 'Leave your seat'
      x.setAttribute('aria-label', 'Leave your seat')
      x.innerHTML = ICON.close
      chip.appendChild(x)
    }
    return chip
  }

  // A free seat as a button. One the viewer may not take is shown shut, with the reason, and
  // sends nothing.
  function seatButton(className, key, team, role, text, why) {
    const b = button(className, key)
    const label = `Sit as ${TEAM[team]} ${role}`
    b.innerHTML = `${why ? ICON.lock : ICON.plus}<span></span>`
    b.lastChild.textContent = text
    if (why) {
      b.classList.add('barred')
      b.setAttribute('aria-disabled', 'true')
      b.setAttribute('aria-label', `${label}, not open to you. ${why}`)
      b.title = why
    } else {
      b.dataset.seat = `${team}:${role}`
      b.setAttribute('aria-label', label)
    }
    return b
  }

  function drawRoster(view, p) {
    const turn = p.turn
    const all = TEAMS.flatMap((t) => [view.teams[t].spymaster, ...view.teams[t].operatives])
    const signature = sign(
      view.teams,
      view.leader,
      model.you,
      view.you,
      turn?.team,
      turn?.phase,
      view.status
    )
    redraw($('roster'), signature + names(all.filter((id) => id != null)), () =>
      TEAMS.map((team) => {
        const t = view.teams[team]
        const active = turn?.team === team
        const box = el('section', `cw-team ${team}${active ? ' active' : ''}`)
        const head = html('header', 'cw-team-head', `${GLYPH[team]}<span>${TEAM[team]}</span>`)
        const state = over(view)
          ? view.status.winner === team
            ? 'Winner'
            : ''
          : active
            ? turn.phase === 'clue'
              ? 'Giving a clue'
              : 'Guessing'
            : ''
        head.appendChild(el('span', 'cw-team-state', state))

        // Why seats of this team are shut to the viewer, said once under them.
        const whys = new Set()
        const spy = el('div', 'cw-team-row spy')
        if (t.spymaster != null) {
          const chip = personChip(view, t.spymaster, active && turn.phase === 'clue')
          chip.insertBefore(el('span', 'cw-tag', 'Spymaster'), chip.children[2] ?? null)
          spy.appendChild(chip)
        } else if (!p.me) {
          const why = barred(view, team, 'spymaster')
          if (why) whys.add(why)
          spy.appendChild(
            seatButton(
              'cw-open',
              `open-${team}-spymaster`,
              team,
              'spymaster',
              'Sit as spymaster',
              why
            )
          )
        } else {
          spy.appendChild(el('span', 'cw-none', 'No spymaster'))
        }

        const ops = el('div', 'cw-team-row')
        for (const id of t.operatives) {
          ops.appendChild(personChip(view, id, active && turn.phase === 'guess'))
        }
        if (!p.me && t.operatives.length < OPERATIVE_SEATS) {
          const why = barred(view, team, 'operative')
          if (why) whys.add(why)
          ops.appendChild(
            seatButton('cw-open', `open-${team}-operative`, team, 'operative', 'Sit', why)
          )
        } else if (!t.operatives.length) {
          ops.appendChild(el('span', 'cw-none', 'No operatives'))
        }
        box.append(head, spy, ops)
        for (const why of whys) box.appendChild(el('p', 'cw-team-note', why))
        return box
      })
    )
  }

  function drawLog(view) {
    const log = view.game.log
    const isRunning = (t, n) => t.ended == null && n === log.length - 1 && playing(view)
    // The room names a turn's spymaster once the clue is given. Until then the running turn shows
    // whoever holds the seat now.
    const spyOf = (t, n) =>
      t.spymaster ?? (isRunning(t, n) ? view.teams[t.team].spymaster : null) ?? null
    const ids = log.flatMap((t, n) => [spyOf(t, n), ...t.guesses.map((g) => g.client)])
    const signature = sign(log, view.status.kind) + names(ids.filter((id) => id != null))
    const changed = redraw(logEl, signature, () =>
      log.map((t, n) => {
        const running = isRunning(t, n)
        const item = el('li', `cw-turn ${t.team}${running ? ' running' : ''}`)
        const clue = el('div', 'cw-turn-clue')
        const spy = spyOf(t, n)
        if (spy != null) {
          clue.append(avatar(spy), el('span', 'cw-turn-who', nameOf(spy)))
        } else if (running) {
          clue.appendChild(el('span', 'cw-turn-who', `${TEAM[t.team]}, no spymaster`))
        } else {
          // A turn that ran out before a clue was given. Who held the seat is not in the log.
          clue.appendChild(el('span', 'cw-turn-who', TEAM[t.team]))
        }
        if (t.clue) {
          const word = el(
            'span',
            `cw-turn-word${t.clue.word.length > 12 ? ' long' : ''}`,
            t.clue.word
          )
          word.appendChild(el('span', 'cw-turn-n', countText(t.clue.count)))
          clue.appendChild(word)
        } else {
          clue.appendChild(el('span', 'cw-turn-word none', running ? 'thinking' : 'no clue'))
        }
        item.appendChild(clue)
        if (t.guesses.length) {
          const picks = el('ul', 'cw-picks')
          for (const g of t.guesses) {
            const pick = el('li', 'cw-pick')
            pick.dataset.card = g.card
            pick.title = `${nameOf(g.client)} picked ${g.word}: ${KIND[g.kind]}`
            const chip = html('span', `cw-chip ${g.kind}`, GLYPH[g.kind])
            chip.appendChild(el('span', '', g.word))
            pick.append(avatar(g.client), el('span', 'cw-pick-who', nameOf(g.client)), chip)
            picks.appendChild(pick)
          }
          item.appendChild(picks)
        }
        const end = running ? (t.clue ? 'Guessing now' : '') : (ENDED[t.ended] ?? '')
        if (end) item.appendChild(el('p', 'cw-turn-end', end))
        return item
      })
    )
    if (changed) followLog()
  }

  // The log follows its newest line unless the viewer has scrolled up to read. Only a scroll
  // that moves up stops it, since the box changing height also opens a gap under the last line.
  let following = true
  let logTop = 0
  const followLog = () => {
    if (following) logEl.scrollTop = logEl.scrollHeight
    logTop = logEl.scrollTop
  }
  logEl.addEventListener('scroll', () => {
    const top = logEl.scrollTop
    if (logEl.scrollHeight - top - logEl.clientHeight < 24) following = true
    else if (top < logTop - 1) following = false
    logTop = top
  })
  new ResizeObserver(followLog).observe(logEl)

  // ── The lobby: two team panels with their seats ───────────────────────────

  function plate(view, id) {
    const box = el('div', 'cw-plate')
    box.classList.toggle('you', isYou(id))
    const name = el('span', 'cw-plate-name', nameOf(id))
    if (same(view.leader, id)) name.appendChild(el('small', '', 'Host'))
    box.append(model.avatarEl(id), name)
    const wins = view.wins?.[id] ?? 0
    if (wins > 0) {
      const w = html('span', 'cw-wins', `${ICON.trophy}<span>${wins}</span>`)
      w.title = `${wins} ${wins === 1 ? 'game' : 'games'} won`
      box.appendChild(w)
    }
    if (isYou(id)) {
      const leave = button('cw-btn', 'stand')
      leave.dataset.stand = ''
      leave.textContent = 'Leave'
      box.appendChild(leave)
    }
    return box
  }

  const emptyPlate = (view, team, role, n) =>
    seatButton(
      'cw-plate',
      `seat-${team}-${role}-${n}`,
      team,
      role,
      role === 'spymaster' ? 'Take the spymaster seat' : 'Join',
      barred(view, team, role)
    )

  function drawLobby(view) {
    const all = TEAMS.flatMap((t) => [view.teams[t].spymaster, ...view.teams[t].operatives])
    const signature = sign(view.teams, view.leader, model.you, view.you, view.wins)
    redraw($('panels'), signature + names(all.filter((id) => id != null)), () => {
      const panels = TEAMS.map((team) => {
        const t = view.teams[team]
        const panel = el('section', `cw-panel ${team}`)
        const head = html('header', 'cw-panel-head', `${GLYPH[team]}<h2>${TEAM[team]} team</h2>`)
        const seated = t.operatives.length + (t.spymaster != null ? 1 : 0)
        head.appendChild(el('span', 'cw-panel-n', `${seated}/${OPERATIVE_SEATS + 1}`))

        const spy = el('div', 'cw-group')
        spy.appendChild(
          html('h3', 'cw-label', 'Spymaster<small>sees the key, gives the clues</small>')
        )
        spy.appendChild(
          t.spymaster != null ? plate(view, t.spymaster) : emptyPlate(view, team, 'spymaster', 0)
        )

        const ops = el('div', 'cw-group')
        ops.appendChild(html('h3', 'cw-label', 'Operatives<small>guess the words</small>'))
        const slots = el('div', 'cw-slots')
        for (let i = 0; i < Math.max(OPERATIVE_SEATS, t.operatives.length); i++) {
          slots.appendChild(
            i < t.operatives.length
              ? plate(view, t.operatives[i])
              : emptyPlate(view, team, 'operative', i)
          )
        }
        ops.appendChild(slots)
        panel.append(head, spy, ops)
        return panel
      })
      return [panels[0], el('span', 'cw-vs', 'VS'), panels[1]]
    })

    const need = missing(view)
    const ready = $('ready')
    ready.classList.toggle('ok', !need.length)
    const text = need.length
      ? `Still needed: <b>${need.join('</b>, <b>')}</b>`
      : 'Both teams are ready'
    if (ready.innerHTML !== text) ready.innerHTML = text
  }

  // ── Who is in the room without a seat ─────────────────────────────────────

  // The most watchers shown, in the side and in the lobby. Past that the last place is a count.
  const WATCH_MAX = { board: 6, lobby: 8 }

  // The clients here now who hold no seat, the viewer first.
  function watchers(view) {
    const seated = TEAMS.flatMap((t) => [view.teams[t].spymaster, ...view.teams[t].operatives])
    const present = Array.isArray(model.present) ? model.present : []
    return present
      .filter((id) => id != null && !seated.some((s) => same(s, id)))
      .sort((a, b) => isYou(b) - isYou(a))
  }

  function watcherChip(view, id) {
    const chip = el('span', 'cw-person')
    chip.title = nameOf(id)
    chip.classList.toggle('you', isYou(id))
    const face = el('span', 'cw-face-wrap')
    face.appendChild(model.avatarEl(id))
    if (same(view.leader, id)) {
      chip.title += ', host'
      face.appendChild(html('span', 'cw-crown', ICON.crown))
    }
    chip.append(face, el('span', 'cw-person-name', nameOf(id)))
    return chip
  }

  function drawWatching(view, lobby) {
    const ids = watchers(view)
    const box = $(lobby ? 'watching-lobby' : 'watching')
    $(lobby ? 'watching' : 'watching-lobby').hidden = true
    box.hidden = !ids.length
    if (!ids.length) return
    const max = WATCH_MAX[lobby ? 'lobby' : 'board']
    const shown = ids.length > max ? ids.slice(0, max - 1) : ids
    redraw(box, sign(view.leader, model.you, ids.length) + names(shown), () => {
      const head = el('header', 'cw-watch-head')
      head.append(el('h2', 'cw-label', 'Watching'), el('span', 'cw-watch-n', String(ids.length)))
      const row = el('div', 'cw-watch-row')
      row.append(...shown.map((id) => watcherChip(view, id)))
      if (shown.length < ids.length) {
        row.appendChild(el('span', 'cw-person cw-watch-more', `+${ids.length - shown.length}`))
      }
      return [head, row]
    })
  }

  // ── The result ────────────────────────────────────────────────────────────

  function drawResult(view, fresh) {
    const sheet = $('result')
    const up = over(view) && mode(view) === 'board' && dismissed !== boardKey
    if (!up) {
      sheet.hidden = true
      drawn.delete($('result-team'))
      return
    }
    const { winner, reason } = view.status
    const t = view.teams[winner]
    const ids = [t.spymaster, ...t.operatives].filter((id) => id != null)
    const leads = same(view.leader, model.you)
    $('again').hidden = !leads
    $('again').disabled = missing(view).length > 0
    const signature = sign(boardKey, view.status) + names(ids)
    const drew = redraw($('result-team'), signature, () =>
      ids.map((id) => {
        const chip = el('span', 'cw-person')
        chip.classList.toggle('you', isYou(id))
        chip.append(model.avatarEl(id), el('span', 'cw-person-name', nameOf(id)))
        return chip
      })
    )
    if (!drew) return
    const mine = seatOf(view, model.you)?.team
    sheet.className = `cw-sheet cw-result ${winner}`
    $('result-emblem').innerHTML = GLYPH[winner]
    $('result-title').textContent = mine === winner ? 'Your team wins' : `${TEAM[winner]} wins`
    $('result-why').textContent =
      reason === 'assassin'
        ? `${TEAM[other(winner)]} picked the assassin.`
        : `Every ${TEAM[winner]} agent is found.`
    // Seen live, the sheet waits for the last faces to turn.
    const live = !fresh && prev?.status.kind === 'playing'
    sheet.classList.toggle('late', live)
    const bits = []
    for (let i = 0; live && i < 22; i++) {
      const bit = el('i')
      bit.style.setProperty('--cw-x', String((i * 53 + 7) % 100))
      bit.style.setProperty('--cw-d', ((i * 37) % 10) / 10)
      bits.push(bit)
    }
    $('confetti').replaceChildren(...bits)
    sheet.hidden = false
    if (document.hasFocus()) $('result-close').focus()
  }

  // ── One snapshot ──────────────────────────────────────────────────────────

  function draw() {
    const view = model.view
    const game = view.game
    const key = game ? game.cards.map((c) => c.word).join('|') : ''
    const fresh = prev == null
    if (key !== boardKey) {
      boardKey = key
      peeked.clear()
      showTeams = false
      waveUntil = 0
      if (prev?.game && game) prev = { ...prev, game: null }
    }
    if (playing(view)) showTeams = false

    const p = powers(view)
    const lobby = mode(view) === 'lobby'
    root.dataset.mode = lobby ? 'lobby' : 'board'
    const lit = over(view) ? view.status.winner : (p.turn?.team ?? null)
    root.dataset.glow = lobby || !lit ? 'both' : lit
    root.dataset.turn = lobby || !lit ? '' : lit
    $('lobby').hidden = !lobby

    clearTimeout(stallTimer)
    if (model.canAct) root.classList.remove('stalled')
    else stallTimer = setTimeout(() => root.classList.add('stalled'), STALL_MS)

    if (game) {
      for (const team of TEAMS) drawScore(view, team)
      drawBanner(view, p)
      drawGrid(view, p, fresh)
      drawRoster(view, p)
      drawLog(view)
    } else {
      grid.replaceChildren()
    }
    if (lobby) drawLobby(view)
    drawWatching(view, lobby)
    drawClock(view)
    drawDock(view, p)
    drawResult(view, fresh)
    prev = view
  }

  // ── What the viewer does ──────────────────────────────────────────────────

  grid.addEventListener('click', (event) => {
    const card = event.target.closest('.cw-card')
    if (!card || !model) return
    const i = Number(card.dataset.i)
    if (event.target.closest('.cw-cover')) {
      peeked.has(i) ? peeked.delete(i) : peeked.add(i)
      draw()
      return
    }
    if (event.target.closest('.cw-reveal')) {
      // A click with no pointer and no key behind it comes from assistive technology or a
      // script, and is meant. A mouse click is a hold let go too soon.
      if (event.detail === 0) act({ type: 'guess', card: i })
      return
    }
    const face = event.target.closest('.cw-face')
    if (face && !face.disabled) act({ type: 'mark', card: i })
  })

  // Reveal is held down, by the pointer or by Enter or Space. Let go early and nothing happens
  // but a nudge to hold.
  function startHold(button) {
    if (hold || !model?.canAct) return
    const i = Number(button.closest('.cw-card').dataset.i)
    button.classList.remove('nudge')
    button.classList.add('holding')
    const timer = setTimeout(() => {
      hold = null
      button.classList.remove('holding')
      wear(button, 'held', 700)
      act({ type: 'guess', card: i })
    }, HOLD_MS)
    hold = { i, button, timer }
  }
  function endHold(nudge) {
    if (!hold) return
    clearTimeout(hold.timer)
    const { button } = hold
    hold = null
    button.classList.remove('holding')
    if (nudge) wear(button, 'nudge', 1400)
  }
  const revealOf = (event) => event.target.closest?.('.cw-reveal')
  grid.addEventListener('pointerdown', (event) => {
    if (event.button === 0 && revealOf(event)) startHold(revealOf(event))
  })
  grid.addEventListener('pointerup', (event) => endHold(!!revealOf(event)))
  grid.addEventListener('pointercancel', () => endHold(false))
  grid.addEventListener('pointerout', (event) => {
    if (hold && revealOf(event) && !hold.button.contains(event.relatedTarget)) endHold(false)
  })
  grid.addEventListener('focusout', (event) => {
    if (revealOf(event)) endHold(false)
  })
  grid.addEventListener('keydown', (event) => {
    if ((event.key !== 'Enter' && event.key !== ' ') || !revealOf(event)) return
    // No click is to follow the key: the hold is the press.
    event.preventDefault()
    if (!event.repeat) startHold(revealOf(event))
  })
  grid.addEventListener('keyup', (event) => {
    if ((event.key !== 'Enter' && event.key !== ' ') || !revealOf(event)) return
    event.preventDefault()
    endHold(true)
  })

  // The arrow keys walk the grid, to whichever of a card's buttons can be pressed.
  grid.addEventListener('keydown', (event) => {
    const step = { ArrowLeft: -1, ArrowRight: 1, ArrowUp: -5, ArrowDown: 5 }[event.key]
    const card = event.target.closest('.cw-card')
    if (!step || !card) return
    let i = Number(card.dataset.i)
    for (;;) {
      const col = i % 5
      if ((step === -1 && col === 0) || (step === 1 && col === 4)) return
      i += step
      if (i < 0 || i >= grid.children.length) return
      const target = [...grid.children[i].querySelectorAll('.cw-face, .cw-cover')].find(
        (b) => !b.disabled && !b.hidden
      )
      if (target) {
        event.preventDefault()
        target.focus()
        return
      }
    }
  })

  // Seats, in the lobby panels and in the team list.
  for (const box of [$('panels'), $('roster')]) {
    box.addEventListener('click', (event) => {
      const seat = event.target.closest('[data-seat]')
      if (seat) {
        const [team, role] = seat.dataset.seat.split(':')
        return act({ type: 'sit', team, role })
      }
      if (event.target.closest('[data-stand]')) act({ type: 'stand' })
    })
  }

  $('timer-seg').addEventListener('click', (event) => {
    const b = event.target.closest('[data-seconds]')
    if (!b) return
    act({
      type: 'set_timer',
      seconds: b.dataset.seconds === 'null' ? null : Number(b.dataset.seconds)
    })
  })
  $('randomize').addEventListener('click', () => act({ type: 'randomize_teams' }))
  $('reset').addEventListener('click', () => act({ type: 'reset_teams' }))
  $('start').addEventListener('click', () => act({ type: 'start' }))
  $('again').addEventListener('click', () => act({ type: 'start' }))
  $('end-guessing').addEventListener('click', () => act({ type: 'end_guessing' }))

  // Ending a game for everyone takes a second press.
  const disarm = () => {
    clearTimeout(confirmTimer)
    $('end-game').classList.remove('armed')
    $('end-game').textContent = 'End game'
  }
  $('end-game').addEventListener('click', () => {
    if ($('end-game').classList.contains('armed')) {
      disarm()
      return act({ type: 'end_game' })
    }
    $('end-game').classList.add('armed')
    $('end-game').textContent = 'End it for everyone?'
    confirmTimer = setTimeout(disarm, CONFIRM_MS)
  })
  $('end-game').addEventListener('blur', disarm)

  $('clue-count').addEventListener('click', (event) => {
    const b = event.target.closest('[data-count]')
    if (!b) return
    clueCount = b.dataset.count === 'null' ? null : Number(b.dataset.count)
    drawCounts()
    drawSend()
  })
  $('clue-word').addEventListener('input', drawSend)
  // Not a form: the frame is sandboxed without allow-forms, so a submit would never fire.
  const sendClue = () => {
    const word = $('clue-word').value.trim()
    // Enter in the word box with no count picked yet goes to the counts.
    if (word && clueCount === undefined) return $('clue-count').querySelector('button')?.focus()
    if (!word) return
    act({ type: 'clue', word, count: clueCount })
  }
  $('clue-send').addEventListener('click', sendClue)
  $('clue-word').addEventListener('keydown', (event) => {
    if (event.key !== 'Enter' || event.isComposing) return
    event.preventDefault()
    sendClue()
  })

  // The teams panel over a finished board, and back.
  const flip = (teams) => () => {
    showTeams = teams
    dismissed = boardKey
    if (model) draw()
  }
  $('view-teams').addEventListener('click', flip(true))
  $('result-teams').addEventListener('click', flip(true))
  $('view-board').addEventListener('click', flip(false))
  $('result-close').addEventListener('click', flip(false))
  $('result').addEventListener('click', (event) => {
    if (event.target === $('result')) flip(false)()
  })

  // A pick in the log points at its card on the board.
  const spot = (event, on) => {
    const pick = event.target.closest?.('.cw-pick')
    if (pick) grid.children[Number(pick.dataset.card)]?.classList.toggle('spot', on)
  }
  logEl.addEventListener('mouseover', (event) => spot(event, true))
  logEl.addEventListener('mouseout', (event) => spot(event, false))

  // The rules.
  const rules = $('rules')
  function showRules(on) {
    if (on === !rules.hidden) return
    rules.hidden = !on
    if (on) {
      rulesFrom = document.activeElement
      $('rules-close').focus()
    } else {
      rulesFrom?.focus?.()
      rulesFrom = null
    }
  }
  $('help').addEventListener('click', () => showRules(rules.hidden))
  $('rules-close').addEventListener('click', () => showRules(false))
  rules.addEventListener('click', (event) => {
    if (event.target === rules) showRules(false)
  })
  // The sheet holds the keyboard while it is up.
  rules.addEventListener('keydown', (event) => {
    if (event.key !== 'Tab') return
    event.preventDefault()
    $('rules-close').focus()
  })
  addEventListener('keydown', (event) => {
    if (event.key !== 'Escape') return
    if (!rules.hidden) return showRules(false)
    if (peeked.size && model) {
      peeked.clear()
      draw()
    }
  })

  for (const kind of ['red', 'blue', 'bystander', 'assassin']) {
    const row = el('div')
    const dd = el('dd')
    dd.appendChild(el('b', '', KIND[kind]))
    dd.append(
      {
        red: 'Red finds these',
        blue: 'Blue finds these',
        bystander: 'Ends the turn',
        assassin: 'Ends the game'
      }[kind]
    )
    const dt = el('dt')
    dt.appendChild(html('span', `cw-swatch ${kind}`, EMBLEM[kind]))
    row.append(dt, dd)
    $('legend').appendChild(row)
  }
  drawCounts()

  window.codewordsUI = {
    // model: { view, you, present, canAct, clockOffsetMs, nameOf(id), avatarEl(id) }. present
    // is the ids of the clients connected now.
    render(next) {
      model = next
      if (!model?.view) return
      root.hidden = false
      draw()
    },
    // fn(action) with an action object of the wire contract.
    onIntent(fn) {
      emit = typeof fn === 'function' ? fn : () => {}
    }
  }
})()
