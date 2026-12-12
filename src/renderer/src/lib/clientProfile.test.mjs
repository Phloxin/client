import assert from 'node:assert/strict'
import test from 'node:test'

import {
  CLEARS_IN_REFRESH_MS,
  CLEAR_AFTER_KEEP,
  CLEAR_AFTER_NEVER,
  JOIN_WATCH_TIMEOUT_MS,
  LAST_SEEN_REFRESH_MS,
  aboutCounter,
  channelLabel,
  clearAfterChoices,
  clearAfterSecs,
  clearsInText,
  deviceLabel,
  editableRoleIds,
  versionLine,
  formatMemberSince,
  lastSeenOf,
  lastSeenText,
  mainAction,
  memberForText,
  memberSinceMs,
  muteChip,
  pendingWatchStep,
  presenceLine,
  rightNowRows,
  showCallAction,
  statusCounter,
  statusPatch,
  timeLeft,
  voiceChannelOf,
  volumeLevel,
  withLine,
  withParticipants
} from './clientProfile.js'

// A snowflake for a moment in time, with arbitrary node and sequence bits.
const idAt = (iso, node = 5n, sequence = 77n) =>
  String(((BigInt(Date.parse(iso)) - 1704067200000n) << 22n) | (node << 12n) | sequence)

const LOUNGE = { id: 'lounge', name: 'Lounge' }
const ARCADE = { id: 'arcade', name: 'Arcade' }
const DM = { id: 'dm-juno', type: 'dm', participant_ids: ['me', 'juno'] }

const inVoice = (id, name, channelId, extra = {}) => ({
  id,
  name,
  channel_id: channelId,
  self_mute: false,
  self_deaf: false,
  server_mute: false,
  server_deaf: false,
  ...extra
})

const JUNO = inVoice('juno', 'Juno', 'lounge')
const ME = inVoice('me', 'Me', null)

const rowsFor = (overrides = {}) =>
  rightNowRows({
    client: JUNO,
    isSelf: false,
    selfId: 'me',
    selfChannelId: null,
    channels: [LOUNGE, ARCADE, DM],
    clients: [JUNO, ME],
    liveStreams: new Map(),
    rooms: [],
    roomTabs: new Set(),
    activityNameOf: (room) => ({ poker: 'Poker', chess: 'Chess' })[room.activity_id],
    ...overrides
  })

const kinds = (rows) => rows.map((r) => r.kind)

// ── Member since ────────────────────────────────────────────────────────────

test('an account id decodes to the moment it was minted', () => {
  assert.equal(
    memberSinceMs(idAt('2026-03-14T09:26:53.589Z')),
    Date.parse('2026-03-14T09:26:53.589Z')
  )
})

test('the node and sequence bits of an id do not move its date', () => {
  const at = '2026-10-26T18:00:00.000Z'
  assert.equal(memberSinceMs(idAt(at, 0n, 0n)), Date.parse(at))
  assert.equal(memberSinceMs(idAt(at, 1023n, 4095n)), Date.parse(at))
})

test('the first id of the epoch is 1 January 2024', () => {
  assert.equal(memberSinceMs('1'), Date.parse('2024-01-01T00:00:00.000Z'))
})

test('an id that is not a snowflake has no date', () => {
  for (const id of [undefined, null, '', 'abc', '12x', '0', '-5', 1.5, {}, NaN]) {
    assert.equal(memberSinceMs(id), null, String(id))
  }
})

test('a member-since date reads as day, short month, year', () => {
  const ms = Date.parse('2026-03-14T12:00:00Z')
  assert.equal(formatMemberSince(ms, { locale: 'en-GB', timeZone: 'UTC' }), '14 Mar 2026')
  assert.equal(
    formatMemberSince(Date.parse('2026-08-02T12:00:00Z'), { locale: 'en-GB', timeZone: 'UTC' }),
    '2 Aug 2026'
  )
})

test('time since joining counts days, then whole years and the days after', () => {
  const at = (y, m, d, h = 12) => new Date(y, m - 1, d, h).getTime()
  const joined = at(2025, 3, 14)
  assert.equal(memberForText(joined, at(2025, 3, 14, 23)), 'Today')
  assert.equal(memberForText(joined, at(2025, 3, 15, 1)), '1 day')
  assert.equal(memberForText(joined, at(2025, 4, 23)), '40 days')
  assert.equal(memberForText(joined, at(2026, 3, 13)), '364 days')
  assert.equal(memberForText(joined, at(2026, 3, 14)), '1 year')
  assert.equal(memberForText(joined, at(2026, 3, 26)), '1 year, 12 days')
  assert.equal(memberForText(joined, at(2028, 3, 15)), '3 years, 1 day')
})

test('time since joining has nothing to say without a date or before it', () => {
  assert.equal(memberForText(null), null)
  assert.equal(memberForText(2000, 1000), null)
})

test('a member-since date follows the locale it is given', () => {
  const ms = Date.parse('2026-03-14T12:00:00Z')
  assert.equal(formatMemberSince(ms, { locale: 'en-US', timeZone: 'UTC' }), 'Mar 14, 2026')
})

test('no date formats to nothing', () => {
  assert.equal(formatMemberSince(null), null)
})

// ── Presence line and version ───────────────────────────────────────────────

const online = (device, version) => ({ status: 'online', client_type: { device, version } })

test('the device kinds the page names', () => {
  assert.equal(deviceLabel(online('desktop')), 'Desktop')
  assert.equal(deviceLabel(online('mobile')), 'Mobile')
  assert.equal(deviceLabel(online('web')), 'Web')
  assert.equal(deviceLabel(online('Desktop')), 'Desktop')
})

