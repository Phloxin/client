// What the profile page shows for one person, decided from the roster, the
// viewer's channel list, presence, the live stream directory and the open
// activity rooms. Pure, so the rules are unit-testable without a renderer.

import { dmDisplayName, dmOthers } from './dm.js'
import { codePointLength } from './messageLength.js'
import { STATUS_MESSAGE_MAX, statusLabel, statusOf } from './presence.js'

// Account ids are snowflakes minted at registration: one unused bit, 41 bits of
// milliseconds since 2024-01-01T00:00:00Z, then 10 node bits and 12 sequence
// bits. They cross the wire as strings.
const ID_EPOCH_MS = 1704067200000n
const ID_TIMESTAMP_SHIFT = 22n

// When the account was registered, in ms since the Unix epoch. Null for an id
// that is not a snowflake.
export function memberSinceMs(id) {
  if (typeof id !== 'string' && typeof id !== 'bigint' && !Number.isInteger(id)) return null
  let value
  try {
    value = BigInt(id)
  } catch {
    return null
  }
  if (value <= 0n) return null
  return Number((value >> ID_TIMESTAMP_SHIFT) + ID_EPOCH_MS)
}

// A registration date as "14 Mar 2026", in the viewer's locale and time zone
// unless others are given.
export function formatMemberSince(ms, { locale, timeZone } = {}) {
  if (ms == null) return null
  return new Intl.DateTimeFormat(locale, {
    day: 'numeric',
    month: 'short',
    year: 'numeric',
    timeZone
  }).format(ms)
}

// How long ago a registration was, as "1 year, 12 days", "3 years", "40 days"
// or "Today". Years are whole anniversaries on the calendar in the viewer's
// time zone; the days are those since the last one. Null for no date, or a
// date still ahead of `now`.
export function memberForText(ms, now = Date.now()) {
  if (ms == null || now < ms) return null
  const joined = new Date(ms)
  const today = new Date(now)
  let years = today.getFullYear() - joined.getFullYear()
  const anniversary = (y) => new Date(y, joined.getMonth(), joined.getDate())
  if (anniversary(joined.getFullYear() + years) > today) years -= 1
  const last = anniversary(joined.getFullYear() + years)
  const midnight = new Date(today.getFullYear(), today.getMonth(), today.getDate())
  // Rounded, so a daylight-saving hour between the two does not drop a day.
  const days = Math.max(0, Math.round((midnight - last) / (24 * 60 * 60 * 1000)))
  const parts = []
  if (years > 0) parts.push(`${years} ${years === 1 ? 'year' : 'years'}`)
  if (days > 0) parts.push(`${days} ${days === 1 ? 'day' : 'days'}`)
  return parts.length ? parts.join(', ') : 'Today'
}

const DEVICE_LABELS = { desktop: 'Desktop', mobile: 'Mobile', web: 'Web' }

// The kind of device a presence was announced from, or null when the server
// names none we know.
export function deviceLabel(presence) {
  const device = presence?.client_type?.device
  if (typeof device !== 'string') return null
  const key = device.toLowerCase()
  return Object.hasOwn(DEVICE_LABELS, key) ? DEVICE_LABELS[key] : null
}

// Whether the page treats them as connected. Someone showing as offline is
// not, whatever else their presence carries. We are always connected on our own
// profile, Invisible included.
const showsConnected = (presence, isSelf) => isSelf || statusOf(presence) !== 'offline'

// The line under the name: the status alone. Our own profile draws it as a
// control.
export function presenceLine(presence, isSelf = false) {
  const status = statusOf(presence)
  return { status, label: statusLabel(status, isSelf) }
}

const MINUTE_MS = 60_000
const HOUR_MS = 60 * MINUTE_MS
const DAY_MS = 24 * HOUR_MS

// When someone offline was last visibly online, in ms since the Unix epoch. The
// server names it only while they are offline, and not at all for someone it
// has never seen. Never on our own profile: we are here.
export function lastSeenOf(presence, isSelf = false) {
  if (isSelf) return null
  return presence?.last_seen ?? null
}

