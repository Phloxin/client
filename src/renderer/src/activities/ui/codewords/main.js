// Codewords, a team word game for 4 to 10 players on the rules of Codenames. ui.js draws each
// snapshot and hands back what the viewer asked for. This sends it on, names the refusals, plays
// the sounds steps.js finds between snapshots and tells the shell while leaving would cost a seat.
/* global bridge, room, codewordsUI, cwsteps */
;(() => {
  room.rejections({
    not_leader: 'Only the host can do that',
    game_in_progress: 'Wait for the game to end',
    no_game: 'No game is being played',
    need_four_players: 'Each team needs a spymaster and an operative',
    seat_taken: 'That seat is taken',
    team_full: 'That team is full',
    already_seated: 'You cannot switch seats during a game',
    not_seated: 'Take a seat first',
    saw_key: 'You have seen the key this game',
    other_team: 'You are on the other team for this game',
    not_your_turn: 'Not your turn',
    bad_clue: 'A clue is one word, up to 32 letters',
    word_on_board: 'That word is on the board',
    bad_card: 'No such card',
    already_revealed: 'That card is already revealed',
    guess_first: 'Make a guess first',
    bad_timer: 'The timer must be 30 to 600 seconds',
    bad_action: 'The room did not understand that'
  })

  // The snapshot seen last.
  let prev = null
  // The next snapshot plays no sounds: the first one, and the first after a reconnect.
  let fresh = true

  codewordsUI.onIntent((action) => room.send(action))

  room.onRender(() => {
    if (!room.connected) fresh = true
    const view = room.view
    if (!view) return
    if (view !== prev) {
      if (!fresh) {
        for (const [name, delay] of cwsteps.sounds(prev, view)) {
          setTimeout(() => bridge.sound(name), delay)
        }
      }
      fresh = false
      prev = view
    }
    bridge.setBusy(cwsteps.busy(view, room.you))
    codewordsUI.render({
      view,
      you: room.you,
      present: room.clients,
      canAct: room.canAct(),
      clockOffsetMs: room.clockOffsetMs,
      nameOf: room.nameOf,
      avatarEl: room.avatarEl
    })
  })
})()