test('an unknown or missing device has no label', () => {
  for (const device of [undefined, null, '', 'fridge', 'constructor', 3]) {
    assert.equal(deviceLabel(online(device)), null, String(device))
  }
  assert.equal(deviceLabel(undefined), null)
  assert.equal(deviceLabel({ status: 'online' }), null)
})

test('a presence line is the status alone, without the device', () => {
  assert.deepEqual(presenceLine(online('desktop')), { status: 'online', label: 'Online' })
  assert.deepEqual(presenceLine({ status: 'do_not_disturb', client_type: { device: 'web' } }), {
    status: 'do_not_disturb',
    label: 'Do Not Disturb'
  })
  assert.deepEqual(presenceLine({ status: 'away' }), { status: 'away', label: 'Away' })
})

test('an offline presence line is "Offline", whatever else the presence carries', () => {
  assert.equal(presenceLine(undefined).label, 'Offline')
  assert.equal(
    presenceLine({ status: 'offline', client_type: { device: 'desktop' } }).label,
    'Offline'
  )
  assert.equal(presenceLine({ status: 'nonsense' }).label, 'Offline')
})

test('our own offline status reads Invisible', () => {
  assert.equal(presenceLine({ status: 'offline' }, true).label, 'Invisible')
  assert.equal(presenceLine({ status: 'offline' }, false).label, 'Offline')
  assert.equal(presenceLine(online('desktop'), true).label, 'Online')
})

test('the version names the build and device of someone connected', () => {
  assert.equal(versionLine(online('desktop', '0.1.8')), '0.1.8 · Desktop')
  assert.equal(versionLine(online('desktop', '0.1.8 (Linux)')), '0.1.8 (Linux) · Desktop')
})

test('the version leaves an unknown device out', () => {
  assert.equal(versionLine(online(undefined, '0.1.8')), '0.1.8')
})

test('there is no version while offline or when none was reported', () => {
  assert.equal(versionLine(undefined), null)
  assert.equal(
    versionLine({ status: 'offline', client_type: { device: 'desktop', version: '0.1.8' } }),
    null
  )
  assert.equal(versionLine(online('desktop')), null)
  assert.equal(versionLine(online('desktop', '')), null)
})

test('there is no version for a connection that named no build', () => {
  assert.equal(versionLine(online('desktop', 'unknown')), null)
})

test('our own version shows while Invisible', () => {
  const invisible = { status: 'offline', client_type: { device: 'desktop', version: '0.1.8' } }
  assert.equal(versionLine(invisible, true, '0.1.8'), '0.1.8 · Desktop')
  assert.equal(versionLine(invisible, false), null)
})

test('our own version names this app’s build, not the one on presence', () => {
  const elsewhere = online('desktop', '0.1.7 (Windows)')
  assert.equal(versionLine(elsewhere, true, '0.1.8 (Linux)'), '0.1.8 (Linux) · Desktop')
  assert.equal(versionLine(elsewhere, false, '0.1.8 (Linux)'), '0.1.7 (Windows) · Desktop')
})

test('there is no version on our own profile while this app’s build is not known', () => {
  for (const appVersion of [undefined, null, '', 'unknown']) {
    assert.equal(
      versionLine(online('desktop', '0.1.8'), true, appVersion),
      null,
      String(appVersion)
    )
  }
})

// ── Last seen ───────────────────────────────────────────────────────────────

const MIN = 60_000
const HOUR = 60 * MIN
const DAY = 24 * HOUR
const NOW = Date.parse('2026-12-06T18:00:00Z')
const UK = { locale: 'en-GB', timeZone: 'UTC' }

const offlineSince = (lastSeen) => ({
  status: 'offline',
  last_seen: lastSeen,
  client_type: { device: 'desktop', version: 'unknown' }
})

test('someone offline was last seen when the server says', () => {
  assert.equal(lastSeenOf(offlineSince(NOW - HOUR)), NOW - HOUR)
})

test('someone the server has never seen, or knows nothing of, has no last seen', () => {
  assert.equal(lastSeenOf(offlineSince(null)), null)
  assert.equal(lastSeenOf(undefined), null)
})

test('someone online has no last seen', () => {
  assert.equal(lastSeenOf({ ...online('desktop', '0.1.8'), last_seen: null }), null)
})

test('our own profile never has a last seen, Invisible included', () => {
  assert.equal(lastSeenOf(offlineSince(NOW - HOUR), true), null)
})

test('seen under a minute ago is "just now"', () => {
  assert.equal(lastSeenText(NOW, NOW), 'Last seen just now')
  assert.equal(lastSeenText(NOW - (MIN - 1), NOW), 'Last seen just now')
})

test('a last seen ahead of our clock is "just now"', () => {
  assert.equal(lastSeenText(NOW + 5 * MIN, NOW), 'Last seen just now')
})

test('seen under an hour ago counts whole minutes', () => {
  assert.equal(lastSeenText(NOW - MIN, NOW), 'Last seen 1 min ago')
  assert.equal(lastSeenText(NOW - (2 * MIN - 1), NOW), 'Last seen 1 min ago')
  assert.equal(lastSeenText(NOW - (HOUR - 1), NOW), 'Last seen 59 min ago')
})

test('seen under a day ago counts whole hours', () => {
  assert.equal(lastSeenText(NOW - HOUR, NOW), 'Last seen 1 h ago')
  assert.equal(lastSeenText(NOW - (3 * HOUR + 59 * MIN), NOW), 'Last seen 3 h ago')
  assert.equal(lastSeenText(NOW - (DAY - 1), NOW), 'Last seen 23 h ago')
})