// How often a shown "Last seen" is reworded.
export const LAST_SEEN_REFRESH_MS = MINUTE_MS

// The most days worded as "N d ago". Longer ago than that is a date.
const LAST_SEEN_MAX_DAYS = 7

// "Last seen 3 h ago", after "Offline" on the presence line: "just now" under a
// minute, then whole minutes, hours and days as far as "7 d ago", and after
// that the day it was ("12 Nov"), in the viewer's locale and time zone unless
// others are given. A day in another year carries its year, or it would read as
// this year's. A moment ahead of our clock reads as "just now".
export function lastSeenText(ms, now, { locale, timeZone } = {}) {
  const elapsed = now - ms
  if (elapsed < MINUTE_MS) return 'Last seen just now'
  if (elapsed < HOUR_MS) return `Last seen ${Math.floor(elapsed / MINUTE_MS)} min ago`
  if (elapsed < DAY_MS) return `Last seen ${Math.floor(elapsed / HOUR_MS)} h ago`
  const days = Math.floor(elapsed / DAY_MS)
  if (days <= LAST_SEEN_MAX_DAYS) return `Last seen ${days} d ago`
  const yearOf = new Intl.DateTimeFormat('en', { year: 'numeric', timeZone })
  const date = new Intl.DateTimeFormat(locale, {
    day: 'numeric',
    month: 'short',
    year: yearOf.format(ms) === yearOf.format(now) ? undefined : 'numeric',
    timeZone
  })
  return `Last seen ${date.format(ms)}`
}

// What the server reports for a connection that named no build.
const UNKNOWN_VERSION = 'unknown'

// "0.1.8 (Linux) · Desktop": the Pylon build they are connected with. Null
// while they are offline or the version is not known. On our own profile the
// build is this app's (`appVersion`, the label it identified with) rather than
// the one on presence, which is one per user and not per device.
export function versionLine(presence, isSelf = false, appVersion = null) {
  if (!showsConnected(presence, isSelf)) return null
  const version = isSelf ? appVersion : presence?.client_type?.version
  if (typeof version !== 'string' || version === '' || version === UNKNOWN_VERSION) return null
  const device = deviceLabel(presence)
  return device ? `${version} · ${device}` : version
}

// How long until a moment, in the largest unit it fills: "48 min", "3 h", "2 d".
// Rounded to the nearest whole one and never less than a minute. Null when
// there is no such moment or it has passed.
export function timeLeft(untilMs, now) {
  if (untilMs == null) return null
  const left = untilMs - now
  if (left <= 0) return null
  const minutes = Math.max(1, Math.round(left / MINUTE_MS))
  if (minutes < 60) return `${minutes} min`
  const hours = Math.round(left / HOUR_MS)
  if (hours < 24) return `${hours} h`
  return `${Math.round(left / DAY_MS)} d`
}

// How often a shown "Clears in" is reworded.
export const CLEARS_IN_REFRESH_MS = 30_000

// "Clears in 48 min", beside a status message that clears itself at
// `expiresAt` (ms since the Unix epoch). Null when it has no such time, or the
// time has passed and the server is about to clear it.
export function clearsInText(expiresAt, now) {
  const left = timeLeft(expiresAt, now)
  return left ? `Clears in ${left}` : null
}

// How long the server lets a status message last before it clears itself, in
// seconds.
const CLEAR_AFTER_MIN_SECS = 60
const CLEAR_AFTER_MAX_SECS = 7 * 24 * 60 * 60

// The two "Clear after" choices that are not a length of time: no clear time,
// and the one the message already has.
export const CLEAR_AFTER_NEVER = 'never'
export const CLEAR_AFTER_KEEP = 'keep'

const CLEAR_AFTER_TIMES = [
  { value: '30m', label: '30 minutes', secs: 30 * 60 },
  { value: '1h', label: '1 hour', secs: 60 * 60 },
  { value: '4h', label: '4 hours', secs: 4 * 60 * 60 },
  { value: '1d', label: '1 day', secs: 24 * 60 * 60 },
  { value: '1w', label: '1 week', secs: 7 * 24 * 60 * 60 }
]