test('seen a day or more ago counts whole days, seven at most', () => {
  assert.equal(lastSeenText(NOW - DAY, NOW), 'Last seen 1 d ago')
  assert.equal(lastSeenText(NOW - (2 * DAY - 1), NOW), 'Last seen 1 d ago')
  assert.equal(lastSeenText(NOW - 7 * DAY, NOW), 'Last seen 7 d ago')
  assert.equal(lastSeenText(NOW - (8 * DAY - 1), NOW), 'Last seen 7 d ago')
})

test('seen eight days ago or longer is the day it was', () => {
  assert.equal(lastSeenText(NOW - 8 * DAY, NOW, UK), 'Last seen 28 Nov')
  assert.equal(lastSeenText(Date.parse('2026-11-12T09:30:00Z'), NOW, UK), 'Last seen 12 Nov')
})

test('a day in another year carries its year', () => {
  assert.equal(lastSeenText(Date.parse('2025-11-12T09:30:00Z'), NOW, UK), 'Last seen 12 Nov 2025')
})

test('the day someone was last seen follows the locale it is given', () => {
  const us = { locale: 'en-US', timeZone: 'UTC' }
  assert.equal(lastSeenText(Date.parse('2026-11-12T09:30:00Z'), NOW, us), 'Last seen Nov 12')
})

test('a shown last seen is reworded once a minute', () => {
  assert.equal(LAST_SEEN_REFRESH_MS, 60_000)
})

// ── A status message that clears itself ─────────────────────────────────────

test('time left under an hour is in minutes', () => {
  assert.equal(timeLeft(NOW + 48 * MIN, NOW), '48 min')
  assert.equal(timeLeft(NOW + 59 * MIN, NOW), '59 min')
})

test('time left is rounded to the nearest whole unit', () => {
  assert.equal(timeLeft(NOW + 30 * MIN - 2000, NOW), '30 min')
  assert.equal(timeLeft(NOW + 29 * MIN + 20_000, NOW), '29 min')
  assert.equal(timeLeft(NOW + 4 * HOUR - 2000, NOW), '4 h')
  assert.equal(timeLeft(NOW + 3 * HOUR + 20 * MIN, NOW), '3 h')
  assert.equal(timeLeft(NOW + 7 * DAY - 2000, NOW), '7 d')
  assert.equal(timeLeft(NOW + 2 * DAY + 6 * HOUR, NOW), '2 d')
})

test('time left is never less than a minute while there is any', () => {
  assert.equal(timeLeft(NOW + 1, NOW), '1 min')
  assert.equal(timeLeft(NOW + 20_000, NOW), '1 min')
})

test('minutes that round to an hour read as one, and hours that round to a day', () => {
  assert.equal(timeLeft(NOW + HOUR - 2000, NOW), '1 h')
  assert.equal(timeLeft(NOW + HOUR, NOW), '1 h')
  assert.equal(timeLeft(NOW + DAY - 2000, NOW), '1 d')
  assert.equal(timeLeft(NOW + DAY, NOW), '1 d')
})

test('time left from an hour up is in hours, and from a day up in days', () => {
  assert.equal(timeLeft(NOW + 23 * HOUR, NOW), '23 h')
  assert.equal(timeLeft(NOW + 3 * DAY, NOW), '3 d')
})

test('there is no time left without a time, or once it has passed', () => {
  assert.equal(timeLeft(null, NOW), null)
  assert.equal(timeLeft(undefined, NOW), null)
  assert.equal(timeLeft(NOW, NOW), null)
  assert.equal(timeLeft(NOW - MIN, NOW), null)
})

test('a status message that clears itself says in how long', () => {
  assert.equal(clearsInText(NOW + 48 * MIN, NOW), 'Clears in 48 min')
  assert.equal(clearsInText(NOW + 5 * HOUR, NOW), 'Clears in 5 h')
  assert.equal(clearsInText(NOW + 2 * DAY, NOW), 'Clears in 2 d')
})

test('a status message with no clear time, or one that has passed, says nothing', () => {
  assert.equal(clearsInText(null, NOW), null)
  assert.equal(clearsInText(NOW - 5000, NOW), null)
})

test('a shown "Clears in" is reworded every half minute', () => {
  assert.equal(CLEARS_IN_REFRESH_MS, 30_000)
})

// ── Setting a status message ────────────────────────────────────────────────

const labels = (choices) => choices.map((c) => c.label)

test('a status message without a clear time opens on "Don’t clear"', () => {
  const choices = clearAfterChoices(null, NOW)
  assert.deepEqual(labels(choices), [
    "Don't clear",
    '30 minutes',
    '1 hour',
    '4 hours',
    '1 day',
    '1 week'
  ])
  assert.equal(choices[0].value, CLEAR_AFTER_NEVER)
})

test('a status message with a clear time opens on keeping it, with the time left', () => {
  const choices = clearAfterChoices(NOW + 48 * MIN, NOW)
  assert.deepEqual(labels(choices), [
    'Keep (48 min)',
    "Don't clear",
    '30 minutes',
    '1 hour',
    '4 hours',
    '1 day',
    '1 week'
  ])
  assert.equal(choices[0].value, CLEAR_AFTER_KEEP)
})

test('a clear time that has passed is not offered to keep', () => {
  assert.equal(clearAfterChoices(NOW - 1000, NOW)[0].value, CLEAR_AFTER_NEVER)
})

test('every "Clear after" choice has its own value', () => {
  const values = clearAfterChoices(NOW + HOUR, NOW).map((c) => c.value)
  assert.equal(new Set(values).size, values.length)
})

const secsFor = (label) => {
  const { value } = clearAfterChoices(null, NOW).find((c) => c.label === label)
  return clearAfterSecs(value, null, NOW)
}

test('each length of time sends its seconds', () => {
  assert.equal(secsFor('30 minutes'), 1800)
  assert.equal(secsFor('1 hour'), 3600)
  assert.equal(secsFor('4 hours'), 14_400)
  assert.equal(secsFor('1 day'), 86_400)
  assert.equal(secsFor('1 week'), 604_800)
})

test('"Don’t clear" sends no seconds', () => {
  assert.equal(secsFor("Don't clear"), null)
  assert.equal(clearAfterSecs(CLEAR_AFTER_NEVER, NOW + HOUR, NOW), null)
})

test('keeping a clear time sends the whole seconds left until it', () => {
  assert.equal(clearAfterSecs(CLEAR_AFTER_KEEP, NOW + 48 * MIN, NOW), 2880)
  assert.equal(clearAfterSecs(CLEAR_AFTER_KEEP, NOW + 48 * MIN + 999, NOW), 2880)
  assert.equal(clearAfterSecs(CLEAR_AFTER_KEEP, NOW + 48 * MIN - 1, NOW), 2879)
})

test('keeping a clear time never sends under a minute', () => {
  assert.equal(clearAfterSecs(CLEAR_AFTER_KEEP, NOW + 59_999, NOW), 60)
  assert.equal(clearAfterSecs(CLEAR_AFTER_KEEP, NOW + 5000, NOW), 60)
  assert.equal(clearAfterSecs(CLEAR_AFTER_KEEP, NOW - 5000, NOW), 60)
})

test('keeping a clear time never sends more than the week the server allows', () => {
  assert.equal(clearAfterSecs(CLEAR_AFTER_KEEP, NOW + 7 * DAY + 5 * MIN, NOW), 604_800)
})

const patchFor = (overrides = {}) =>
  statusPatch({
    text: 'Back at nine',
    choice: CLEAR_AFTER_NEVER,
    openedOn: CLEAR_AFTER_NEVER,
    message: null,
    expiresAt: null,
    now: NOW,
    ...overrides
  })

test('a new status message is sent on its own when it is not to clear', () => {
  assert.deepEqual(patchFor(), { status_message: 'Back at nine' })
})

test('a status message is sent trimmed', () => {
  assert.deepEqual(patchFor({ text: '  Back at nine \n' }), { status_message: 'Back at nine' })
})

test('a status message set to clear carries the seconds', () => {
  assert.deepEqual(patchFor({ choice: '1h' }), {
    status_message: 'Back at nine',
    status_clear_after_secs: 3600
  })
})

test('the same message with the choice the editor opened on sends nothing', () => {
  assert.equal(patchFor({ message: 'Back at nine' }), null)
  assert.equal(
    patchFor({
      message: 'Back at nine',
      expiresAt: NOW + HOUR,
      choice: CLEAR_AFTER_KEEP,
      openedOn: CLEAR_AFTER_KEEP
    }),
    null
  )
})

test('the same message with another clear time is sent again with it', () => {
  assert.deepEqual(patchFor({ message: 'Back at nine', choice: '30m' }), {
    status_message: 'Back at nine',
    status_clear_after_secs: 1800
  })
})

test('the same message set not to clear any more is sent without seconds', () => {
  assert.deepEqual(
    patchFor({
      message: 'Back at nine',
      expiresAt: NOW + HOUR,
      choice: CLEAR_AFTER_NEVER,
      openedOn: CLEAR_AFTER_KEEP
    }),
    { status_message: 'Back at nine' }
  )
})

test('a changed message that keeps its clear time carries the seconds left', () => {
  assert.deepEqual(
    patchFor({
      text: 'Back at ten',
      message: 'Back at nine',
      expiresAt: NOW + 48 * MIN,
      choice: CLEAR_AFTER_KEEP,
      openedOn: CLEAR_AFTER_KEEP
    }),
    { status_message: 'Back at ten', status_clear_after_secs: 2880 }
  )
})

test('an emptied box clears the message and sends no seconds, whatever the choice', () => {
  for (const text of ['', '   ', '\n']) {
    assert.deepEqual(patchFor({ text, message: 'Back at nine', choice: '1h' }), {
      status_message: null
    })
  }
})

test('an emptied box with no message set sends nothing', () => {
  assert.equal(patchFor({ text: '  ', choice: '1h' }), null)
})

test('the status counter counts trimmed code points against the 128-char limit', () => {
  assert.deepEqual(statusCounter('  🦦  🦦 '), { count: 4, over: false, label: '4 / 128' })
  assert.equal(statusCounter('🦦'.repeat(128)).over, false)
  assert.deepEqual(statusCounter('🦦'.repeat(129)), {
    count: 129,
    over: true,
    label: '129 / 128'
  })
})

// ── About me ────────────────────────────────────────────────────────────────

test('the About me count reads "n / limit"', () => {
  assert.deepEqual(aboutCounter('Backend and voice tinkerer.', 500), {
    count: 27,
    over: false,
    label: '27 / 500'
  })
  assert.equal(aboutCounter('', 500).label, '0 / 500')
})

test('the About me count is in code points, so an emoji is one', () => {
  assert.equal(aboutCounter('🦦🦦', 500).count, 2)
  assert.equal(aboutCounter('a🦦b', 500).count, 3)
})