// The "Clear after" choices of the status editor, as { value, label }; the
// first is the one it opens on. A message that is already set to clear at
// `expiresAt` gets "Keep (48 min)" in front, so that changing its text alone
// leaves its clear time where it is.
export function clearAfterChoices(expiresAt, now) {
  const choices = [
    { value: CLEAR_AFTER_NEVER, label: "Don't clear" },
    ...CLEAR_AFTER_TIMES.map(({ value, label }) => ({ value, label }))
  ]
  const left = timeLeft(expiresAt, now)
  return left ? [{ value: CLEAR_AFTER_KEEP, label: `Keep (${left})` }, ...choices] : choices
}

// What a "Clear after" choice sends as status_clear_after_secs. Null sends
// none, which leaves the message up until it is changed. Keeping a clear time
// sends the whole seconds left until it: the server takes a length of time, not
// a moment, and only one inside its bounds.
export function clearAfterSecs(choice, expiresAt, now) {
  if (choice === CLEAR_AFTER_KEEP) {
    const left = Math.floor((expiresAt - now) / 1000)
    return Math.min(CLEAR_AFTER_MAX_SECS, Math.max(CLEAR_AFTER_MIN_SECS, left))
  }
  return CLEAR_AFTER_TIMES.find((time) => time.value === choice)?.secs ?? null
}

// The presence update that saves the status editor: `text` as typed and the
// "Clear after" `choice`, against the `message` and `expiresAt` presence has
// now. Null when there is nothing to send: the same message with the choice the
// editor opened on (`openedOn`). An emptied box clears the message, since the
// server rejects a blank one, and a cleared message takes no clear time.
export function statusPatch({ text, choice, openedOn, message = null, expiresAt = null, now }) {
  const next = text.trim() || null
  if (next === null) return message === null ? null : { status_message: null }
  if (next === message && choice === openedOn) return null
  const secs = clearAfterSecs(choice, expiresAt, now)
  return secs === null
    ? { status_message: next }
    : { status_message: next, status_clear_after_secs: secs }
}

// The count under an editor ("252 / 500"), measured as the server measures the
// text: trimmed at both ends, in Unicode code points, so an emoji is one.
// `over` is a text the server would reject as too long.
export function aboutCounter(text, limit) {
  const count = codePointLength(text.trim())
  return { count, over: count > limit, label: `${count} / ${limit}` }
}

export function statusCounter(text, limit = STATUS_MESSAGE_MAX) {
  return aboutCounter(text, limit)
}

// A channel's name as the page words it: a DM goes by its other participants.
export function channelLabel(channel, selfId, clients = []) {
  if (channel?.type !== 'dm') return channel?.name ?? 'Channel'
  return dmDisplayName(channel, selfId, (id) => clients.find((c) => c.id === id)?.name)
}

// The channel they are in voice in, when it is in the viewer's channel list.
// Null otherwise: a channel the viewer cannot see is never named, so nothing
// about their being in voice is shown either.
export function voiceChannelOf(client, channels = []) {
  if (client?.channel_id == null) return null
  return channels.find((c) => c.id === client.channel_id) ?? null
}

// Names listed before the rest become "and N others".
const MAX_WITH_NAMES = 2

// Who else is in their channel, split into the first few named people and any
// overflow. The viewer reads as "you" and comes first, the rest follow by name.
// Null when they are alone.
export function withParticipants(client, clients = [], selfId) {
  if (client?.channel_id == null) return null
  const others = clients
    .filter((c) => c.channel_id === client.channel_id && c.id !== client.id)
    .map((c) => ({
      id: c.id,
      self: c.id === selfId,
      name: c.id === selfId ? 'you' : c.name || 'Unknown'
    }))
    .sort((a, b) => Number(b.self) - Number(a.self) || a.name.localeCompare(b.name))
  if (!others.length) return null
  return {
    named: others.slice(0, MAX_WITH_NAMES),
    rest: others.slice(MAX_WITH_NAMES)
  }
}