test('the About me count leaves out what the server trims and keeps line breaks', () => {
  assert.equal(aboutCounter('  hello \n', 500).count, 5)
  assert.equal(aboutCounter('one\n\ntwo', 500).count, 8)
})

test('an About me at the limit fits and one past it is over', () => {
  assert.equal(aboutCounter('x'.repeat(500), 500).over, false)
  assert.deepEqual(aboutCounter('x'.repeat(501), 500), {
    count: 501,
    over: true,
    label: '501 / 500'
  })
})

test('an About me of emoji is measured against the limit in code points', () => {
  assert.equal(aboutCounter('🦦'.repeat(500), 500).over, false)
  assert.equal(aboutCounter('🦦'.repeat(501), 500).over, true)
})

test('the About me count follows the limit it is given', () => {
  assert.deepEqual(aboutCounter('hello', 4), { count: 5, over: true, label: '5 / 4' })
})

// ── Channel names ───────────────────────────────────────────────────────────

test('a channel goes by its name and a DM by its other participants', () => {
  const clients = [JUNO, ME]
  assert.equal(channelLabel(LOUNGE, 'me', clients), 'Lounge')
  assert.equal(channelLabel(DM, 'me', clients), 'Juno')
  assert.equal(channelLabel({ id: 'nameless' }, 'me', clients), 'Channel')
})

// ── Voice ───────────────────────────────────────────────────────────────────

test('their voice channel is the one from the viewer’s list', () => {
  assert.equal(voiceChannelOf(JUNO, [ARCADE, LOUNGE]), LOUNGE)
})

test('a voice channel the viewer cannot see is not found', () => {
  assert.equal(voiceChannelOf(JUNO, [ARCADE]), null)
  assert.equal(voiceChannelOf(JUNO, []), null)
})

test('someone outside voice has no voice channel', () => {
  assert.equal(voiceChannelOf(ME, [LOUNGE]), null)
  assert.equal(voiceChannelOf(undefined, [LOUNGE]), null)
})

test('alone in a channel there is no "With" line', () => {
  assert.equal(withLine(JUNO, [JUNO, ME], 'me'), null)
})

test('one or two others in the channel are named', () => {
  const brisk = inVoice('b', 'Brisk', 'lounge')
  const otter = inVoice('o', 'Otter', 'lounge')
  assert.equal(withLine(JUNO, [JUNO, brisk], 'me'), 'With Brisk')
  assert.equal(withLine(JUNO, [JUNO, otter, brisk], 'me'), 'With Brisk and Otter')
})

test('more than two others are two names and a count', () => {
  const others = ['Otter', 'Brisk', 'Wren', 'Ash'].map((name) => inVoice(name, name, 'lounge'))
  assert.equal(withLine(JUNO, [JUNO, ...others.slice(0, 3)], 'me'), 'With Brisk, Otter and 1 other')
  assert.equal(withLine(JUNO, [JUNO, ...others], 'me'), 'With Ash, Brisk and 2 others')
})

test('the viewer is "you" and comes first', () => {
  const me = inVoice('me', 'Zed', 'lounge')
  const brisk = inVoice('b', 'Brisk', 'lounge')
  const otter = inVoice('o', 'Otter', 'lounge')
  assert.equal(withLine(JUNO, [JUNO, me], 'me'), 'With you')
  assert.equal(withLine(JUNO, [JUNO, brisk, me], 'me'), 'With you and Brisk')
  assert.equal(withLine(JUNO, [JUNO, brisk, otter, me], 'me'), 'With you, Brisk and 1 other')
})

test('people in other channels are not "with" them', () => {
  const elsewhere = inVoice('b', 'Brisk', 'arcade')
  assert.equal(withLine(JUNO, [JUNO, elsewhere, ME], 'me'), null)
})

test('someone without a name is still counted', () => {
  assert.equal(withLine(JUNO, [JUNO, inVoice('x', undefined, 'lounge')], 'me'), 'With Unknown')
})

test('withParticipants keeps ids and splits named people from overflow', () => {
  const me = inVoice('me', 'Zed', 'lounge')
  const brisk = inVoice('b', 'Brisk', 'lounge')
  const otter = inVoice('o', 'Otter', 'lounge')
  const wren = inVoice('w', 'Wren', 'lounge')
  assert.deepEqual(withParticipants(JUNO, [JUNO, wren, otter, brisk, me], 'me'), {
    named: [
      { id: 'me', self: true, name: 'you' },
      { id: 'b', self: false, name: 'Brisk' }
    ],
    rest: [
      { id: 'o', self: false, name: 'Otter' },
      { id: 'w', self: false, name: 'Wren' }
    ]
  })
  assert.equal(withParticipants(JUNO, [JUNO], 'me'), null)
})

test('no chip for someone who can talk and hear', () => {
  assert.equal(muteChip(JUNO), null)
})

test('the mute chip names each state', () => {
  assert.deepEqual(muteChip({ self_mute: true }), { kind: 'self_mute', label: 'Muted' })
  assert.deepEqual(muteChip({ self_deaf: true }), { kind: 'self_deaf', label: 'Deafened' })
  assert.deepEqual(muteChip({ server_mute: true }), {
    kind: 'server_mute',
    label: 'Muted by a moderator'
  })
  assert.deepEqual(muteChip({ server_deaf: true }), {
    kind: 'server_deaf',
    label: 'Deafened by a moderator'
  })
})

test('a moderator’s mute outranks everything else on the chip', () => {
  const all = { server_mute: true, server_deaf: true, self_deaf: true, self_mute: true }
  assert.equal(muteChip(all).kind, 'server_mute')
})

test('a moderator’s deafen outranks what they set themselves', () => {
  assert.equal(
    muteChip({ server_deaf: true, self_deaf: true, self_mute: true }).kind,
    'server_deaf'
  )
})

test('deafened outranks muted', () => {
  assert.equal(muteChip({ self_deaf: true, self_mute: true }).kind, 'self_deaf')
})

// ── Main action ─────────────────────────────────────────────────────────────

const actionFor = (overrides = {}) =>
  mainAction({
    client: JUNO,
    channels: [LOUNGE, ARCADE, DM],
    clients: [JUNO, ME],
    selfId: 'me',
    selfChannelId: null,
    ...overrides
  })

test('the main action joins the channel they are in voice in', () => {
  assert.deepEqual(actionFor(), {
    kind: 'join',
    channelId: 'lounge',
    isDm: false,
    label: 'Join Lounge'
  })
})

test('the main action still joins from another channel', () => {
  assert.equal(actionFor({ selfChannelId: 'arcade' }).kind, 'join')
})

test('the main action is Message when the viewer is already in their channel', () => {
  assert.deepEqual(actionFor({ selfChannelId: 'lounge' }), { kind: 'message' })
})

test('the main action is Message when they are not in voice', () => {
  assert.deepEqual(actionFor({ client: inVoice('juno', 'Juno', null) }), { kind: 'message' })
})

test('the main action is Message when the viewer cannot see their channel', () => {
  assert.deepEqual(actionFor({ channels: [ARCADE] }), { kind: 'message' })
})

test('the main action for a DM call is "Join call", not the DM’s name', () => {
  assert.deepEqual(actionFor({ client: inVoice('juno', 'Juno', 'dm-juno') }), {
    kind: 'join',
    channelId: 'dm-juno',
    isDm: true,
    label: 'Join call'
  })
})

test('the Call button hides only while they are in our 1:1 DM call', () => {
  const groupDm = { id: 'dm-group', type: 'dm', participant_ids: ['me', 'juno', 'brisk'] }
  const callFor = (overrides = {}) =>
    showCallAction({
      client: JUNO,
      channels: [LOUNGE, ARCADE, DM, groupDm],
      selfId: 'me',
      selfChannelId: null,
      ...overrides
    })

  assert.equal(callFor(), true)
  assert.equal(callFor({ client: inVoice('juno', 'Juno', null) }), true)
  assert.equal(callFor({ client: inVoice('juno', 'Juno', 'dm-juno') }), false)
  assert.equal(
    callFor({ client: inVoice('juno', 'Juno', 'dm-juno'), selfChannelId: 'dm-juno' }),
    false
  )
  assert.equal(callFor({ client: inVoice('juno', 'Juno', 'dm-group') }), true)
  assert.equal(
    callFor({ client: inVoice('juno', 'Juno', 'dm-group'), selfChannelId: 'dm-group' }),
    true
  )
})

// ── Right now ───────────────────────────────────────────────────────────────

test('nothing happening leaves no rows', () => {
  assert.deepEqual(rowsFor({ client: inVoice('juno', 'Juno', null) }), [])
  assert.deepEqual(rowsFor({ client: undefined }), [])
})

test('the voice row names the channel, who they are with and their mute state', () => {
  const juno = inVoice('juno', 'Juno', 'lounge', { self_mute: true })
  const brisk = inVoice('b', 'Brisk', 'lounge')
  const [voice] = rowsFor({ client: juno, clients: [juno, brisk, ME] })
  assert.deepEqual(voice, {
    kind: 'voice',
    key: 'voice',
    call: false,
    channelId: 'lounge',
    channelName: 'Lounge',
    title: 'In voice · Lounge',
    detail: 'With Brisk',
    participants: {
      named: [{ id: 'b', self: false, name: 'Brisk' }],
      rest: []
    },
    chip: { kind: 'self_mute', label: 'Muted' }
  })
})

test('a DM call reads as a call with the DM’s name', () => {
  const juno = inVoice('juno', 'Juno', 'dm-juno')
  const [voice] = rowsFor({ client: juno, clients: [juno, ME] })
  assert.equal(voice.call, true)
  assert.equal(voice.title, 'In a call · Juno')
  assert.equal(voice.detail, null)
})

test('the viewer’s volume for them comes with the voice row, last', () => {
  assert.deepEqual(kinds(rowsFor()), ['voice', 'volume'])
})

test('a voice channel the viewer cannot see leaves no voice row and no volume row', () => {
  assert.deepEqual(rowsFor({ channels: [ARCADE] }), [])
})

test('our own profile has the voice row without a volume row', () => {
  const me = inVoice('me', 'Me', 'lounge')
  const rows = rowsFor({ client: me, isSelf: true, selfChannelId: 'lounge', clients: [me, JUNO] })
  assert.deepEqual(kinds(rows), ['voice'])
  assert.equal(rows[0].detail, 'With Juno')
})

test('a live screen share in the viewer’s channel offers Watch', () => {
  const rows = rowsFor({ selfChannelId: 'lounge', liveStreams: new Map([['lounge', ['juno']]]) })
  assert.deepEqual(rows[1], {
    kind: 'stream',
    key: 'stream',
    channelId: 'lounge',
    channelName: 'Lounge',
    title: 'Sharing their screen',
    detail: 'Live in Lounge',
    action: { kind: 'watch', label: 'Watch' }
  })
})