// Who else is in their channel: "With Brisk", "With Brisk and Otter", "With
// Brisk, Otter and 2 others". The viewer reads as "you" and comes first, the
// rest follow by name. Null when they are alone.
export function withLine(client, clients = [], selfId) {
  const people = withParticipants(client, clients, selfId)
  if (!people) return null
  const names = people.named.map((p) => p.name)
  if (!people.rest.length) return `With ${names.join(' and ')}`
  const count = people.rest.length
  return `With ${names.join(', ')} and ${count} ${count === 1 ? 'other' : 'others'}`
}

// The chip on the voice row. A moderator's hold outranks what they set
// themselves, and deafened says more than muted. Null when they can talk and
// hear.
export function muteChip(client) {
  if (client?.server_mute) return { kind: 'server_mute', label: 'Muted by a moderator' }
  if (client?.server_deaf) return { kind: 'server_deaf', label: 'Deafened by a moderator' }
  if (client?.self_deaf) return { kind: 'self_deaf', label: 'Deafened' }
  if (client?.self_mute) return { kind: 'self_mute', label: 'Muted' }
  return null
}

// The accent button on someone else's profile: join them where they are in
// voice, when the viewer can see that channel and is not in it already.
// Otherwise message them. A DM's call is named for the people in it, which on
// one of their own profiles would read as "Join <them>", so it is just a call.
export function mainAction({ client, channels = [], clients = [], selfId, selfChannelId = null }) {
  const channel = voiceChannelOf(client, channels)
  if (!channel || channel.id === selfChannelId) return { kind: 'message' }
  const isDm = channel.type === 'dm'
  return {
    kind: 'join',
    channelId: channel.id,
    isDm,
    label: isDm ? 'Join call' : `Join ${channelLabel(channel, selfId, clients)}`
  }
}

// Whether the secondary "Call" button adds anything beside the main action.
// Hidden only while they are in our 1:1 DM's call: Call would open that same
// call, which the main button already joins (or we are in it). A group DM call
// stays callable, since Call rings them alone, not the group.
export function showCallAction({ client, channels = [], selfId }) {
  const channel = voiceChannelOf(client, channels)
  if (channel?.type !== 'dm') return true
  const others = dmOthers(channel, selfId)
  return !(others.length === 1 && String(others[0].id) === String(client.id))
}

// The channel they are sharing their screen in, from the live stream directory
// (channel id -> owner ids), when it is in the viewer's channel list.
function streamChannelOf(client, channels, liveStreams) {
  for (const [channelId, owners] of liveStreams ?? []) {
    if (!owners?.includes(client.id)) continue
    return channels.find((c) => c.id === channelId) ?? null
  }
  return null
}

const roomDetail = (room) =>
  typeof room.detail === 'string' && room.detail !== '' ? room.detail : null

// The "Right now" rows, in the order they are drawn: voice, screen share, one
// per activity room they are in (oldest first), then the viewer's volume for
// them. Empty when there is nothing to show, which hides the section.
//
// Own-profile stream and activity rows offer a jump back to the active tab or
// tile; there is no volume row for ourselves. The volume row only comes with
// the voice row.
export function rightNowRows({
  client,
  isSelf = false,
  selfId,
  selfChannelId = null,
  channels = [],
  clients = [],
  liveStreams,
  rooms = [],
  roomTabs,
  activityNameOf
}) {
  if (!client) return []
  const rows = []
  const nameOf = (channel) => channelLabel(channel, selfId, clients)

  const voice = voiceChannelOf(client, channels)
  if (voice) {
    const dm = voice.type === 'dm'
    const channelName = nameOf(voice)
    const participants = withParticipants(client, clients, selfId)
    rows.push({
      kind: 'voice',
      key: 'voice',
      call: dm,
      channelId: voice.id,
      channelName,
      title: dm ? `In a call · ${channelName}` : `In voice · ${channelName}`,
      detail: withLine(client, clients, selfId),
      participants,
      chip: muteChip(client)
    })
  }

  const stream = streamChannelOf(client, channels, liveStreams)
  if (stream) {
    const inChannel = stream.id === selfChannelId
    const channelName = nameOf(stream)
    rows.push({
      kind: 'stream',
      key: 'stream',
      channelId: stream.id,
      channelName,
      title: isSelf ? 'Sharing your screen' : 'Sharing their screen',
      detail: `Live in ${channelName}`,
      action: isSelf
        ? inChannel
          ? { kind: 'watch', label: 'Open' }
          : null
        : inChannel
          ? { kind: 'watch', label: 'Watch' }
          : { kind: 'join-watch', label: 'Join and watch', channelId: stream.id }
    })
  }

  const theirRooms = rooms
    .filter((room) => (room.clients ?? []).some((id) => String(id) === String(client.id)))
    .sort((a, b) => (a.opened_at ?? 0) - (b.opened_at ?? 0))
  for (const room of theirRooms) {
    const channel = channels.find((c) => c.id === room.channel_id)
    if (!channel) continue
    const channelName = nameOf(channel)
    const customDetail = roomDetail(room)
    rows.push({
      kind: 'activity',
      key: `activity:${room.id}`,
      roomId: room.id,
      activityId: room.activity_id,
      channelId: customDetail ? null : channel.id,
      channelName: customDetail ? null : channelName,
      title: activityNameOf?.(room) ?? room.activity_id ?? '',
      detail: customDetail ?? `Activity in ${channelName}`,
      action: { kind: 'room', label: roomTabs?.has(room.id) ? 'Open' : 'Join' }
    })
  }

  if (voice && !isSelf) rows.push({ kind: 'volume', key: 'volume' })
  return rows
}

// The server's built-in Owner role. It is handed out by the server alone.
const OWNER_ROLE_ID = '4'

// The highest position among the roles someone holds. Everyone holds the
// implicit default role, at position 0.
const rankOf = (client, roles) =>
  roles.reduce(
    (rank, r) =>
      (client?.role_ids || []).some((id) => String(id) === String(r.id))
        ? Math.max(rank, r.position ?? 0)
        : rank,
    0
  )

// The ids of the roles the viewer may give to or take from `client`, as the
// server decides it: only roles ranked under the viewer's own highest, never
// Owner, and on someone else only when the viewer outranks them. `roles` is the
// server's list without the default role. The server has the last word; this
// keeps the page from offering what it would refuse.
export function editableRoleIds({ viewer, client, roles = [], canManageRoles = false }) {
  const none = new Set()
  if (!canManageRoles || !viewer || !client) return none
  const rank = rankOf(viewer, roles)
  if (String(viewer.id) !== String(client.id) && rank <= rankOf(client, roles)) return none
  return new Set(
    roles.filter((r) => String(r.id) !== OWNER_ROLE_ID && (r.position ?? 0) < rank).map((r) => r.id)
  )
}

// Which speaker glyph a volume control shows for a percentage and a mute flag.
export function volumeLevel(value, muted) {
  if (muted || value === 0) return 'off'
  if (value < 50) return 'low'
  return value <= 99 ? 'mid' : 'full'
}

// How long a watch asked for from outside the stream's channel waits for the
// join to land and the tile to appear.
export const JOIN_WATCH_TIMEOUT_MS = 15_000

// What a watch that is waiting on a join does next. `pending` is { channelId,
// clientId }; `sessionChannelId` is where the voice session is or is heading,
// `connectedChannelId` the channel whose Streams tab the layout has, and
// `streams` the session's video tiles.
//   'drop'       the session is not heading there (another channel was joined,
//                or the join failed), or the stream ended
//   'wait'       still joining, or the tile has not arrived
//   { tileId }   the tile to focus
export function pendingWatchStep(
  pending,
  { sessionChannelId = null, connectedChannelId = null, liveStreams, streams = [] }
) {
  if (sessionChannelId !== pending.channelId) return 'drop'
  if (!liveStreams?.get(pending.channelId)?.includes(pending.clientId)) return 'drop'
  if (connectedChannelId !== pending.channelId) return 'wait'
  const tile = streams.find((s) => s.clientId === pending.clientId && s.source === 'screen')
  return tile ? { tileId: tile.tileId } : 'wait'
}