test('a live screen share in another channel offers to join and watch', () => {
  for (const selfChannelId of [null, 'arcade']) {
    const rows = rowsFor({ selfChannelId, liveStreams: new Map([['lounge', ['juno']]]) })
    assert.deepEqual(rows[1].action, {
      kind: 'join-watch',
      label: 'Join and watch',
      channelId: 'lounge'
    })
  }
})

test('someone else’s screen share is not theirs', () => {
  const rows = rowsFor({ liveStreams: new Map([['lounge', ['brisk']]]) })
  assert.deepEqual(kinds(rows), ['voice', 'volume'])
})

test('a screen share in a channel the viewer cannot see has no row', () => {
  const rows = rowsFor({ channels: [ARCADE], liveStreams: new Map([['lounge', ['juno']]]) })
  assert.deepEqual(rows, [])
})

test('our own screen share offers Open while we are in that channel', () => {
  const me = inVoice('me', 'Me', 'lounge')
  const rows = rowsFor({
    client: me,
    isSelf: true,
    selfChannelId: 'lounge',
    clients: [me],
    liveStreams: new Map([['lounge', ['me']]])
  })
  assert.deepEqual(kinds(rows), ['voice', 'stream'])
  assert.equal(rows[1].title, 'Sharing your screen')
  assert.deepEqual(rows[1].action, { kind: 'watch', label: 'Open' })
})

test('our own screen share has no jump button when not in that channel', () => {
  const me = inVoice('me', 'Me', null)
  const rows = rowsFor({
    client: me,
    isSelf: true,
    selfChannelId: null,
    clients: [me],
    liveStreams: new Map([['lounge', ['me']]])
  })
  assert.equal(rows[0].action, null)
})

const POKER = {
  id: 'r1',
  channel_id: 'lounge',
  activity_id: 'poker',
  clients: ['juno'],
  opened_at: 20
}
const CHESS = {
  id: 'r2',
  channel_id: 'arcade',
  activity_id: 'chess',
  clients: ['juno'],
  opened_at: 10
}

test('an activity room they are in is a row with the server’s name for it', () => {
  const rows = rowsFor({ client: inVoice('juno', 'Juno', null), rooms: [POKER] })
  assert.deepEqual(rows, [
    {
      kind: 'activity',
      key: 'activity:r1',
      roomId: 'r1',
      activityId: 'poker',
      channelId: 'lounge',
      channelName: 'Lounge',
      title: 'Poker',
      detail: 'Activity in Lounge',
      action: { kind: 'room', label: 'Join' }
    }
  ])
})

test('a room’s own detail replaces the channel line', () => {
  const [row] = rowsFor({
    client: inVoice('juno', 'Juno', null),
    rooms: [{ ...POKER, detail: 'Final table' }]
  })
  assert.equal(row.detail, 'Final table')
  assert.equal(row.channelId, null)
  assert.equal(row.channelName, null)
})

test('an empty room detail falls back to the channel line', () => {
  const [row] = rowsFor({
    client: inVoice('juno', 'Juno', null),
    rooms: [{ ...POKER, detail: '' }]
  })
  assert.equal(row.detail, 'Activity in Lounge')
})

test('a room the viewer already has a tab for offers Open', () => {
  const [row] = rowsFor({
    client: inVoice('juno', 'Juno', null),
    rooms: [POKER],
    roomTabs: new Set(['r1'])
  })
  assert.deepEqual(row.action, { kind: 'room', label: 'Open' })
})

test('rooms they are not in have no row', () => {
  const rows = rowsFor({
    client: inVoice('juno', 'Juno', null),
    rooms: [{ ...POKER, clients: ['brisk', 'me'] }]
  })
  assert.deepEqual(rows, [])
})

test('room members are matched whether ids arrive as strings or numbers', () => {
  const rows = rowsFor({
    client: inVoice('42', 'Juno', null),
    rooms: [{ ...POKER, clients: [42] }]
  })
  assert.equal(rows.length, 1)
})

test('several rooms are listed oldest first', () => {
  const rows = rowsFor({ client: inVoice('juno', 'Juno', null), rooms: [POKER, CHESS] })
  assert.deepEqual(
    rows.map((r) => r.title),
    ['Chess', 'Poker']
  )
})

test('a room in a channel the viewer cannot see has no row', () => {
  const rows = rowsFor({
    client: inVoice('juno', 'Juno', null),
    channels: [LOUNGE],
    rooms: [CHESS]
  })
  assert.deepEqual(rows, [])
})

test('an activity the catalog does not name goes by its id', () => {
  const [row] = rowsFor({
    client: inVoice('juno', 'Juno', null),
    rooms: [POKER],
    activityNameOf: undefined
  })
  assert.equal(row.title, 'poker')
})

test('our own activity rooms offer Open when the tab is open and Join otherwise', () => {
  const me = inVoice('me', 'Me', null)
  const openRows = rowsFor({
    client: me,
    isSelf: true,
    clients: [me],
    rooms: [{ ...POKER, clients: ['me'] }],
    roomTabs: new Set(['r1'])
  })
  assert.equal(openRows.length, 1)
  assert.deepEqual(openRows[0].action, { kind: 'room', label: 'Open' })

  const closedRows = rowsFor({
    client: me,
    isSelf: true,
    clients: [me],
    rooms: [{ ...POKER, clients: ['me'] }],
    roomTabs: new Set()
  })
  assert.deepEqual(closedRows[0].action, { kind: 'room', label: 'Join' })
})

test('the rows keep their order: voice, screen share, activities, volume', () => {
  const rows = rowsFor({
    liveStreams: new Map([['lounge', ['juno']]]),
    rooms: [POKER, CHESS]
  })
  assert.deepEqual(kinds(rows), ['voice', 'stream', 'activity', 'activity', 'volume'])
})

test('a screen share and activities without a visible voice channel carry no volume row', () => {
  const rows = rowsFor({
    client: inVoice('juno', 'Juno', null),
    liveStreams: new Map([['lounge', ['juno']]]),
    rooms: [POKER]
  })
  assert.deepEqual(kinds(rows), ['stream', 'activity'])
})

// ── Volume glyph ────────────────────────────────────────────────────────────

test('the volume glyph follows the level', () => {
  assert.equal(volumeLevel(0, false), 'off')
  assert.equal(volumeLevel(1, false), 'low')
  assert.equal(volumeLevel(49, false), 'low')
  assert.equal(volumeLevel(50, false), 'mid')
  assert.equal(volumeLevel(99, false), 'mid')
  assert.equal(volumeLevel(100, false), 'full')
  assert.equal(volumeLevel(200, false), 'full')
})

test('a muted volume shows the off glyph at any level', () => {
  assert.equal(volumeLevel(100, true), 'off')
  assert.equal(volumeLevel(30, true), 'off')
})

// ── Watching after a join ───────────────────────────────────────────────────

const PENDING = { channelId: 'lounge', clientId: 'juno' }
const SCREEN_TILE = { clientId: 'juno', source: 'screen', tileId: 'juno:screen' }
const CAMERA_TILE = { clientId: 'juno', source: 'camera', tileId: 'juno:camera' }

const stepFor = (overrides = {}) =>
  pendingWatchStep(PENDING, {
    sessionChannelId: 'lounge',
    connectedChannelId: 'lounge',
    liveStreams: new Map([['lounge', ['juno']]]),
    streams: [SCREEN_TILE],
    ...overrides
  })

test('a watch waiting on a join gives up after fifteen seconds', () => {
  assert.equal(JOIN_WATCH_TIMEOUT_MS, 15_000)
})

test('a pending watch focuses the screen tile once the viewer is in the channel', () => {
  assert.deepEqual(stepFor(), { tileId: 'juno:screen' })
})

test('a pending watch waits while the tile has not arrived', () => {
  assert.equal(stepFor({ streams: [] }), 'wait')
  assert.equal(stepFor({ streams: [{ ...SCREEN_TILE, clientId: 'brisk' }] }), 'wait')
})

test('a pending watch does not settle for their camera', () => {
  assert.equal(stepFor({ streams: [CAMERA_TILE] }), 'wait')
  assert.deepEqual(stepFor({ streams: [CAMERA_TILE, SCREEN_TILE] }), { tileId: 'juno:screen' })
})

test('a pending watch waits until the layout has the channel’s Streams tab', () => {
  assert.equal(stepFor({ connectedChannelId: null }), 'wait')
  assert.equal(stepFor({ connectedChannelId: 'arcade' }), 'wait')
})

test('a pending watch is dropped when the viewer heads for another channel', () => {
  assert.equal(stepFor({ sessionChannelId: 'arcade' }), 'drop')
})

test('a pending watch is dropped when the join fails or the viewer leaves voice', () => {
  assert.equal(stepFor({ sessionChannelId: null }), 'drop')
})

test('a pending watch is dropped when the stream ends', () => {
  assert.equal(stepFor({ liveStreams: new Map() }), 'drop')
  assert.equal(stepFor({ liveStreams: new Map([['lounge', ['brisk']]]) }), 'drop')
  assert.equal(stepFor({ liveStreams: new Map([['arcade', ['juno']]]) }), 'drop')
})

const MOD = { id: '2', name: 'Moderator', position: 50 }
const ADMIN = { id: '3', name: 'Administrator', position: 100 }
const OWNER = { id: '4', name: 'Owner', position: 150 }
const HELPER = { id: '900', name: 'Helper', position: 10 }
const SERVER_ROLES = [MOD, ADMIN, OWNER, HELPER]

const holding = (id, ...roles) => ({ id, role_ids: roles.map((r) => r.id) })
const editable = (viewer, client, canManageRoles = true) =>
  [...editableRoleIds({ viewer, client, roles: SERVER_ROLES, canManageRoles })].sort()

test('roles cannot be edited without the permission to manage them', () => {
  assert.deepEqual(editable(holding('me', ADMIN), holding('juno'), false), [])
})

test('the roles under the viewer’s own rank can be edited on someone they outrank', () => {
  assert.deepEqual(editable(holding('me', ADMIN), holding('juno', MOD)), ['2', '900'])
  assert.deepEqual(editable(holding('me', OWNER, ADMIN), holding('juno', ADMIN)), ['2', '3', '900'])
})

test('the Owner role is never editable, whoever is looking', () => {
  assert.equal(editable(holding('me', OWNER), holding('juno')).includes('4'), false)
})

test('no role can be edited on someone of the same or a higher rank', () => {
  assert.deepEqual(editable(holding('me', ADMIN), holding('juno', ADMIN)), [])
  assert.deepEqual(editable(holding('me', MOD), holding('juno', OWNER)), [])
})

test('the viewer’s own roles under their rank can be edited', () => {
  assert.deepEqual(editable(holding('me', ADMIN, MOD), holding('me', ADMIN, MOD)), ['2', '900'])
})

test('someone holding no role outranks nobody and no role', () => {
  assert.deepEqual(editable(holding('me'), holding('juno')), [])
})
