// #region ─── Imports ───────────────────────────────────────────────
import {
  useState,
  useEffect,
  useRef,
  useCallback,
  useMemo,
  useReducer,
  useSyncExternalStore
} from 'react'
import { motion, AnimatePresence } from 'motion/react'
import { useAnimationCategory, useSettings } from '../context/SettingsContext'
import { overlayPop, scrimFade } from '../lib/motionPresets'
import './Main.css'
import '../App.css'
import { useAuth } from '../context/AuthContext'
import { ClientActionsProvider } from '../context/ClientActionsContext'
import { VoiceSessionProvider } from '../context/VoiceSessionContext'
import { SELF_SPEAKING, useVoiceSessionOwner } from '../lib/useVoiceSessionOwner'
import SideBar from '../components/SideBar'
import VideoGrid from '../components/VideoGrid'
import ChatPanel from '../components/ChatPanel'
import ClientSummary from '../components/ClientSummary'
import ChannelSummary from '../components/ChannelSummary'
import ServerTraffic from '../components/ServerTraffic'
import ServerSummary from '../components/ServerSummary'
import TitleBar from '../components/TitleBar'
import ConnectionOverlay from '../components/ConnectionOverlay'
import Toast from '../components/Toast'
import UpdatePrompt from '../components/UpdatePrompt'
import StreamDebugPanel from '../components/StreamDebugPanel'
import RolesGroupsMenu from '../components/RolesGroupsMenu'
import BanListMenu from '../components/BanListMenu'
import ServerAdminMenu from '../components/ServerAdminMenu'
import FileBrowser from '../components/FileBrowser'
import ImageViewer from '../components/ImageViewer'
import FileViewer from '../components/FileViewer'
import ScreenSourcePicker from '../components/ScreenSourcePicker'
import IdleAnimation from '../components/IdleAnimation'
import { DmCallBarSlot } from '../components/DmCallBar'
import ConfirmDialog from '../components/ConfirmDialog'
import IncomingCallOverlay from '../components/IncomingCallOverlay'
import PaneLayout from '../components/PaneLayout'
import ActivityView, { ActivityEndDialog, ActivityLeaveDialog } from '../components/ActivityView'
import ActivityHostLayer from '../components/ActivityHostLayer'
import Settings from './Settings'
import {
  applyReadyStreams,
  applyStreamEvent,
  eventSocketClosed,
  getAllStreamAudioState,
  notifyEventsSessionRestored,
  receiveEventSocketError,
  receiveStreamReply,
  receiveVoiceTicket,
  restartVoiceSession,
  setEventSocketSender,
  setMicMuted,
  setSelfScreenPreviewSeen,
  setSoundMuted,
  setVoiceServerHooks,
  setStreamAudioState,
  setVideoStreamRoles,
  setWatchedProducers,
  startStreamDebugStats,
  subscribeLiveStreams,
  subscribeStreamAudio,
  subscribeStreamViewers,
  setTalkingWhileMutedHandler
} from '../lib/soup'
import { resolveStreamFocus } from '../lib/streamView'
import { newlyFailedTileIds, preferredTileOf } from '../lib/streamTiles'
import { JOIN_WATCH_TIMEOUT_MS, pendingWatchStep } from '../lib/clientProfile'
import { selfScreenTileSeen, selfScreenTileWatched } from '../lib/selfPreviewPlayback'
import { usePreviewWindow } from '../lib/useSelfPreviewWindow'
import { playUiSound, isToastEnabled, setSoundsDeafened } from '../lib/sounds'
import { setWaitingCount, waitingCount } from '../lib/attention'
import {
  closeOsNotification,
  notifyOs,
  onOsNotificationActivate,
  setOsNotifyDnd,
  setOsNotifyServer
} from '../lib/osNotifications'
import {
  channelPopupKeys,
  groupDmName,
  messagePopup,
  rememberNotified
} from '../lib/osNotifyEvents'
import {
  CONNECTION_LOST_TITLE,
  callBody,
  callTitle,
  channelJoinTitle,
  connectionLostBody,
  removedTitle,
  roleTitle,
  streamStartedTitle
} from '../lib/notificationText'
import {
  setServerHost,
  apiBase,
  eventSocketUrl,
  assetUrl,
  throwIfError,
  ROOMS_PROTOCOL_VERSION
} from '../lib/serverConfig'
import { validateMessage, statusOf } from '../lib/presence'
import { useAutoIdle } from '../lib/useAutoIdle'
import { useLatestHandlers } from '../lib/useLatestHandlers'
import { authFetch, getFreshToken, setOnSessionExpired, setOnUpdateRequired } from '../lib/auth'
import {
  CloseAction,
  CloseCode,
  REQUEST_VOICE_TICKET_OP,
  classifyClose,
  isEndOfGoneStream
} from '../lib/soup/protocol'
import { httpFetch, jsonInit } from '../lib/http'
import { getServerLimits, setServerLimits, previewKind } from '../lib/attachments'
import { clearDraft, setDraftScope } from '../lib/drafts'
import { isCallMessage } from '../lib/callMessages'
import { activityAlertText, isActivityMessage } from '../lib/activities/cards'
import * as pollApi from '../lib/polls/api'
import { addOptionErrorText, pollLimits } from '../lib/polls/draft'
import {
  applyViewerState,
  isPollComment,
  isPollMessage,
  keepNewerPolls,
  markPollClosed,
  mergePoll,
  messageKindFromApi,
  messagePollFromApi,
  patchPoll,
  pollFromApi,
  rememberPoll,
  withHeldPoll,
  withoutAnswer
} from '../lib/polls/model'
import { clearPendingPoll, setPendingPollScope } from '../lib/polls/pending'
import { pollActionErrorText, pollAlertText, pollSendErrorText } from '../lib/polls/text'
import { serverNow } from '../lib/serverClock'
import {
  channelRoomsDeleted,
  findRoom,
  roomClosed,
  roomOpened,
  roomUpdated,
  roomsFromReady,
  roomsInChannel
} from '../lib/activities/rooms'
import { endRoom, listActivities, openRoom, roomTicket } from '../lib/activities/api'
import { activitySessions } from '../lib/activities/sessionStore'
import { WATCH_TOGETHER, addVideo } from '../lib/activities/watchTogether'
import { dmDisplayName, dmOthers, inCallText } from '../lib/dm'
import {
  callBarEntries,
  callStartedAt,
  dmCallState,
  leavingText,
  voiceSwitchText
} from '../lib/dmCall'
import {
  createdFold,
  deletedFold,
  foldChannels,
  foldPending,
  isChannelUnread,
  mergeChannelUpserts,
  newerMessageId
} from '../lib/channelCursor'
import {
  appendLive,
  applyAroundPage,
  applyLatestPage,
  applyNewerPage,
  applyOlderPage,
  dropWindow,
  EMPTY_CHAT_FEED,
  failLoad,
  isFullPage,
  newestIdIn,
  oldestIdIn,
  PAGE_SIZE,
  startLoad,
  windowOf
} from '../lib/messageWindow'
import {
  caughtUpChats,
  heldChats,
  nextMarkers,
  withMarkerSeen,
  withoutMarker,
  withPanelAtBottom
} from '../lib/unreadMarker'
import {
  applyReady,
  applyRingEnded,
  applyRinging,
  expire,
  isMissedRing,
  settleOutgoing,
  startOutgoing
} from '../lib/rings'
import {
  isDmMoveFirstHalf,
  isVoiceRecoveryReady,
  nextVoiceRebuildKind,
  selfChannelChime
} from '../lib/voiceRecoveryState'
import { EVERYONE_ROLE_ID, permBit, toBits, viewChannelOverride } from '../lib/permissions'
import { formatResetCode, parseInviteInput } from '../lib/invite'
import {
  activePane,
  activeTab,
  canReopen,
  canSplit,
  createLayout,
  cycleTarget,
  isGroupTab,
  isHomeTab,
  visibleChannelRefs,
  splitFits,
  tabAtIndex,
  tabKey,
  tabsReducer,
  toPersisted
} from '../lib/tabs'
import { useAppShortcuts } from '../lib/useAppShortcuts'
import {
  IconActivity,
  IconArrowBackUp,
  IconArrowBarToRight,
  IconBan,
  IconDeviceGamepad2,
  IconVolume,
  IconDoorExit,
  IconExternalLink,
  IconFiles,
  IconInfoCircle,
  IconLayoutColumns,
  IconLayoutRows,
  IconPlayerStop,
  IconMessage,
  IconPhoneOff,
  IconPin,
  IconPinnedOff,
  IconServer,
  IconSettings,
  IconSquareX,
  IconUser,
  IconUsersGroup,
  IconVideo,
  IconX
} from '@tabler/icons-react'

// #endregion

// #region ─── Constants and timing ──────────────────────────────────
const MAX_LOG_ENTRIES = 500
// Rounds of catching up after a load that reaches the present (see
// catchUpToPresent).
const CATCH_UP_ROUNDS = 3
// Used until op 15 names the server's interval.
const DEFAULT_HEARTBEAT_INTERVAL_MS = 10000
const RECONNECT_BASE_DELAY_MS = 1000
const RECONNECT_MAX_DELAY_MS = 30000
// Nonces for event-socket requests. The server echoes one on the reply or op 0
// error for that request, so an error names what it answers. Soup's stream
// requests use their own prefix.
let eventNonceCounter = 0
const nextNonce = () => `c-${++eventNonceCounter}`

// Event-socket 4002 (AuthFailed) closes in a row, each answered by a token
// refresh, before we give up on the session.
const MAX_EVENT_AUTH_FAILURES = 2
const TYPING_DURATION_MS = 10000

// Grace period after (re)connecting or changing channels during which streams
// already in view are adopted silently (no chime / "started a stream" toast).
// Sized to cover the gap between the events socket reporting healthy and the
// voice socket re-consuming streams after a reconnect.
const STREAM_BASELINE_MS = 2000

// Permission bits (u64, mirroring the server's Permissions bitflags). Held as
// BigInt because ADMINISTRATOR is 1<<62, well past JS's safe-integer range.
const PERM_MUTE_MEMBERS = 1n << 9n
const PERM_KICK_MEMBERS = 1n << 10n
const PERM_BAN_MEMBERS = 1n << 11n
const PERM_MANAGE_MESSAGES = 1n << 3n
const PERM_MANAGE_CHANNELS = 1n << 5n
const PERM_MANAGE_ROLES = 1n << 12n
const PERM_CREATE_INVITES = 1n << 19n
const PERM_CREATE_ACTIVITY = permBit('CREATE_ACTIVITY')
const PERM_CREATE_POLLS = permBit('CREATE_POLLS')
const PERM_ADMINISTRATOR = 1n << 62n

// The toast for a refused room open, by error code; anything else shows the server's message.
const ROOM_OPEN_ERRORS = new Map([
  ['rate_limited', "You're opening activities too fast"],
  ['too_many_rooms', 'This channel already has the most activities it can have open'],
  ['missing_permission', "You can't start activities here"]
])
// The poll changes a chat can ask for (handlePollAction), each answering with the poll.
const POLL_REQUESTS = {
  vote: (channelId, messageId, { answerId }) => pollApi.vote(channelId, messageId, answerId),
  unvote: (channelId, messageId, { answerId }) => pollApi.unvote(channelId, messageId, answerId),
  add: (channelId, messageId, option) => pollApi.addOption(channelId, messageId, option),
  remove: (channelId, messageId, { answerId }) =>
    pollApi.removeOption(channelId, messageId, answerId),
  close: (channelId, messageId) => pollApi.closePoll(channelId, messageId)
}
// The tab actions that can take a room's last tab with them.
const CLOSE_ACTIONS = new Set(['close', 'closeOthers', 'closeToRight', 'closePane'])

// #endregion

// #region ─── Module helpers (pure) ─────────────────────────────────
// Room ids with a tab in `layout`.
function activityRefs(layout) {
  const refs = new Set()
  for (const tab of Object.values(layout.tabs)) if (tab.kind === 'activity') refs.add(tab.ref)
  return refs
}

const NO_OUTGOING_RINGS = { channelId: null, rings: new Map() }

// Saved tab layouts, { [server host]: toPersisted(layout) }: the per-host shape
// playback uses for its audio overrides.
const TAB_LAYOUT_KEY = 'tabLayout'

function loadTabLayout(host) {
  try {
    return JSON.parse(localStorage.getItem(TAB_LAYOUT_KEY) || '{}')?.[host] ?? null
  } catch {
    return null
  }
}

function saveTabLayout(host, persisted) {
  try {
    const all = JSON.parse(localStorage.getItem(TAB_LAYOUT_KEY) || '{}') || {}
    all[host] = persisted
    localStorage.setItem(TAB_LAYOUT_KEY, JSON.stringify(all))
  } catch {
    // Storage unavailable: the layout still works, it just isn't remembered.
  }
}

// Whether a tab's subject is gone: a channel deleted or hidden from us, a
// client who left, the ban list without BAN_MEMBERS (`bansGone`), server
// settings without ADMINISTRATOR or CREATE_INVITES (`adminGone`). Shared by the
// tab prune and reopen.
function tabSubjectGone(tab, { channelIds, clientIds, bansGone, adminGone }) {
  if (tab.kind === 'client') return !clientIds.has(tab.ref)
  if (tab.kind === 'bans') return bansGone
  if (tab.kind === 'server-admin') return adminGone
  if (tab.kind === 'chat' || tab.kind === 'channel-details' || tab.kind === 'files') {
    return !channelIds.has(tab.ref)
  }
  return false
}

// Refs of the `kind` tabs the panes are showing (each pane's active tab).
function shownRefs(layout, kind) {
  const refs = new Set()
  for (const pane of layout.panes) {
    const tab = layout.tabs[pane.activeTabId]
    if (tab?.kind === kind) refs.add(tab.ref)
  }
  return refs
}

// Identifies a Files tab's content in its slot, for the file viewers it opens.
const filesSource = (tab) => `${tab.id}|${tabKey(tab)}`

// One more tick for `id` in a revision map.
const bumpRevision = (id) => (prev) => ({ ...prev, [id]: (prev[id] ?? 0) + 1 })

// A chat-feed state update that changes rows in place (by id) and leaves the
// history windows as they are.
const patchFeed = (update) => (state) => {
  const feed = update(state.feed)
  return feed === state.feed ? state : { ...state, feed }
}

// Build a chat-feed entry from a MessageApiObject (POST response or MessageCreated event)
function messageFromApi(msg) {
  return {
    id: msg.id,
    type: 'message',
    channelId: msg.channel_id,
    authorId: msg.author,
    // 'default' | 'poke' | 'call_started' | 'call_ended' | 'activity' |
    // 'interactable'; `call` only on call_ended, `activity` (an ActivityCard)
    // only on activity, `poll` (lib/polls/model) on an interactable that
    // carries one (a reply's copy never does). An interactable that is not a
    // poll gets a kind of its own that draws as an unknown message.
    kind: messageKindFromApi(msg),
    call: msg.call ?? null,
    activity: msg.activity ?? null,
    poll: messagePollFromApi(msg),
    text: msg.content,
    attachments: (msg.attachments || []).map((a) => ({
      id: a.id,
      name: a.filename,
      description: a.description ?? null,
      kind: kindFromContentType(a.content_type),
      contentType: a.content_type,
      size: a.size,
      url: assetUrl(a.url),
      // Root-relative /shared/<token> while the file is public, else null.
      publicUrl: a.public_url ?? null
    })),
    // Link-preview / rich cards. May arrive later via MessageUpdated.
    embeds: embedsFromApi(msg.embeds),
    // Aggregated reactions, flattened to what ChatPanel renders. Custom emoji
    // are skipped — the server marks them NOT YET IMPLEMENTED.
    reactions: (msg.reactions || [])
      .filter((r) => r.emoji?.type === 'basic')
      // Messages carry only counts. `userIds` is filled on the chip's first hover
      // (GET .../reactions/{emoji}, see handleLoadReactors) and kept current by
      // live reaction events. `reactorsLoaded` marks that the fetch has happened.
      .map((r) => ({
        emoji: r.emoji.value,
        count: r.count,
        me: r.me,
        userIds: [],
        reactorsLoaded: false
      })),
    mentions: msg.mentions || [],
    mentionEveryone: !!msg.mention_everyone,
    // Reply target. `message_reference` survives the target's deletion while
    // `referenced_message` goes null, which is how the preview knows to say the
    // original is gone. The server bounds previews to one level (the referenced
    // message always carries a null reference of its own), so this recursion
    // can't run away.
    replyTo: msg.message_reference
      ? {
          id: msg.message_reference.message_id,
          message: msg.referenced_message ? messageFromApi(msg.referenced_message) : null
        }
      : null,
    // Milliseconds since the UNIX epoch, as is the last edit's (null if never
    // edited), which drives the "(edited)" marker and is refreshed via MessageUpdated.
    ts: msg.timestamp,
    editedTs: msg.edited_timestamp ?? null
  }
}

// Apply one user's reaction toggle to a message's reaction chips. Our own
// toggles key off `me`, so the event echoing an optimistic flip is a no-op.
// Ids compare as strings, as in ChatPanel's tooltip.
function applyReaction(reactions, emoji, userId, added, selfId) {
  const isSelf = String(userId) === String(selfId)
  const existing = reactions.find((r) => r.emoji === emoji)
  const listed = (existing?.userIds || []).some((id) => String(id) === String(userId))
  if (isSelf ? !!existing?.me === added : added && listed) return reactions
  if (!existing) {
    if (!added) return reactions
    // A new chip's one reactor is the whole list, so it never needs fetching.
    return [
      ...reactions,
      { emoji, count: 1, me: isSelf, userIds: userId == null ? [] : [userId], reactorsLoaded: true }
    ]
  }
  const others = (existing.userIds || []).filter((id) => String(id) !== String(userId))
  const chip = added
    ? {
        ...existing,
        count: existing.count + 1,
        me: existing.me || isSelf,
        userIds: [...others, userId]
      }
    : { ...existing, count: existing.count - 1, me: existing.me && !isSelf, userIds: others }
  return reactions.map((r) => (r.emoji === emoji ? chip : r)).filter((r) => r.count > 0)
}

// GET the first `limit` users (ascending id) who reacted to a message with
// `emoji`. The server pages with `after`, but a tooltip only needs the first page.
async function fetchReactors(channelId, messageId, emoji, limit) {
  const res = await authFetch(
    `${apiBase()}/channels/${channelId}/messages/${messageId}/reactions/${encodeURIComponent(emoji)}?limit=${limit}`
  )
  await throwIfError(res)
  const data = await res.json()
  return Array.isArray(data?.user_ids) ? data.user_ids : []
}

// GET one page of a channel's history. Cursors (`before`/`after`/`around`) and
// `limit` go in the query string; unset ones are left out.
async function fetchChannelMessages(channelId, params) {
  const query = new URLSearchParams()
  for (const [key, value] of Object.entries(params)) {
    if (value != null) query.set(key, String(value))
  }
  const res = await authFetch(`${apiBase()}/channels/${channelId}/messages?${query}`)
  await throwIfError(res)
  return res.json()
}

// A channel's history-request bookkeeping in Main's `historyRef` map, made on
// first use.
function historyEntry(history, channelId) {
  let entry = history.get(channelId)
  if (!entry) {
    entry = { gen: 0, arrivals: 0, loading: null }
    history.set(channelId, entry)
  }
  return entry
}

// Whether a history request made under `gen` may still change the channel's window.
const isCurrentLoad = (history, channelId, gen) => history.get(channelId)?.gen === gen

// Embeds with their media resolved for rendering. A file uploaded with the
// message comes back as its root-relative /files/... URL, resolved here like
// attachment URLs so ChatPanel can match the two; external URLs pass through.
function embedsFromApi(embeds) {
  return (embeds || []).map((embed) => {
    const resolved = { ...embed }
    for (const field of ['thumbnail', 'image', 'video']) {
      if (embed[field]?.url) resolved[field] = { ...embed[field], url: assetUrl(embed[field].url) }
    }
    return resolved
  })
}

function kindFromContentType(type) {
  if (type?.startsWith('image/')) return 'image'
  if (type?.startsWith('video/')) return 'video'
  if (type?.startsWith('audio/')) return 'audio'
  return 'file'
}

// The other party in a 1:1 DM channel, given our own id (the first of them in
// a group DM).
function dmOther(channel, selfId) {
  return dmOthers(channel, selfId)[0] ?? { id: undefined, name: undefined }
}

// A client's display name from the roster, for desktop notifications. Compared as
// strings: a mention token's id is one, and JSON may carry snowflakes as numbers.
function clientNameIn(clients, id) {
  if (id == null) return undefined
  return clients.find((c) => String(c.id) === String(id))?.name
}

// The roster's voice fields, from a VoiceStateApiObject (null: not in voice).
// Self toggles are `self_mute`/`self_deaf`; the server-forced pair (a moderator
// gag / server deafen) is `server_mute`/`server_deaf`, so `server_mute` alone
// means "gagged". `connected` says a voice node session carries the member's
// media; false while it is still connecting (or has lost it).
function voiceFields(state) {
  return {
    channel_id: state?.channel_id ?? null,
    self_mute: !!state?.self_mute,
    self_deaf: !!state?.self_deaf,
    server_mute: !!state?.server_mute,
    server_deaf: !!state?.server_deaf,
    connected: !!state?.connected
  }
}

// A roster entry: a ClientApiObject (profile, roles, vanity) plus its voice
// state, which the server sends separately (Ready.voice_states and
// VoiceStateUpdate). Also resolves the avatar URL.
function normalizeClientVoice(c, voiceState = null) {
  return {
    ...c,
    avatar: assetUrl(c.avatar),
    // The server sends assigned vanity as full VanityItems; we only keep the
    // ids and resolve names/icons against the global vanity list, so icon/name
    // edits propagate from one place.
    vanity_ids: (c.vanity || []).map((v) => v.id),
    ...voiceFields(voiceState)
  }
}

const OS_NAMES = { linux: 'Linux', win32: 'Windows', darwin: 'macOS' }
// The server refuses Identify outright when the version label is longer than this.
const MAX_CLIENT_VERSION_CHARS = 32

// The Identify version label with the OS name appended, e.g. "0.1.8 (Linux)".
// Left as the bare version when the platform is unknown or the label would not fit.
function withOsName(version) {
  const os = OS_NAMES[window.api?.platform]
  if (!version || !os) return version
  const labeled = `${version} (${os})`
  return labeled.length <= MAX_CLIENT_VERSION_CHARS ? labeled : version
}

// One chat tab's ChatPanel callbacks, bound to the tab and its channel, over
// `h`: Main's chat handlers, which always run the latest render's code.
function bindChatHandlers(h, tabId, channelId) {
  return {
    onSend: (...args) => h.send(tabId, ...args),
    onEditMessage: (messageId, content) => h.edit(channelId, messageId, content),
    onDeleteMessage: (messageId) => h.deleteMessage(channelId, messageId),
    onSetFilePublic: (_messageId, fileId, isPublic) => h.setFilePublic(channelId, fileId, isPublic),
    onDeleteFile: (_messageId, fileId) => h.deleteFile(channelId, fileId),
    onCopyLink: h.copyLink,
    onReactMessage: h.react,
    onLoadReactors: h.loadReactors,
    onTyping: () => h.typing(channelId),
    onLoadOlder: () => h.loadOlder(channelId),
    onLoadNewer: () => h.loadNewer(channelId),
    onRetry: (edge) => h.retry(channelId, edge),
    onJumpToPresent: () => h.jumpToPresent(channelId),
    onLanded: (nonce) => h.landed(channelId, nonce),
    onJumpToUnread: (afterId) => h.jumpTo(channelId, afterId, 'unread'),
    onDismissUnread: () => h.dismissUnread(channelId),
    onUnreadSeen: (afterId) => h.unreadSeen(channelId, afterId),
    onAtBottom: (atBottom) => h.atBottom(tabId, channelId, atBottom),
    onStartActivity: (activityId) => h.startActivity(channelId, activityId),
    onJoinRoom: h.joinRoom,
    onWatchTogether: (videoId, title) => h.watchTogether(channelId, videoId, title),
    onPoll: (messageId, action, payload) => h.poll(channelId, messageId, action, payload)
  }
}

// What the composers keep per channel, the text drafts and the polls waiting
// to be sent, belongs to one account on one server: null while logged out.
function setComposerScope(scope) {
  setDraftScope(scope)
  setPendingPollScope(scope)
}

// #endregion

function Main() {
  // #region ─── State: session, roster and presence ───────────────────
  const { token, applyAuthResponse, clearAuth, client } = useAuth()
  const [channels, setChannels] = useState([])
  const [clients, setClients] = useState([])
  // PresenceApiObject by client_id. Kept separate from `clients` because presence
  // is user-level and outlives a connection — an entry can exist for someone the
  // roster no longer lists, and `clients` is replaced wholesale by Ready.
  const [presences, setPresences] = useState({})
  // Server-traffic log (newest first): members crossing the online/offline
  // boundary while we're lurking, plus moderation events (kick/ban). Fed by
  // PresenceUpdate / ClientKicked / ClientBanned below, cleared on
  // connect/disconnect. Rendered by ServerTraffic when not in a voice channel.
  const [traffic, setTraffic] = useState([])
  // Append one entry. `action` is the rendered verb; `online` drives the presence
  // dot, or null for non-member subjects (channels) which render as `#` instead.
  const logTraffic = useCallback((subjectId, name, action, online) => {
    const now = Date.now()
    setTraffic((prev) =>
      [
        {
          id: `${subjectId}-${now}`,
          clientId: online === null ? null : subjectId,
          name,
          action,
          online,
          ts: now
        },
        ...prev
      ].slice(0, MAX_LOG_ENTRIES)
    )
  }, [])
  // #endregion

  // #region ─── State: chat feed, tabs and panes ──────────────────────
  // Every loaded message of every channel, and per channel which part of its
  // history that is (lib/messageWindow). One state, so a live message and the
  // trim it causes land together.
  const [chatFeed, setChatFeed] = useState(EMPTY_CHAT_FEED)
  const { feed, windows: feedWindows } = chatFeed
  // Where each chat is to land once a jump's messages are on screen:
  // { [channelId]: { channelId, messageId, mode, replaced, nonce } }, each
  // nonce handled once and cleared on landing or when the chat leaves screen.
  const [landings, setLandings] = useState({})
  // The canvas's tabs (lib/tabs): chats, the joined channel's Chat + Streams
  // group, summaries, traffic, files and bans.
  const [layout, dispatchTabs] = useReducer(tabsReducer, undefined, createLayout)
  // The active pane's tab, what the keyboard acts on.
  const currentTab = activeTab(layout)
  // What the panes show: the chats and Files tabs on screen, and whether the
  // Streams tab is.
  const visibleChatChannelIds = useMemo(() => shownRefs(layout, 'chat'), [layout])
  const visibleFilesChannelIds = useMemo(() => shownRefs(layout, 'files'), [layout])
  const streamsShown =
    !!layout.connected && layout.panes.some((p) => p.activeTabId === layout.connected.streamsTabId)
  // This connection's first Ready has arrived, so tabs can be pruned against
  // the real channel and client lists.
  const [rosterReady, setRosterReady] = useState(false)
  // The next prune is the first since a restore (see pruneBy's fallback).
  const restoredPruneRef = useRef(false)
  // A stream was asked for before the connected group existed; land the group
  // on Streams when it does.
  const streamsFocusPendingRef = useRef(false)
  // #endregion

  // #region ─── State: servers, roles, vanity and activities ──────────
  const [servers, setServers] = useState([])
  // The server's roles minus @everyone, whose permissions every member holds.
  const [roles, setRoles] = useState([])
  const [everyonePermissions, setEveryonePermissions] = useState(0n)
  // Vanity items (cosmetic server groups: name + icon, no permissions).
  const [vanity, setVanity] = useState([])
  // Activities: what a room can be opened for (GET /activities), the open rooms
  // this client can see (lib/activities/rooms, from Ready and the room events),
  // and the room session versions the server speaks (GET /server).
  const [activityCatalog, setActivityCatalog] = useState([])
  const [rooms, setRooms] = useState([])
  const [roomProtocols, setRoomProtocols] = useState([])
  // Re-render as room sessions change (lib/activities/sessionStore).
  useSyncExternalStore(activitySessions.subscribe, activitySessions.getVersion)
  // Rooms whose player plays with sound while their tab is not shown.
  const [speakerRooms, setSpeakerRooms] = useState(() => new Set())

  // #endregion

  // #region ─── Derived: permissions and visible channels ─────────────
  // Our effective permissions: the OR of every role we hold (explicit role_ids
  // plus the implicit @everyone). ADMINISTRATOR implies all. Computed from the
  // live roster entry so it tracks role changes via ClientModified.
  const myPermissions = useMemo(() => {
    const self = clients.find((c) => c.id === client?.id)
    const myRoleIds = new Set(self?.role_ids || client?.role_ids || [])
    let bits = everyonePermissions
    for (const r of roles) {
      if (myRoleIds.has(r.id)) {
        try {
          bits |= BigInt(r.permissions ?? 0)
        } catch {
          // Ignore a malformed permission string rather than crash the menu.
        }
      }
    }
    return bits
  }, [roles, everyonePermissions, clients, client])

  const isAdmin = (myPermissions & PERM_ADMINISTRATOR) !== 0n
  // Whether we hold any of `bits`, or ADMINISTRATOR.
  const hasPermission = (bits) => isAdmin || (myPermissions & bits) !== 0n

  // Channels minus the ones an overwrite explicitly denies us VIEW_CHANNEL on.
  // The server pushes a channel to a client the moment it becomes visible, but a
  // revoke only broadcasts ChannelUpdated — which we'd otherwise merge and keep
  // rendering until the next reconnect. Derived, so it tracks both directions
  // live. Everything below treats this as the channel list; `channels` stays the
  // raw one the event handlers merge into.
  const visibleChannels = useMemo(() => {
    if (isAdmin) return channels
    const self = clients.find((c) => c.id === client?.id)
    const roleIds = self?.role_ids || client?.role_ids || []
    return channels.filter(
      (ch) => viewChannelOverride(ch.overwrites, { roleIds, userId: client?.id }) !== false
    )
  }, [channels, isAdmin, clients, client])
  // #endregion

  // #region ─── State: panels, viewers and connected server ───────────
  // 'Roles and Groups' popup, opened from a client context menu.
  const [rolesGroupsOpen, setRolesGroupsOpen] = useState(false)
  const [bans, setBans] = useState([])
  // Files tabs. `filesRevisions` (channel id -> n) ticks on every new file and
  // every MessageUpdated/MessageDeleted in a channel whose Files tab is on
  // screen, so its browser refetches the first page.
  const [filesRevisions, setFilesRevisions] = useState({})
  // The content canvas, measured when a tab menu asks whether a split fits.
  const canvasRef = useRef(null)
  // Image / text preview opened from a Files tab, with that tab's `source`
  // (filesSource) so it closes with it. ChatPanel owns its own.
  const [filesViewerImage, setFilesViewerImage] = useState(null)
  const [filesViewerFile, setFilesViewerFile] = useState(null)
  const [connectedServer, setConnectedServer] = useState(null)
  // The server's own name (GET /server), distinct from the list entry's local
  // nickname. Shown in the title bar and lurking header once connected.
  const [serverName, setServerName] = useState(null)
  // The version label this app last identified with, for our own profile.
  const [identifiedVersion, setIdentifiedVersion] = useState(null)
  // The server's name in desktop notifications (kicked, banned, connection lost),
  // read inside the socket handler: serverDisplayName without its "Connected"
  // placeholder, which the notification text replaces with "the server".
  const osServerNameRef = useRef(null)
  useEffect(() => {
    osServerNameRef.current = serverName ?? connectedServer?.nickname ?? null
  }, [serverName, connectedServer])
  // Ids of the messages a desktop notification was considered for, so a replay
  // never pops up twice (rememberNotified keeps the newest 200).
  const osNotifiedIdsRef = useRef(new Set())
  // The newest poll message that arrived in each channel (rememberPoll), so
  // the text sent with it, which arrives right after as its own message, does
  // not chime or alert again.
  const lastPollsRef = useRef(new Map())
  // #endregion

  // #region ─── State: connection status and toasts ───────────────────
  // Overall health, including voice recovery: 'reconnecting' while either the
  // events link is down or voice is rebuilding after an outage.
  const [connectionStatus, setConnectionStatus] = useState('connected')
  // The events socket alone. Only this drives the full-app "Connection Dropped"
  // overlay: while events are flowing the server is still usable, and a
  // voice-only outage is surfaced by the voice connection bar instead.
  const [eventsStatus, setEventsStatus] = useState('connected')
  // Transient toast banner: { message, variant } or null when hidden. 'error'
  // reports partial failures (bad requests, permission denials, failed fetches);
  // 'success' confirms completed actions. Latest toast replaces any showing.
  const [toast, setToast] = useState(null)
  // True while a connect attempt is in flight (login → token), so the idle view
  // can say so. Cleared on success (we leave the idle view) or failure.
  const [connecting, setConnecting] = useState(false)
  // #endregion

  // #region ─── Toasts and error reporting ────────────────────────────
  // Raise a toast, unless it belongs to a soundpack notification whose banner the
  // user turned off in Settings → Notifications. `soundId` is that notification's
  // sound id (see TOAST_SOUNDS in lib/sounds); omit it for toasts with no
  // notification behind them, which are always shown.
  const showToast = useCallback((message, variant, soundId) => {
    if (soundId && !isToastEnabled(soundId)) return
    setToast({ message, variant })
  }, [])
  // Every error toast is also the single place we chime an error cue. The second
  // arg is the caught Error (its `.status` distinguishes a 403 permission failure)
  // or `{ silent: true }` where the caller already plays its own specific sound —
  // such a caller passes `soundId` too, so its toast follows that notification.
  const showError = useCallback(
    (message, err) => {
      if (err?.silent) return showToast(message, 'error', err.soundId)
      const permission =
        err?.status === 403 || /permission|forbidden|not allowed|insufficient/i.test(message)
      const soundId = permission ? 'insufficient_permissions' : 'error'
      showToast(message, 'error', soundId)
      playUiSound(soundId)
    },
    [showToast]
  )
  const showSuccess = useCallback(
    (message, soundId) => showToast(message, 'success', soundId),
    [showToast]
  )
  // Warning toast (amber) — non-error advisories like talking while muted. Plays
  // no sound itself; callers add a cue where appropriate.
  const showWarning = useCallback(
    (message, soundId) => showToast(message, 'warning', soundId),
    [showToast]
  )
  const dismissToast = useCallback(() => setToast(null), [])

  // #endregion

  // #region ─── State: streams, watch intent and voice self-state ─────
  //Client UI Hooks
  // Logical stream intent is keyed by tile id (client + source, lib/streamTiles).
  // A codec downgrade creates a new producer/consumer id for the same stream;
  // using that transient id here used to clear focus, stop watching, and
  // hard-mute stream audio.
  const [selectedTileId, setSelectedTileId] = useState(null)
  const [poppedOut, setPoppedOut] = useState(false)
  const [watchedTileIds, setWatchedTileIds] = useState(() => new Set())

  // Voice self-state (mic mute / deafen). Owned here rather than in SideBar so
  // the stream view's theatre mode can read and toggle it alongside the sidebar;
  // the effects below mirror it into soup, the tray, and our broadcast status.
  // Refs hold the latest value so the globally-bound keybind listener never
  // reads stale state; the chime plays here since this is the single toggle path.
  const [micMuted, setMicMutedState] = useState(false)
  const [deafened, setDeafenedState] = useState(false)
  const micMutedRef = useRef(false)
  const deafenedRef = useRef(false)
  useEffect(() => {
    micMutedRef.current = micMuted
  }, [micMuted])
  useEffect(() => {
    deafenedRef.current = deafened
  }, [deafened])
  // #endregion

  // #region ─── Mic mute / deafen toggles ─────────────────────────────
  const toggleMic = useCallback(() => {
    const next = !micMutedRef.current
    micMutedRef.current = next
    setMicMutedState(next)
    playUiSound(next ? 'mic-mute' : 'mic-unmute')
  }, [])
  const toggleDeafen = useCallback(() => {
    const next = !deafenedRef.current
    deafenedRef.current = next
    setDeafenedState(next)
    playUiSound(next ? 'sound-mute' : 'sound-unmute')
  }, [])

  // Apply mute state to soup whenever it changes. Deafening (deafened)
  // also silences the mic, regardless of the independent mic-mute toggle.
  useEffect(() => {
    setMicMuted(micMuted || deafened)
  }, [micMuted, deafened])

  useEffect(() => {
    setSoundMuted(deafened)
    // Deafening also silences notification sounds (message/channel/stream); the
    // sounds module gates on this the way soup.js gates remote audio.
    setSoundsDeafened(deafened)
  }, [deafened])

  // #endregion

  // #region ─── State: notifications, read state and typing ───────────
  const [notifications, setNotifications] = useState([])
  const [dmNotifications, setDmNotifications] = useState([])
  const [readStates, setReadStates] = useState({})
  // The newest message that mentioned us in each channel (channel id -> message id),
  // as seen this session: the server keeps none. For the unread badge.
  const [lastMentions, setLastMentions] = useState({})
  // Where each chat's "new messages" divider sits (lib/unreadMarker).
  const [unreadMarkers, setUnreadMarkers] = useState({})
  // The chat tabs whose list is at the bottom of a window that reaches the
  // present, as their panels report it: { [tabId]: channelId }.
  const [chatsAtBottom, setChatsAtBottom] = useState({})
  // Chats are read, and acknowledged, only while the window has focus. Under
  // the e2e harness (window.pylonTest) it always counts as focused: its
  // clients run side by side and read what they show whichever has the focus.
  const [windowFocused, setWindowFocused] = useState(
    () => !!window.pylonTest || document.hasFocus()
  )
  const [typingEntries, setTypingEntries] = useState([])

  // #endregion

  // #region ─── Refs: sockets, roster and stream mirrors ──────────────
  const eventsWsRef = useRef(null)
  const channelsRef = useRef([])
  const clientsRef = useRef([])
  const refreshPresencesRef = useRef(null)
  // Latest presences, read by the events handler to diff old→new status without
  // a stale closure (mirrors the channels/clients ref pattern above).
  const presencesRef = useRef({})
  const dndRef = useRef(false)
  // Set once the update-required signal is handled, until the next connect.
  const updateRequiredRef = useRef(false)

  //Stream Ref Hooks
  const popoutWindowRef = useRef(null)
  const popoutListenersRef = useRef(new Set())
  const allVideoStreamsRef = useRef([])
  const selectedTileIdRef = useRef(null)
  const streamAudioRef = useRef({})
  // The soup socket (and thus the viewer map) lives only in this window; the
  // popout runs in a separate JS realm with an empty soup instance, so mirror
  // the snapshot here and hand it over the bridge instead of letting the popout
  // subscribe to its own (always-empty) copy.
  const streamViewersRef = useRef(new Map())
  const watchedTileIdsRef = useRef(new Set())
  // The tile entries whose failure has had its watch dropped already.
  const failedTilesSeenRef = useRef(new WeakSet())

  // #endregion

  // #region ─── Refs: voice session and recovery ──────────────────────
  // Channel id -> when we last told the server we were typing there.
  const lastTypingSentRef = useRef(new Map())
  const lastEventSeqRef = useRef(null)
  const sessionIdRef = useRef(null)
  const selfIdRef = useRef(null)
  const selfChannelIdRef = useRef(null)
  const voiceStateRef = useRef({ self_mute: false, self_deaf: false, channel_id: null })
  // The voice channel the backend lists us in (Ready.voice_states and our own
  // VoiceStateUpdates), as opposed to voiceStateRef's intent. Soup asks it how
  // to get a ticket (op 14 while listed) and what a 4008 means.
  const serverVoiceChannelRef = useRef(null)
  // A fresh Ready didn't list us in the channel we mean to be in (the backend
  // lost us). Set until we're listed again; soup rejoins with op 5.
  const rejoinAfterReadyRef = useRef(false)
  // Timestamp of our last own channel action (create/edit/move/etc). The server
  // echoes ChannelUpdated back to us, and a reorder also reindexes sibling
  // channels — so within a short window after acting we suppress the "your
  // current channel was edited" cue (which is only meant for edits by others),
  // while our action's own specific cue still plays.
  const lastSelfChannelActionAtRef = useRef(0)
  const SELF_CHANNEL_ACTION_MS = 2000
  // The voice channel we were in when a drop began (or null). After the events
  // link is back we hold off declaring "connected" until we've actually rejoined
  // this channel — that's the moment the user is truly reconnected.
  const preDropChannelRef = useRef(null)
  // The channel we're waiting to land back in after a reconnect (null when not
  // awaiting). While set: connectionStatus stays 'reconnecting', self channel chimes are
  // suppressed, and the voice session won't leave on the transient drop-to-null.
  const awaitingRejoinRef = useRef(null)
  // What kind of voice rebuild is happening: 'outage' when the connection
  // actually dropped, or 'intentional' when we asked for it, such as a
  // channel switch or a moderator moving us. Only an outage marks the
  // connection as reconnecting and plays the "back online" cue. Null when idle.
  const voiceRebuildKindRef = useRef(null)
  const rejoinTimeoutRef = useRef(null)
  const requiredVoiceMediaUpdateRef = useRef(null)
  const voiceMediaUpdateIdRef = useRef(0)
  const eventsRecoveringRef = useRef(false)
  // This is a diagnostic/recovery boundary, not a success boundary. Membership
  // alone only proves events recovered; soup must also rebuild a live local
  // media producer before the UI may claim voice is connected again.
  // Above soup's own give-up deadline (40 s), which leaves the channel and says
  // why, so that one normally speaks first.
  const VOICE_REJOIN_TIMEOUT_MS = 45000
  const isReconnectRecovering = useCallback(
    () => eventsRecoveringRef.current || awaitingRejoinRef.current != null,
    []
  )
  // Bumped whenever a recovery ends. The ref alone is invisible to React, so
  // consumers that *defer* work while recovering (the voice session's reconcile effect)
  // would never re-evaluate when the rejoin times out — leaving the UI claiming
  // we're in a channel the server says we left. This is that wake-up signal.
  const [recoveryEpoch, setRecoveryEpoch] = useState(0)
  // #endregion

  // #region ─── Voice recovery ────────────────────────────────────────
  const [voiceMediaRecovery, setVoiceMediaRecovery] = useState({
    channelId: null,
    state: 'idle'
  })
  // Finish a reconnect recovery: we're truly back now, so play the connected cue
  // and mark the connection healthy. Safe to call more than once (the ref guard no-ops).
  const completeRecovery = useCallback(() => {
    if (awaitingRejoinRef.current == null || eventsRecoveringRef.current) return
    const wasOutage = voiceRebuildKindRef.current !== 'intentional'
    awaitingRejoinRef.current = null
    voiceRebuildKindRef.current = null
    requiredVoiceMediaUpdateRef.current = null
    preDropChannelRef.current = null
    clearTimeout(rejoinTimeoutRef.current)
    setConnectionStatus('connected')
    // Skip the "connection restored" cue for an intentional move, since
    // nothing actually went wrong and the move already played its own cue.
    if (wasOutage) playUiSound('connected')
    setRecoveryEpoch((epoch) => epoch + 1)
  }, [])
  const failRecovery = useCallback(
    (
      message = 'Voice reconnected, but audio could not be restored. Leave and rejoin the channel.'
    ) => {
      if (awaitingRejoinRef.current == null) return
      awaitingRejoinRef.current = null
      voiceRebuildKindRef.current = null
      requiredVoiceMediaUpdateRef.current = null
      clearTimeout(rejoinTimeoutRef.current)
      // The events connection is healthy; mark it connected without a false
      // success chime, then expose voice as the failed subsystem.
      if (!eventsRecoveringRef.current) setConnectionStatus('connected')
      setRecoveryEpoch((epoch) => epoch + 1)
      showError(message)
    },
    [showError]
  )
  const handleVoiceMediaState = useCallback(
    (channelId, state) => {
      const stateName = state?.state ?? 'unknown'
      const updateId = ++voiceMediaUpdateIdRef.current
      const next = { channelId, ...state, state: stateName, updateId }
      console.log(`[Voice] media ${stateName} for channel ${channelId}`)
      setVoiceMediaRecovery(next)

      if (stateName === 'reconnecting' && channelId != null) {
        // The session can legitimately move to another channel while recovery
        // is already active (moderator move racing the transport-reset event).
        // Follow the channel that will publish the replacement media.
        awaitingRejoinRef.current = channelId
        requiredVoiceMediaUpdateRef.current = Math.max(
          requiredVoiceMediaUpdateRef.current ?? -1,
          updateId
        )
        // An intentional rebuild runs over a healthy connection, so it should
        // not count as reconnecting, even if it was flagged after recovery
        // already began.
        const kind = nextVoiceRebuildKind(voiceRebuildKindRef.current, {
          expected: state?.expected === true,
          // A recovery already in progress always counts as an outage.
          outageRecovery: eventsRecoveringRef.current || preDropChannelRef.current != null
        })
        voiceRebuildKindRef.current = kind
        if (kind === 'outage') setConnectionStatus('reconnecting')
        else if (!eventsRecoveringRef.current) setConnectionStatus('connected')
        clearTimeout(rejoinTimeoutRef.current)
        rejoinTimeoutRef.current = setTimeout(() => {
          if (awaitingRejoinRef.current != null && !eventsRecoveringRef.current) {
            failRecovery(
              voiceRebuildKindRef.current === 'intentional'
                ? 'Voice audio could not be restored in the new channel. Leave and rejoin the channel to retry.'
                : 'Server connection recovered, but voice audio did not. Leave and rejoin the channel to retry.'
            )
          }
        }, VOICE_REJOIN_TIMEOUT_MS)
      } else if (stateName === 'authenticated' && awaitingRejoinRef.current != null) {
        // The session's channel is authoritative after auth. This also
        // resolves a moderator move that raced an earlier reset reported for
        // the channel we were in before.
        awaitingRejoinRef.current = channelId
      } else if (stateName === 'idle' && awaitingRejoinRef.current === channelId) {
        awaitingRejoinRef.current = null
        voiceRebuildKindRef.current = null
        requiredVoiceMediaUpdateRef.current = null
        clearTimeout(rejoinTimeoutRef.current)
        if (!eventsRecoveringRef.current) setConnectionStatus('connected')
      }

      // Voice state is stored in refs so the voice session's reconcile effect
      // needs an explicit wake-up when an authoritative null arrived before
      // the browser reported socket close.
      setRecoveryEpoch((epoch) => epoch + 1)
    },
    [failRecovery]
  )
  // #endregion

  // #region ─── Refs: chat and stream sounds ──────────────────────────
  // Mirrors of chatChannelIds, visibleChatChannelIds and visibleFilesChannelIds
  // for the socket handler.
  const chatChannelIdsRef = useRef(new Set())
  const visibleChatChannelIdsRef = useRef(new Set())
  const visibleFilesChannelIdsRef = useRef(new Set())
  const feedRef = useRef([])
  const feedWindowsRef = useRef({})
  // History requests per channel: { gen, arrivals, loading }. `gen` goes up
  // when a load that replaces the window starts, and an answer from an older
  // one is dropped. `arrivals` counts live messages, so a load can tell whether
  // one came in while it was out. `loading` is the request on its way ('latest',
  // 'older', 'newer' or 'jump'), set at once so a second one is not started
  // before the window's own flag renders.
  const historyRef = useRef(new Map())
  const prevStreamIdsRef = useRef(new Set())
  const streamSoundsArmedRef = useRef(false)

  // #endregion

  // #region ─── Voice session: join, declare, reset ───────────────────
  // Single source of truth for our outbound voice state. The server's
  // VoiceStateUpdate (op 5) is partial: an omitted field is left unchanged and
  // `channel_id: null` leaves voice. So we send only the fields that changed,
  // except that a join also carries our mute/deafen, so a server that lost them
  // (a fresh session) learns them with the membership. The ref holds our
  // intent, merged optimistically, for re-declaring after a reconnect.
  //
  // Returns whether the declaration actually reached the server. A dropped send
  // still updates the ref (that's our intent, re-declared on the next handshake),
  // but callers that depend on the server acting on it — voice join / rejoin,
  // which is what mints a voice ticket — must be able to fail and retry rather
  // than proceed as if membership had been asserted.
  const sendVoiceState = useCallback(
    (patch) => {
      const channelChanged =
        'channel_id' in patch && patch.channel_id !== voiceStateRef.current.channel_id
      const next = { ...voiceStateRef.current, ...patch }
      voiceStateRef.current = next
      // A channel change (join/leave/switch) tears down and rebuilds media, so the
      // streams that vanish/appear are the transition — not real stops/starts.
      // Disarm the stream chimes now, synchronously, before handleLeave's teardown
      // empties allVideoStreams and the diff effect mistakes it for a stream ending.
      // The baseline effect re-arms once we've settled in the new channel (or none).
      if ('channel_id' in patch) streamSoundsArmedRef.current = false
      if (channelChanged && !isReconnectRecovering()) {
        setWatchedTileIds(new Set())
        setSelectedTileId(null)
      }
      if (eventsWsRef.current?.readyState !== WebSocket.OPEN) return false
      const data =
        patch.channel_id != null
          ? { ...patch, self_mute: next.self_mute, self_deaf: next.self_deaf }
          : patch
      eventsWsRef.current.send(JSON.stringify({ op: 5, data, nonce: nextNonce() }))
      return true
    },
    [isReconnectRecovering]
  )

  // The voice session's own channel declarations (join / switch / leave).
  const declareChannel = useCallback(
    (channelId) => {
      // Pass the sent/dropped result through: the session turns a dropped
      // declaration into a failed join so a reconnect retries instead of
      // connecting voice with no channel membership.
      return sendVoiceState({ channel_id: channelId })
    },
    [sendVoiceState]
  )

  const voice = useVoiceSessionOwner({
    selfId: client?.id,
    clients,
    channels: visibleChannels,
    declareChannel,
    isReconnectRecovering,
    recoveryEpoch,
    onMediaState: handleVoiceMediaState,
    onError: showError
  })
  const allVideoStreams = voice.videoStreams
  const resetVoice = voice.reset

  // #endregion

  // #region ─── Theatre mode and share control ────────────────────────
  // Theatre mode: the stream view fills the window with the voice-channel
  // participant icons and mic/deafen controls overlaid. It's a property of the
  // stream view, so the effect below clears it whenever that view goes away
  // (its tab out of view in its pane, popout, or no streams left).
  const [theatre, setTheatre] = useState(false)
  const toggleTheatre = useCallback((next) => {
    setTheatre((v) => (typeof next === 'boolean' ? next : !v))
  }, [])
  useEffect(() => {
    if (theatre && (!streamsShown || poppedOut || allVideoStreams.length === 0)) {
      setTheatre(false)
    }
  }, [theatre, streamsShown, poppedOut, allVideoStreams])

  // Stable object so both windows can stop or retune our own shares: stop,
  // restart, setPaused and getOptions take the share type ('screen' | 'camera'),
  // pickSource the picker tab.
  const shareControl = useRef({
    stop: voice.stopShare,
    restart: voice.restartShare,
    setPaused: voice.pauseShare,
    pickSource: voice.openSourcePicker,
    getOptions: voice.getShareOptions
  }).current

  // Drive the Windows system-tray mic indicator. Deafen outranks mute outranks
  // talking; mute/deafen show even when not in a channel (they're global toggles),
  // matching TeamSpeak. No-op off Windows (main ignores the message). Our own
  // speaking is read from its store, so it does not render Main as it flips.
  const selfSpeakingStore = voice.selfSpeakingStore
  useEffect(() => {
    const send = () => {
      const state = deafened
        ? 'deafened'
        : micMuted
          ? 'muted'
          : selfSpeakingStore.get(SELF_SPEAKING)
            ? 'talking'
            : 'idle'
      window.electron?.ipcRenderer?.send('tray:voice-state', state)
    }
    send()
    return selfSpeakingStore.subscribe(send)
  }, [micMuted, deafened, selfSpeakingStore])

  // #endregion

  // #region ─── DM calls, rings and missed calls ──────────────────────
  // Who is screen streaming in each channel (channel id -> owner ids), for the
  // DM call bar. SideBar keeps its own copy for its rows.
  const [liveStreams, setLiveStreams] = useState(() => new Map())
  useEffect(() => subscribeLiveStreams(setLiveStreams), [])

  // The DM call bar's stage form (expanded) or slim one, remembered across runs.
  const [callBarExpanded, setCallBarExpanded] = useState(
    () => localStorage.getItem('dmCallBarExpanded') === '1'
  )
  const toggleCallBarExpanded = () => {
    const next = !callBarExpanded
    setCallBarExpanded(next)
    localStorage.setItem('dmCallBarExpanded', next ? '1' : '0')
  }

  // The caller's local "Ringing…" ({ channelId, rings: recipient id -> deadline }):
  // the server doesn't say who it rang when a call starts. Only the session's DM
  // keeps entries.
  const [outgoingRings, setOutgoingRings] = useState(NO_OUTGOING_RINGS)
  useEffect(() => {
    setOutgoingRings((prev) =>
      prev.channelId === voice.channelId || !prev.rings.size ? prev : NO_OUTGOING_RINGS
    )
  }, [voice.channelId])
  const settleOutgoingRings = useCallback((roster) => {
    setOutgoingRings((prev) => {
      if (!prev.rings.size) return prev
      const inCall = roster.filter((c) => c.channel_id === prev.channelId).map((c) => c.id)
      const rings = settleOutgoing(prev.rings, inCall, Date.now())
      return rings === prev.rings ? prev : { ...prev, rings }
    })
  }, [])
  useEffect(() => {
    settleOutgoingRings(clients)
  }, [clients, settleOutgoingRings])

  // DM calls ringing us: channel id -> { callerId, deadline }. The event handler
  // and the tick work on the ref; the state renders the overlay.
  const [rings, setRings] = useState(() => new Map())
  const ringsRef = useRef(rings)
  // Escape hides the overlay until the rings change.
  const [ringsHidden, setRingsHidden] = useState(false)
  const commitRings = useCallback((next) => {
    if (next === ringsRef.current) return
    ringsRef.current = next
    setRings(next)
    setRingsHidden(false)
  }, [])
  // A ring that ran out, or whose call ended without us: an inbox alert, a cue
  // (not under DND), and the DM's latest call_started reads as missed (this
  // session only).
  const noteMissedCall = useCallback(({ channelId, callerId }) => {
    const name = clientsRef.current.find((c) => c.id === callerId)?.name || 'Someone'
    setDmNotifications((prev) => [
      {
        id: `missed-${channelId}-${Date.now()}`,
        channelId,
        authorId: callerId,
        message: `Missed call from ${name}`,
        timestamp: Date.now()
      },
      ...prev.filter((n) => n.channelId !== channelId)
    ])
    if (!dndRef.current) playUiSound('you_were_poked')
    setChatFeed(
      patchFeed((prev) => {
        for (let i = prev.length - 1; i >= 0; i--) {
          const e = prev[i]
          if (e.type !== 'message' || e.channelId !== channelId || e.kind !== 'call_started') {
            continue
          }
          if (e.missed) return prev
          const next = prev.slice()
          next[i] = { ...e, missed: true }
          return next
        }
        return prev
      })
    )
  }, [])
  // One clock for both ring maps while either has entries: incoming rings run
  // out (missed), outgoing ones settle.
  const ringsTicking = rings.size > 0 || outgoingRings.rings.size > 0
  useEffect(() => {
    if (!ringsTicking) return undefined
    const timer = setInterval(() => {
      const { rings: next, expired } = expire(ringsRef.current, Date.now())
      commitRings(next)
      for (const ring of expired) noteMissedCall(ring)
      settleOutgoingRings(clientsRef.current)
    }, 1000)
    return () => clearInterval(timer)
  }, [ringsTicking, commitRings, noteMissedCall, settleOutgoingRings])

  // Keep refs to the latest channels/clients so the events websocket handler
  // (created once in the effect below) can look them up without stale closures.
  useEffect(() => {
    channelsRef.current = channels
  }, [channels])
  // #endregion

  // #region ─── Ref mirrors and small sync effects ────────────────────
  const rolesRef = useRef([])
  useEffect(() => {
    rolesRef.current = roles
  }, [roles])
  const vanityRef = useRef([])
  useEffect(() => {
    vanityRef.current = vanity
  }, [vanity])
  useEffect(() => {
    clientsRef.current = clients
  }, [clients])
  useEffect(() => {
    presencesRef.current = presences
  }, [presences])

  // Same for the popout bridge's data, read once-bound without stale closures.
  useEffect(() => {
    allVideoStreamsRef.current = allVideoStreams
  }, [allVideoStreams])
  useEffect(() => {
    selectedTileIdRef.current = selectedTileId
  }, [selectedTileId])
  useEffect(() => {
    watchedTileIdsRef.current = watchedTileIds
  }, [watchedTileIds])

  // Mirror playback's per-stream audio state ({ [clientId]: { volume, muted } })
  // for the popout bridge, and tell the popout. The callback fires after every
  // change (from either window) and whenever the overrides reload for a new
  // server host. Held in a ref: the stream view reads playback itself, so a
  // slider tick does not render Main.
  useEffect(() => {
    streamAudioRef.current = getAllStreamAudioState()
    return subscribeStreamAudio(() => {
      streamAudioRef.current = getAllStreamAudioState()
      popoutListenersRef.current.forEach((cb) => cb())
    })
  }, [])
  // Playback reloads its per-host overrides lazily, on the next read, so read
  // once when the connected server changes; that reload is what notifies the
  // subscription above with the new server's levels.
  const connectedHost = connectedServer?.host ?? null
  useEffect(() => {
    getAllStreamAudioState()
  }, [connectedHost])
  // Desktop notifications carry the server they came from, so a click on one from
  // an earlier server only brings Pylon forward.
  useEffect(() => {
    setOsNotifyServer(connectedHost)
  }, [connectedHost])

  // Mirror the live viewer map for the popout bridge. subscribeStreamViewers
  // fires immediately with the current snapshot, and again on every change, so
  // the popout's viewer count stays in sync.
  useEffect(
    () =>
      subscribeStreamViewers((snapshot) => {
        streamViewersRef.current = snapshot
        popoutListenersRef.current.forEach((cb) => cb())
      }),
    []
  )

  // Notify the popout window whenever the data it mirrors changes.
  useEffect(() => {
    popoutListenersRef.current.forEach((cb) => cb())
  }, [allVideoStreams, clients, selectedTileId, watchedTileIds])

  // Consumer lifetime follows the watch set: watching a stream subscribes to it,
  // stopping unsubscribes. Driven here rather than in VideoGrid because the
  // popout routes its play/stop back into this same state, so this one effect
  // covers both windows. Watch intent is keyed by tile, producers by id.
  const watchedProducerKey = allVideoStreams
    .filter((s) => !s.isSelf && watchedTileIds.has(s.tileId))
    .map((s) => s.producerId)
    .filter(Boolean)
    .sort()
    .join(',')
  useEffect(() => {
    setWatchedProducers(watchedProducerKey ? watchedProducerKey.split(',') : [])
  }, [watchedProducerKey])

  // #endregion

  // #region ─── Streams: watch, focus, tiles and popout ───────────────
  // Toggle whether a stream is watched (consumed); shared with the popout.
  const handleSetStreamWatched = (tileId, watched) =>
    setWatchedTileIds((prev) => {
      if (watched === prev.has(tileId)) return prev
      const next = new Set(prev)
      if (watched) next.add(tileId)
      else next.delete(tileId)
      return next
    })

  // Watch a tile and focus it, as VideoGrid's focusStream does. When popped
  // out, the streams live in the popout window — the watch/select still
  // propagate there over the bridge, so just surface that window instead of
  // switching the in-app view.
  const focusTile = (tileId) => {
    handleSetStreamWatched(tileId, true)
    setSelectedTileId(tileId)
    if (poppedOut) {
      if (popoutWindowRef.current && !popoutWindowRef.current.closed) {
        popoutWindowRef.current.focus()
      }
      return
    }
    // Bring the connected group's Streams tab to the front of its pane.
    if (layout.connected) {
      dispatchTabs({
        type: 'setConnected',
        channelId: layout.connected.channelId,
        focus: 'streams'
      })
    } else {
      streamsFocusPendingRef.current = true
    }
  }

  // Jump to watching a client's stream — the click target on the streaming
  // (camera) icon next to a channel member: their screen share's tile, else
  // their camera's. The icon shows for streamers in every channel, but is only
  // clickable for those with a tile in the channel we've joined, so the Streams
  // view always has a tile to land on.
  const handleWatchStream = (clientId) => {
    const tileId = preferredTileOf(allVideoStreams, clientId)
    if (tileId != null) focusTile(tileId)
  }

  // Starting our own stream or camera jumps straight to it, as if we'd clicked
  // its tile, so the sharer immediately sees what they're sending. Keyed on a
  // self tile id appearing (starting the camera while the screen shares
  // focuses the camera): shares are never auto-restored after a reconnect and
  // a codec fallback swaps the tile in place, so only a user-started share (or
  // a retune's restart, which re-focuses the tile it was launched from) lands here.
  const selfTileKey = allVideoStreams
    .filter((s) => s.isSelf)
    .map((s) => s.tileId)
    .sort()
    .join(',')
  const selfTileIdsRef = useRef([])
  useEffect(() => {
    const tileIds = selfTileKey ? selfTileKey.split(',') : []
    const arrived = tileIds.find((id) => !selfTileIdsRef.current.includes(id))
    selfTileIdsRef.current = tileIds
    if (arrived != null) focusTile(arrived)
    // Fires on a tile's arrival only; focusTile is a fresh closure every render
    // and would re-jump the view on each one.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [selfTileKey])

  // Whether the sharer's own screen tile is being seen, here or in the pop-out.
  // A native share asks its sidecar for preview
  // pictures only while it is. The pop-out says its focus and visibility over the bridge.
  const mainPreviewWindow = usePreviewWindow()
  const [popoutPreviewWindow, setPopoutPreviewWindow] = useState(null)
  useEffect(() => {
    if (!poppedOut) setPopoutPreviewWindow(null)
  }, [poppedOut])
  const selfScreenSeen = selfScreenTileSeen({
    streams: allVideoStreams,
    watchedTileIds,
    streamsShown,
    poppedOut,
    mainWindow: mainPreviewWindow,
    popoutWindow: popoutPreviewWindow
  })
  // Not watched: the person stopped the preview, which a stream preview obeys at once.
  const selfScreenWatched = selfScreenTileWatched({ streams: allVideoStreams, watchedTileIds })
  useEffect(() => {
    setSelfScreenPreviewSeen(selfScreenSeen, { stopAsked: !selfScreenWatched })
  }, [selfScreenSeen, selfScreenWatched])

  // Replacement handoffs retain a placeholder tile (the SFU marks their
  // ProducerClosed event), so any tile absent here genuinely stopped sharing.
  // Clear intent immediately: a later unrelated share must require a new click.
  useEffect(() => {
    // Voice recovery deliberately clears tiles before the SFU replays producers.
    // Preserve the tile-level watch/focus intent across that empty snapshot so
    // replayed video and screen audio are consumed again automatically.
    if (isReconnectRecovering()) return
    const liveTileIds = new Set(allVideoStreams.map((stream) => stream.tileId))
    // A tile whose stream failed and was closed is no longer watched: watching it is asked
    // again. Each failure is acted on once, so watching it again is not undone while the tile
    // still says it failed. The failure, not the tile object, is what was seen: a tile is
    // replaced by a copy when its sharer pauses or resumes.
    const watchable = new Set(liveTileIds)
    for (const tileId of newlyFailedTileIds(allVideoStreams, failedTilesSeenRef.current)) {
      watchable.delete(tileId)
    }
    setWatchedTileIds((prev) => {
      if (prev.size === 0) return prev
      if ([...prev].every((id) => watchable.has(id))) return prev
      return new Set([...prev].filter((id) => watchable.has(id)))
    })
    setSelectedTileId((current) => (current != null && !liveTileIds.has(current) ? null : current))
  }, [allVideoStreams, recoveryEpoch, isReconnectRecovering])

  // A sole stream is always the focused one (the stream view has no focus
  // toggle until a second appears), so selection follows it: when the count
  // becomes 1, from 0 or from 2+, that stream is selected, and a second stream
  // arriving later leaves it selected. Skipped while recovering, like the prune
  // above: the SFU replays producers one at a time, and selecting the first
  // replayed one would override the focus the recovery is preserving.
  useEffect(() => {
    if (isReconnectRecovering()) return
    if (allVideoStreams.length === 1) setSelectedTileId(allVideoStreams[0].tileId)
  }, [allVideoStreams, recoveryEpoch, isReconnectRecovering])

  // Clear notification + unread history on connect/disconnect only — switching
  // channels shouldn't wipe what you've already been notified of.
  useEffect(() => {
    setNotifications([])
    setDmNotifications([])
    setReadStates({})
    setLastMentions({})
    setUnreadMarkers({})
    readingChatIdsRef.current = new Set()
    caughtUpChatIdsRef.current = new Set()
    heldChatIdsRef.current = new Set()
    setTraffic([])
  }, [token])

  // Expose a bridge the popout window reads via window.opener. Live MediaStream
  // objects are shared by reference (same origin/process), never serialized.
  useEffect(() => {
    window.__videoPopout = {
      getData: () => ({
        streams: allVideoStreamsRef.current,
        clients: clientsRef.current,
        selectedTileId: selectedTileIdRef.current,
        streamAudio: streamAudioRef.current,
        watchedTileIds: watchedTileIdsRef.current,
        streamViewers: streamViewersRef.current
      }),
      select: (tileId) => setSelectedTileId(tileId),
      setStreamWatched: (tileId, watched) => handleSetStreamWatched(tileId, watched),
      shareControl,
      // The popout's Debug Information overlay: the stats are this window's
      // producers and consumers, so the poll runs here and calls back there.
      startStreamDebugStats,
      // Per-stream audio plays in this window's soup, so the popout's volume and
      // mute controls write here; the change comes back via streamAudio.
      setStreamAudio: (clientId, patch) => setStreamAudioState(clientId, patch),
      setStreamRoles: (payload) => setVideoStreamRoles(payload),
      // The pop-out's { windowFocused, documentVisible }, for whether the self tile is seen.
      setPreviewWindow: (state) =>
        setPopoutPreviewWindow(
          state
            ? {
                windowFocused: state.windowFocused === true,
                documentVisible: state.documentVisible === true
              }
            : null
        ),
      subscribe: (cb) => {
        popoutListenersRef.current.add(cb)
        return () => popoutListenersRef.current.delete(cb)
      }
    }
    return () => {
      delete window.__videoPopout
    }
  }, [])

  // Pop the video grid out into its own window. The Streams tab stays, showing
  // a placeholder until the popout closes.
  const handlePopout = () => {
    if (popoutWindowRef.current && !popoutWindowRef.current.closed) {
      popoutWindowRef.current.focus()
      return
    }
    const url = `${window.location.href.split('#')[0]}#/popout`
    const win = window.open(url, 'video-popout', 'width=960,height=600')
    if (!win) return
    popoutWindowRef.current = win
    setPoppedOut(true)
  }

  // While popped out, watch for the popout window closing (via its controls or
  // app shutdown) and put the stream view back in its tab.
  // Polls `.closed` rather than listening for 'pagehide': the new window's empty
  // document fires pagehide as it navigates to the popout route, which read as an
  // instant close and yanked the view back with the popout still open. `.closed`
  // only flips on a genuine close, so it has no such false positive.
  useEffect(() => {
    if (!poppedOut) return
    const id = setInterval(() => {
      if (!popoutWindowRef.current || popoutWindowRef.current.closed) {
        popoutWindowRef.current = null
        setPoppedOut(false)
      }
    }, 1000)
    return () => clearInterval(id)
  }, [poppedOut])

  // #endregion

  // #region ─── Derived: self channel, chat channels, moderation reach ───
  // The channel the local client currently has joined (chat is scoped to it)
  const selfChannelId = clients.find((c) => c.id === client?.id)?.channel_id ?? null

  // Chats kept live (history loaded, new messages chime): those on screen,
  // otherwise the joined channel's, so it stays loaded and still chimes while
  // other tabs are up.
  const chatChannelIds = useMemo(
    () =>
      visibleChatChannelIds.size || selfChannelId == null
        ? visibleChatChannelIds
        : new Set([selfChannelId]),
    [visibleChatChannelIds, selfChannelId]
  )

  // Whether chat offers Delete on other people's messages: MANAGE_MESSAGES (or
  // admin) outside DMs, where only the author may delete. The server is
  // authoritative; this only gates the control.
  // ponytail: from our roles only, the channel's overwrites aren't applied
  // (lib/permissions only resolves VIEW_CHANNEL from them), so an overwrite that
  // grants or denies MANAGE_MESSAGES here isn't reflected.
  // Asked per chat or Files tab, for its channel.
  const canModerateIn = (channelId) => {
    const type = channels.find((c) => c.id === channelId)?.type
    return type != null && type !== 'dm' && hasPermission(PERM_MANAGE_MESSAGES)
  }

  // Do Not Disturb silences interruptions (notification/inbox toasts, the new
  // message chime) but never suppresses the notification itself — unread counts
  // still tick up so nothing is missed, it just waits for you. Declared here
  // rather than beside its consumers because the ref-sync effect below reads it
  // during render, in its dependency array.
  const dnd = statusOf(presences[client?.id]) === 'do_not_disturb'

  useEffect(() => {
    selfIdRef.current = client?.id ?? null
  }, [client])
  useEffect(() => {
    selfChannelIdRef.current = selfChannelId
  }, [selfChannelId])
  // #endregion

  // #region ─── Read state, unread and notifications ──────────────────
  // A recovered roster is necessary but not sufficient: only finish after soup
  // has authenticated and rebuilt a live local mic producer for that same
  // channel. This prevents the especially confusing "connected, but nobody can
  // hear me" state after a short network interruption.
  useEffect(() => {
    if (
      !eventsRecoveringRef.current &&
      isVoiceRecoveryReady({
        awaitingChannelId: awaitingRejoinRef.current,
        channelId: selfChannelId,
        mediaState:
          voiceMediaRecovery.channelId === selfChannelId ? voiceMediaRecovery.state : 'idle',
        mediaUpdateId: voiceMediaRecovery.updateId,
        minimumMediaUpdateId: requiredVoiceMediaUpdateRef.current
      })
    ) {
      completeRecovery()
    } else if (
      !eventsRecoveringRef.current &&
      awaitingRejoinRef.current != null &&
      voiceMediaRecovery.channelId === awaitingRejoinRef.current &&
      voiceMediaRecovery.state === 'failed' &&
      (requiredVoiceMediaUpdateRef.current == null ||
        voiceMediaRecovery.updateId > requiredVoiceMediaUpdateRef.current)
    ) {
      // The events connection is healthy but the browser rejected a mic/device
      // request. End the reconnect state and leave the channel's actionable
      // error visible instead of presenting an endless reconnect.
      failRecovery()
    }
  }, [selfChannelId, voiceMediaRecovery, recoveryEpoch, completeRecovery, failRecovery])
  useEffect(() => {
    chatChannelIdsRef.current = chatChannelIds
  }, [chatChannelIds])
  useEffect(() => {
    visibleChatChannelIdsRef.current = visibleChatChannelIds
    visibleFilesChannelIdsRef.current = visibleFilesChannelIds
  }, [visibleChatChannelIds, visibleFilesChannelIds])
  // Read inside the socket handler, which closes over its first render.
  useEffect(() => {
    dndRef.current = dnd
    // DND also holds back every desktop notification, Pinned ones included.
    setOsNotifyDnd(dnd)
  }, [dnd])
  useEffect(() => {
    feedRef.current = feed
    feedWindowsRef.current = feedWindows
  }, [feed, feedWindows])

  // Unread is derived, not stored: a channel is unread when its newest message
  // (last_message_id) is newer than our acknowledged cursor. Drives the
  // sidebar dot.
  const unreadChannelIds = useMemo(() => {
    const set = new Set()
    for (const ch of channels) {
      if (isChannelUnread(ch.last_message_id, readStates[ch.id])) set.add(ch.id)
    }
    return set
  }, [channels, readStates])

  // The unread badge on the taskbar icon. It counts on under Do Not Disturb, which
  // only silences interruptions.
  const waiting = useMemo(
    () => waitingCount(channels, readStates, lastMentions),
    [channels, readStates, lastMentions]
  )
  useEffect(() => setWaitingCount(waiting), [waiting])
  useEffect(() => () => setWaitingCount(0), [])

  // Ack our read cursor in a channel up to `messageId` (the channel's latest).
  const markChannelRead = useCallback(
    (channelId, messageId) => {
      if (!token || channelId == null) return
      authFetch(
        `${apiBase()}/channels/${channelId}/read-state`,
        jsonInit('PUT', { last_acknowledged_message_id: messageId ?? null })
      ).catch((err) => console.error('Failed to mark channel read:', err))
    },
    [token]
  )

  // Focus moving into an iframe of this window (an activity, a video embed)
  // blurs the window while the app keeps the focus, so a blur is checked
  // once focus has settled.
  useEffect(() => {
    if (window.pylonTest) return
    let settle = null
    const sync = () => {
      clearTimeout(settle)
      setWindowFocused(document.hasFocus())
    }
    const onBlur = () => {
      clearTimeout(settle)
      settle = setTimeout(sync)
    }
    window.addEventListener('focus', sync)
    window.addEventListener('blur', onBlur)
    sync()
    return () => {
      window.removeEventListener('focus', sync)
      window.removeEventListener('blur', onBlur)
      clearTimeout(settle)
    }
  }, [])

  // The chats being read on the previous pass of the effect below.
  const readingChatIdsRef = useRef(new Set())
  // The chats caught up on its last pass while the window had focus, so as of
  // the moment the window lost it.
  const caughtUpChatIdsRef = useRef(new Set())
  // The chats whose acknowledgement was held on its last pass (lib/unreadMarker
  // heldChats); none while the window has no focus.
  const heldChatIdsRef = useRef(new Set())
  const atBottomChannelIds = useMemo(() => new Set(Object.values(chatsAtBottom)), [chatsAtBottom])

  // A chat on screen in any pane, while the window has focus, acks its latest
  // message and clears the unread dot once it is caught up: its list is at the
  // bottom of a window that reaches the present and its divider has been seen
  // (lib/unreadMarker). At the bottom with the divider not seen yet, the ack is
  // held: it goes when the divider is seen or the chat leaves the screen from
  // there, and is dropped once the list leaves the bottom. The local cursor is
  // updated optimistically. Re-runs when a new message lands in an open chat.
  // Before that, the unread markers are moved on from the cursors as they were.
  useEffect(() => {
    const reading = new Set()
    if (windowFocused) {
      for (const id of visibleChatChannelIds) {
        if (channels.some((c) => c.id === id)) reading.add(id)
      }
    }
    const wasReading = readingChatIdsRef.current
    readingChatIdsRef.current = reading
    const lastMessageIds = Object.fromEntries(channels.map((c) => [c.id, c.last_message_id]))
    const pass = {
      visible: visibleChatChannelIds,
      reading,
      wasReading,
      wasCaughtUp: caughtUpChatIdsRef.current,
      readStates,
      lastMessageIds
    }
    setUnreadMarkers((prev) => nextMarkers(prev, pass))
    // Judged on this pass's markers: a divider placed just now is not seen yet.
    const place = {
      reading,
      atBottom: atBottomChannelIds,
      markers: nextMarkers(unreadMarkers, pass)
    }
    const caughtUp = caughtUpChats(place)
    if (windowFocused) caughtUpChatIdsRef.current = caughtUp
    // A held acknowledgement is sent when its chat leaves the screen from the
    // bottom; one left from anywhere else is dropped.
    const released = [...heldChatIdsRef.current].filter(
      (id) => !visibleChatChannelIds.has(id) && channels.some((c) => c.id === id)
    )
    heldChatIdsRef.current = heldChats(place)
    if (visibleChatChannelIds.size) {
      // Reading a DM also clears its inbox alert.
      setDmNotifications((prev) =>
        prev.some((n) => visibleChatChannelIds.has(n.channelId))
          ? prev.filter((n) => !visibleChatChannelIds.has(n.channelId))
          : prev
      )
    }
    if (!token) return
    const acks = []
    for (const id of windowFocused ? [...caughtUp, ...released] : released) {
      const latest = channels.find((c) => c.id === id)?.last_message_id ?? null
      // Follow the newest id down as well as up. After a delete the id we
      // acked may be gone, and the server refused it if the delete got there first.
      if (latest !== (readStates[id] ?? null)) acks.push([id, latest])
    }
    if (!acks.length) return
    setReadStates((prev) => ({ ...prev, ...Object.fromEntries(acks) }))
    for (const [id, latest] of acks) markChannelRead(id, latest)
  }, [
    visibleChatChannelIds,
    channels,
    readStates,
    token,
    markChannelRead,
    windowFocused,
    unreadMarkers,
    atBottomChannelIds
  ])

  // (Re)baseline stream-sound detection on connect / channel change / recovery:
  // snapshot the streams in view (by tile id, so re-consumed streams after a
  // reconnect aren't heard as restarts) without sounding, then arm after a delay.
  // Stays disarmed until healthy. Must run before the diff effect below so a
  // channel switch disarms before the diff sees the new channel's streams.
  useEffect(() => {
    streamSoundsArmedRef.current = false
    prevStreamIdsRef.current = new Set(allVideoStreamsRef.current.map((s) => s.tileId))
    if (!token || connectionStatus !== 'connected') return
    const t = setTimeout(() => {
      streamSoundsArmedRef.current = true
    }, STREAM_BASELINE_MS)
    return () => clearTimeout(t)
  }, [token, selfChannelId, connectionStatus])

  // Play start/stop chimes as streams appear/vanish in our channel. Includes our
  // own streams (isSelf) so we hear feedback when we start/stop sharing, and
  // fires regardless of chat vs video view. Each tile is its own stream, so a
  // camera starting or stopping beside a screen share chimes too.
  useEffect(() => {
    const prev = prevStreamIdsRef.current
    const curIds = new Set(allVideoStreams.map((s) => s.tileId))
    if (streamSoundsArmedRef.current) {
      let started = false
      let stopped = false
      for (const id of curIds) if (!prev.has(id)) started = true
      for (const id of prev) if (!curIds.has(id)) stopped = true
      if (started) playUiSound('stream-start')
      if (stopped) playUiSound('stream-stop')
      // A desktop notification per person who started one (not for our own).
      const starters = new Set(
        allVideoStreams.filter((s) => !s.isSelf && !prev.has(s.tileId)).map((s) => s.clientId)
      )
      for (const clientId of starters) {
        notifyOs('stream_started', {
          key: `stream:${clientId}`,
          title: streamStartedTitle(clientNameIn(clientsRef.current, clientId))
        })
      }
    }
    prevStreamIdsRef.current = curIds
  }, [allVideoStreams])

  // #endregion

  // #region ─── Activities and rooms ──────────────────────────────────
  // Sidebar clicks, notifications and the header shortcuts open their view in
  // the active pane's preview tab; content already open there is activated.
  const openTab = (kind, ref = null) => dispatchTabs({ type: 'open', content: { kind, ref } })

  // ── Activities ──────────────────────────────────────────────────────────
  // Room ids this client has a tab for.
  const activityTabRefs = useMemo(() => activityRefs(layout), [layout])

  // A room whose last tab is gone is left (closing the tab is the leave). A
  // disconnect resets the layout, so it leaves every room too.
  useEffect(() => {
    for (const roomId of activitySessions.roomIds()) {
      if (!activityTabRefs.has(roomId)) activitySessions.release(roomId)
    }
  }, [activityTabRefs])

  const roomsSupported = roomProtocols.includes(ROOMS_PROTOCOL_VERSION)
  // 'unsupported' without a room protocol this client speaks; 'forbidden' when
  // our roles cannot start one here (a DM participant always can). The server
  // also applies channel overwrites and answers 403 for those.
  const activityAccessIn = (channelId) => {
    if (!roomsSupported) return 'unsupported'
    const dm = channels.find((c) => c.id === channelId)?.type === 'dm'
    return dm || hasPermission(PERM_CREATE_ACTIVITY) ? 'ok' : 'forbidden'
  }

  // The server's name for a room's activity, or its id when the catalog lacks it.
  const activityNameOf = (room) =>
    activityCatalog.find((a) => a.id === room?.activity_id)?.name ?? room?.activity_id ?? ''

  // A room by id: our session's live copy when we are in it, else the room list's.
  const roomOf = (roomId) => activitySessions.get(roomId)?.state.room ?? findRoom(rooms, roomId)

  // Opened pinned: a preview tab goes when another tab is chosen, and that
  // would leave the room.
  const openActivityTab = (roomId) =>
    dispatchTabs({ type: 'open', content: { kind: 'activity', ref: roomId }, pinned: true })

  // Focuses this client's tab of the room, wherever it is; false when there is none.
  const focusActivityTab = (roomId) => {
    const tab = Object.values(layout.tabs).find((t) => t.kind === 'activity' && t.ref === roomId)
    if (!tab) return false
    dispatchTabs({ type: 'activate', tabId: tab.id })
    return true
  }

  // Resolves the new room's id, or undefined when it could not be opened.
  const handleStartActivity = async (channelId, activityId) => {
    try {
      const opened = await openRoom(channelId, activityId)
      activitySessions.join(opened.room, opened)
      openActivityTab(opened.room.id)
      return opened.room.id
    } catch (err) {
      showError(ROOM_OPEN_ERRORS.get(err.code) ?? err.message, err)
    }
  }

  // Ticket requests in flight, so a second click does not replace the first ticket.
  const joiningRoomsRef = useRef(new Set())
  const handleJoinRoom = async (roomId) => {
    if (focusActivityTab(roomId) || joiningRoomsRef.current.has(roomId)) return
    const room = findRoom(rooms, roomId)
    if (!room) return
    joiningRoomsRef.current.add(roomId)
    try {
      const ticket = await roomTicket(roomId)
      activitySessions.join(room, ticket)
      openActivityTab(roomId)
    } catch (err) {
      showError(err.message, err)
    } finally {
      joiningRoomsRef.current.delete(roomId)
    }
  }

  // Watch together on a chat embed: the video goes to this client's
  // Watch Together room in the channel, else to the oldest open one, joined as
  // a card's Join does, else to a new one, opened as the menu does. Resolves
  // 'added' when it went to a room this client was already in.
  const handleWatchTogether = async (channelId, videoId, title) => {
    const open = roomsInChannel(rooms, channelId).filter((r) => r.activity_id === WATCH_TOGETHER)
    const inRoom = open.find((r) => activitySessions.get(r.id))
    let roomId = inRoom?.id
    if (!roomId && open.length) {
      roomId = open[0].id
      await handleJoinRoom(roomId)
    } else if (!roomId && activityAccessIn(channelId) === 'ok') {
      roomId = await handleStartActivity(channelId, WATCH_TOGETHER)
    }
    const controller = roomId ? activitySessions.get(roomId) : null
    if (!controller) return null
    const error = await addVideo(controller, videoId, title)
    if (error) {
      showError(error)
      return null
    }
    return inRoom ? 'added' : null
  }

  // Force closes a room. Success needs nothing here: the closed frame and
  // ActivityRoomClosed bring the banner.
  const handleEndActivity = (roomId) => endRoom(roomId).catch((err) => showError(err.message, err))
  // The room whose End activity is waiting on its confirmation.
  const [endingRoom, setEndingRoom] = useState(null)
  const cancelEndActivity = useCallback(() => setEndingRoom(null), [])
  // Whether the viewer may end a room: its creator, or a moderator of its channel (never a DM).
  const canEndRoom = (room) =>
    room != null && (String(room.creator) === String(client?.id) || canModerateIn(room.channel_id))

  // #endregion

  // #region ─── Tab close guard and navigation ────────────────────────
  // Tab closes go through here: one that would take the last tab of a room the
  // viewer is seated in mid-round asks first. The room's bundle says when that
  // is (its `status` message), since the shell does not read the view.
  const layoutRef = useRef(layout)
  useEffect(() => {
    layoutRef.current = layout
  }, [layout])
  const [pendingTabClose, setPendingTabClose] = useState(null)
  const guardedDispatchTabs = useCallback((action) => {
    if (CLOSE_ACTIONS.has(action.type)) {
      const before = layoutRef.current
      const after = activityRefs(tabsReducer(before, action))
      const forfeits = [...activityRefs(before)].some((roomId) => {
        if (after.has(roomId)) return false
        const state = activitySessions.get(roomId)?.state
        return !!state?.busy && state.status !== 'closed' && state.status !== 'failed'
      })
      if (forfeits) return setPendingTabClose(action)
    }
    dispatchTabs(action)
  }, [])
  const cancelTabClose = useCallback(() => setPendingTabClose(null), [])
  const confirmTabClose = () => {
    const action = pendingTabClose
    setPendingTabClose(null)
    if (action) dispatchTabs(action)
  }

  // Single-click a channel: its chat. The joined channel's is the connected
  // group's Chat tab.
  const handlePreviewChannel = (channelId) => openTab('chat', channelId)

  // Single-click a client: their summary/profile.
  const handleShowClientSummary = (userId) => openTab('client', userId)

  // Right-click a channel → Channel Details, or a header's icon chip.
  const handleShowChannelSummary = (channelId) => openTab('channel-details', channelId)

  // Server menu → View server traffic / View server summary.
  // Pinned: an unpinned traffic tab is the home tab, which goes as soon as the
  // pane holds anything else.
  const handleViewServerTraffic = () =>
    dispatchTabs({ type: 'open', content: { kind: 'server-traffic' }, pinned: true })
  const handleViewServerSummary = () => openTab('server-summary')

  // Open the DM an inbox alert points at: the channel itself when we know it
  // (so a group DM's alert opens the group), else the 1:1 with its sender.
  // Viewing clears the alert.
  const handleOpenDmNotification = (n) => {
    if (n.channelId != null && channels.some((c) => c.id === n.channelId && c.type === 'dm')) {
      openTab('chat', n.channelId)
    } else if (n.authorId != null) {
      handleOpenDm(n.authorId)
    }
  }

  // Open the channel a bell notification (e.g. a mention) points at.
  const handleOpenNotification = (n) => {
    if (n.channelId != null) openTab('chat', n.channelId)
  }

  // A click on a desktop notification opens what it is about; main has already
  // brought Pylon forward. One from another server (or with no target) does no
  // more. The handlers are new every render, so the listener reads them here.
  const osNotifyClickRef = useRef(null)
  useEffect(() => {
    osNotifyClickRef.current = {
      host: connectedHost,
      openDm: handleOpenDmNotification,
      openChannel: handleOpenNotification
    }
  })
  useEffect(
    () =>
      onOsNotificationActivate((target) => {
        const click = osNotifyClickRef.current
        if (!click || target?.server !== click.host) return
        if (target.kind === 'dm') {
          click.openDm({ channelId: target.channelId, authorId: target.authorId })
        } else if (target.kind === 'channel') {
          click.openChannel({ channelId: target.channelId })
        }
      }),
    []
  )

  // Reading a channel takes its DM, mention and poke notifications away: when it
  // comes on screen, and when the window gains focus while it is on screen.
  const osShownChatIdsRef = useRef(new Set())
  useEffect(() => {
    for (const id of visibleChatChannelIds) {
      if (osShownChatIdsRef.current.has(id)) continue
      for (const key of channelPopupKeys(id)) closeOsNotification(key)
    }
    osShownChatIdsRef.current = visibleChatChannelIds
  }, [visibleChatChannelIds])
  useEffect(() => {
    const onFocus = () => {
      for (const id of visibleChatChannelIdsRef.current) {
        for (const key of channelPopupKeys(id)) closeOsNotification(key)
      }
    }
    window.addEventListener('focus', onFocus)
    return () => window.removeEventListener('focus', onFocus)
  }, [])

  // The connected group follows our roster channel. It is held through the
  // brief channel-less roster right after a reconnect (as the voice session's
  // reconcile is) and re-checked when the recovery ends.
  useEffect(() => {
    if (selfChannelId == null && isReconnectRecovering()) return
    const focus = selfChannelId != null && streamsFocusPendingRef.current ? 'streams' : undefined
    if (selfChannelId != null) streamsFocusPendingRef.current = false
    dispatchTabs({ type: 'setConnected', channelId: selfChannelId, focus })
  }, [selfChannelId, recoveryEpoch, isReconnectRecovering])

  // #endregion

  // #region ─── Tab persistence ───────────────────────────────────────
  // Restore this server's saved tabs on connect; a disconnect starts over.
  // `tabsHost` holds saving back until the restored layout is in place.
  const [tabsHost, setTabsHost] = useState(null)
  useEffect(() => {
    streamsFocusPendingRef.current = false
    if (!token || !connectedHost) {
      dispatchTabs({ type: 'reset' })
      setTabsHost(null)
      return
    }
    dispatchTabs({ type: 'hydrate', persisted: loadTabLayout(connectedHost) })
    restoredPruneRef.current = true
    setTabsHost(connectedHost)
  }, [token, connectedHost])

  const persistedTabs = JSON.stringify(toPersisted(layout))
  useEffect(() => {
    if (tabsHost) saveTabLayout(tabsHost, JSON.parse(persistedTabs))
  }, [tabsHost, persistedTabs])

  // An image or file opened from a Files tab goes with that tab: closed,
  // replaced in place, or swapped out of view in its pane.
  const shownFilesSources = layout.panes
    .map((p) => layout.tabs[p.activeTabId])
    .filter((t) => t?.kind === 'files')
    .map(filesSource)
    .join('\n')
  useEffect(() => {
    const shown = new Set(shownFilesSources.split('\n'))
    const keep = (viewer) => (viewer && !shown.has(viewer.source) ? null : viewer)
    setFilesViewerImage(keep)
    setFilesViewerFile(keep)
  }, [shownFilesSources])

  // #endregion

  // #region ─── DMs: open, poke, call, decline ────────────────────────
  // Get-or-create the 1:1 DM channel with another user and make it known to
  // `channels`, returning its id. Idempotent server-side.
  const ensureDmChannel = useCallback(
    async (userId) => {
      // Array so the same endpoint creates a group chat later; today opening a
      // DM only ever sends one recipient.
      const res = await authFetch(
        `${apiBase()}/channels/dm`,
        jsonInit('POST', { recipient_ids: [userId] })
      )
      await throwIfError(res)
      const channel = await res.json()
      if (channel?.id == null) return null
      // Stamp the recipients/type we know from the click so the header resolves to
      // the other user's name regardless of the server's channel shape. Merge onto
      // any existing entry: the server's Ready/ChannelCreated may have already added
      // this channel in its bare shape, and our stamp needs to win.
      const dm = { ...channel, type: 'dm', recipients: [client?.id, userId] }
      // The response was composed before whatever the socket has delivered
      // since, so a channel the socket already gave us keeps its own newest
      // message id.
      setChannels((prev) =>
        prev.some((c) => c.id === dm.id)
          ? prev.map((c) => {
              if (c.id !== dm.id) return c
              const last_message_id =
                'last_message_id' in c ? c.last_message_id : dm.last_message_id
              return { ...c, ...dm, last_message_id }
            })
          : [...prev, dm]
      )
      return dm.id
    },
    [token, client]
  )

  // Open (or create) a 1:1 DM and open its chat. DMs are just 'dm' channels,
  // so they open in the same preview tab as a channel.
  const handleOpenDm = useCallback(
    async (userId) => {
      if (!userId || userId === client?.id) return
      try {
        const id = await ensureDmChannel(userId)
        // The tab prune drops tabs of channels not in `channels`, but
        // ensureDmChannel has already registered it, so this is safe.
        if (id != null) dispatchTabs({ type: 'open', content: { kind: 'chat', ref: id } })
      } catch (err) {
        showError(`Failed to open direct message: ${err.message}`, err)
      }
    },
    [client, ensureDmChannel]
  )

  // Poke a client: a poke message (with the note, if any) in our 1:1 DM with
  // them, which the server creates on first use, then open that DM. The poke
  // reaches the feed through its MessageCreated, as a sent message does.
  const handlePoke = useCallback(
    async (userId, message) => {
      if (!userId || userId === client?.id) return
      try {
        const res = await authFetch(
          `${apiBase()}/clients/${userId}/poke`,
          jsonInit('POST', { content: (message || '').trim() || null })
        )
        await throwIfError(res)
        const poke = await res.json()
        if (poke?.channel_id == null) return
        // A DM this poke created may not be merged from its ChannelCreated yet;
        // registering it keeps its tab from being pruned as unknown.
        const dm = { id: poke.channel_id, type: 'dm', recipients: [client?.id, userId] }
        setChannels((prev) => (prev.some((c) => c.id === dm.id) ? prev : [...prev, dm]))
        dispatchTabs({ type: 'open', content: { kind: 'chat', ref: dm.id } })
      } catch (err) {
        if (err.status === 429) showWarning(err.message)
        else showError(`Failed to poke: ${err.message}`, err)
      }
    },
    [client, showError, showWarning]
  )

  // A move between a call and another channel or call, waiting on the
  // confirmation that it leaves the one we are in: { kind, toId, to, args },
  // `kind` and `args` naming the action so that confirming runs it on the state
  // of that moment. Dropped once we are in another channel or none, which is no
  // longer what was asked about.
  const [pendingMove, setPendingMove] = useState(null)
  const cancelPendingMove = useCallback(() => setPendingMove(null), [])
  useEffect(() => setPendingMove(null), [voice.channelId])
  // Run a voice move now, or ask first when it would leave a call, or a channel
  // for a call. Going from one voice channel to another never asks. With a
  // switch in flight there is nothing to ask about yet: what we are in is
  // already being left.
  const requestMove = (kind, toId, to, ...args) => {
    const isDm = (id) => channels.find((c) => c.id === id)?.type === 'dm'
    const leaves =
      voice.channelId != null && voice.pendingChannelId == null && voice.channelId !== toId
    // Calling someone for the first time creates the DM, so there is no id yet.
    const asks = leaves && (kind === 'user' || isDm(toId) || isDm(voice.channelId))
    if (asks) setPendingMove({ kind, toId, to, args })
    else runMove(kind, args)
  }
  const runMove = (kind, args) => {
    if (kind === 'channel') void voice.join(...args)
    else if (kind === 'dm') startDmCall(...args)
    else if (kind === 'user') void callUser(...args)
    else joinAndWatch(...args)
  }
  const confirmPendingMove = () => {
    setPendingMove(null)
    if (pendingMove) runMove(pendingMove.kind, pendingMove.args)
  }

  // Join a voice channel (the sidebar's double-click, a profile's Join).
  const handleJoinChannel = (channelId) =>
    requestMove('channel', channelId, channelName(channelOf(channelId)), channelId)

  // Start or join a DM's call. Starting one rings every online participant,
  // which only shows here as the local "Ringing…".
  // `tab`: the DM's chat tab the call was started from.
  const handleJoinDmCall = (dm, tab) => requestMove('dm', dm.id, channelName(dm), dm, tab)
  const startDmCall = (dm, tab) => {
    // Starting or joining a call from a preview tab pins it.
    if (tab && !tab.pinned) dispatchTabs({ type: 'pin', tabId: tab.id })
    if (!clients.some((c) => c.channel_id === dm.id)) {
      const online = dmOthers(dm, client?.id)
        .map((o) => o.id)
        .filter((id) => statusOf(presences[id]) !== 'offline')
      setOutgoingRings({ channelId: dm.id, rings: startOutgoing(new Map(), online, Date.now()) })
    }
    voice.join(dm.id)
  }

  // Call a client from their context menu: open our 1:1 DM with them (created on
  // first use) and start its call, or join it if one is already running. The
  // chat tab opens pinned, as starting a call from a preview tab pins it.
  const handleCallUser = (userId) => {
    if (!userId || userId === client?.id) return
    const dm = channels.find((c) => {
      const others = c.type === 'dm' ? dmOthers(c, client?.id) : []
      return others.length === 1 && others[0].id === userId
    })
    requestMove('user', dm?.id, nameOf(userId) ?? 'Someone', userId)
  }
  const callUser = async (userId) => {
    let id
    try {
      id = await ensureDmChannel(userId)
    } catch (err) {
      showError(`Failed to start the call: ${err.message}`, err)
      return
    }
    if (id == null) return
    dispatchTabs({ type: 'open', content: { kind: 'chat', ref: id }, pinned: true })
    // Already in (or joining) this call: the open tab is all there is to do.
    // While another switch is in flight the composer's call button is disabled
    // too, since a second move would race it.
    if (voice.channelId === id || voice.pendingChannelId != null) return
    startDmCall({ id, type: 'dm', recipients: [client?.id, userId] })
  }

  // Watch someone's screen share from outside its channel (their profile's
  // "Join and watch"). The tile only exists inside the channel, so this joins
  // it, as the sidebar's double-click or a DM's call button would, and the
  // effect below focuses the tile once the session is there and has it. The
  // wait ends early when the session heads anywhere else or the stream ends
  // (pendingWatchStep), and after JOIN_WATCH_TIMEOUT_MS at the latest.
  const pendingWatchRef = useRef(null)
  const dropPendingWatch = () => {
    clearTimeout(pendingWatchRef.current?.timer)
    pendingWatchRef.current = null
  }
  const handleJoinAndWatch = (channelId, clientId) => {
    const channel = visibleChannels.find((c) => c.id === channelId)
    if (channel) requestMove('watch', channelId, channelName(channel), channelId, clientId)
  }
  const joinAndWatch = (channelId, clientId) => {
    const channel = visibleChannels.find((c) => c.id === channelId)
    if (!channel) return
    dropPendingWatch()
    pendingWatchRef.current = {
      channelId,
      clientId,
      timer: setTimeout(dropPendingWatch, JOIN_WATCH_TIMEOUT_MS)
    }
    if (channel.type === 'dm') startDmCall(channel)
    else voice.join(channelId)
  }
  useEffect(() => {
    const pending = pendingWatchRef.current
    if (!pending) return
    const step = pendingWatchStep(pending, {
      sessionChannelId: voice.pendingChannelId ?? voice.channelId,
      connectedChannelId: layout.connected?.channelId ?? null,
      liveStreams,
      streams: allVideoStreams
    })
    if (step === 'wait') return
    dropPendingWatch()
    if (step !== 'drop') focusTile(step.tileId)
    // Re-checked when what the wait depends on moves; focusTile is a fresh
    // closure every render and would re-run this on each one.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [voice.channelId, voice.pendingChannelId, layout, liveStreams, allVideoStreams])

  // Ring one participant who isn't in the DM's call (the call bar's Ring).
  const handleRingParticipant = async (dmId, userId) => {
    const name = clients.find((c) => c.id === userId)?.name || 'Someone'
    try {
      const res = await authFetch(
        `${apiBase()}/channels/${dmId}/call/ring`,
        jsonInit('POST', { recipient_ids: [userId] })
      )
      await throwIfError(res)
      const rung = (await res.json())?.rung || []
      if (rung.length) {
        setOutgoingRings((prev) => ({
          channelId: dmId,
          rings: startOutgoing(prev.channelId === dmId ? prev.rings : new Map(), rung, Date.now())
        }))
      }
      if (!rung.includes(userId)) showToast(`${name} is not available`)
    } catch (err) {
      if (err.status === 429) showWarning(err.message)
      else showError(`Failed to ring ${name}: ${err.message}`, err)
    }
  }

  // Answer a ring: join its call (leaving any other) and open the DM's tab,
  // which folds into the call's group once the roster lands.
  const handleAnswerCall = (channelId) => {
    voice.join(channelId)
    dispatchTabs({ type: 'open', content: { kind: 'chat', ref: channelId } })
  }

  const handleDeclineCall = async (channelId) => {
    commitRings(
      applyRingEnded(ringsRef.current, { channel_id: channelId, reason: 'declined' }).rings
    )
    try {
      const res = await authFetch(`${apiBase()}/channels/${channelId}/call/decline`, {
        method: 'POST'
      })
      await throwIfError(res)
    } catch (err) {
      showError(`Failed to decline the call: ${err.message}`, err)
    }
  }

  // #endregion

  // #region ─── Roster upkeep effects ─────────────────────────────────
  // Load the server's role list once per connection. It feeds both the Assign
  // Role menu and our own permission computation (which gates kick/ban below).
  // The list includes @everyone, which every member holds: its permissions are
  // kept apart so no role menu, filter or picker lists it.
  useEffect(() => {
    if (!token) {
      setRoles([])
      setEveryonePermissions(0n)
      return
    }
    authFetch(`${apiBase()}/roles`)
      .then((res) => res.json())
      .then((data) => {
        const list = Array.isArray(data) ? data : []
        const everyone = list.find((r) => String(r.id) === EVERYONE_ROLE_ID)
        setEveryonePermissions(toBits(everyone?.permissions))
        setRoles(list.filter((r) => r !== everyone))
      })
      .catch((err) => console.error('Failed to load roles:', err))
  }, [token])

  // Load the server's vanity groups once per connection; VanityCreated/
  // VanityDeleted events keep the list current afterwards. Icons come back as
  // /files/… paths, resolved against the active host like avatars.
  useEffect(() => {
    if (!token) {
      setVanity([])
      return
    }
    authFetch(`${apiBase()}/vanity`)
      .then((res) => res.json())
      .then((data) =>
        setVanity(
          Array.isArray(data) ? data.map((v) => ({ ...v, avatar: assetUrl(v.avatar) })) : []
        )
      )
      .catch((err) => console.error('Failed to load vanity groups:', err))
  }, [token])

  // Load what a room can be opened for once per connection.
  useEffect(() => {
    if (!token) {
      setActivityCatalog([])
      return
    }
    listActivities()
      .then(setActivityCatalog)
      .catch((err) => console.error('Failed to load activities:', err))
  }, [token])

  // The sessions follow the room list: a room gone from it is over.
  useEffect(() => {
    activitySessions.syncRooms(rooms)
  }, [rooms])

  // #endregion

  // #region ─── Derived: moderation permissions ───────────────────────
  const canKickMembers = hasPermission(PERM_KICK_MEMBERS)
  const canBanMembers = hasPermission(PERM_BAN_MEMBERS)
  const canMuteMembers = hasPermission(PERM_MUTE_MEMBERS)
  // Giving and taking roles and server groups both need MANAGE_ROLES.
  const canManageRoles = hasPermission(PERM_MANAGE_ROLES)
  const canCreateInvites = hasPermission(PERM_CREATE_INVITES)
  // The Server settings tab: its registration section needs ADMINISTRATOR, its
  // invites CREATE_INVITES.
  const canManageServer = isAdmin || canCreateInvites
  // Editing a channel's permission overwrites needs MANAGE_CHANNELS or
  // MANAGE_ROLES (or admin). The server is authoritative; this only gates the UI.
  const canManageChannels = hasPermission(PERM_MANAGE_CHANNELS | PERM_MANAGE_ROLES)
  // Renaming, the user limit and deleting need MANAGE_CHANNELS itself.
  const canEditChannels = hasPermission(PERM_MANAGE_CHANNELS)

  const handleOpenServerAdmin = useCallback(() => {
    dispatchTabs({ type: 'open', content: { kind: 'server-admin' } })
  }, [])

  // Tabs whose subject is gone: a channel deleted or hidden from us, a client
  // who left, the ban list once we lack BAN_MEMBERS. Waits for this
  // connection's Ready (and the role list, for bans) so a restored layout isn't
  // pruned against the empty lists of a fresh connection.
  const rolesLoaded = roles.length > 0
  useEffect(() => {
    if (!rosterReady) return
    const subjects = {
      channelIds: new Set(visibleChannels.map((c) => c.id)),
      clientIds: new Set(clients.map((c) => c.id)),
      bansGone: rolesLoaded && !canBanMembers,
      adminGone: rolesLoaded && !canManageServer
    }
    const gone = (tab) => tabSubjectGone(tab, subjects)
    const fallback = restoredPruneRef.current ? 'first' : undefined
    if (rolesLoaded) restoredPruneRef.current = false
    dispatchTabs({ type: 'pruneBy', predicate: gone, fallback })
  }, [rosterReady, visibleChannels, clients, rolesLoaded, canBanMembers, canManageServer])

  // #endregion

  // #region ─── Moderation: roles and vanity ──────────────────────────
  // Assign / remove a role. role_ids is updated on success (not optimistically),
  // so a server rejection — e.g. missing MANAGE_ROLES — doesn't leave a stale
  // checkmark in the menu. The server may also broadcast ClientModified with
  // role_ids, which the events handler merges for everyone else.
  const handleAssignRole = useCallback(
    async (clientId, roleId) => {
      const roleName = roles.find((r) => r.id === roleId)?.name ?? 'role'
      const clientName = clients.find((c) => c.id === clientId)?.name ?? 'user'
      const apply = () => {
        setClients((prev) =>
          prev.map((c) =>
            c.id === clientId && !(c.role_ids || []).includes(roleId)
              ? { ...c, role_ids: [...(c.role_ids || []), roleId] }
              : c
          )
        )
        showSuccess(`Assigned "${roleName}" to ${clientName}`)
      }
      try {
        const res = await authFetch(`${apiBase()}/clients/${clientId}/roles/${roleId}`, {
          method: 'PUT'
        })
        await throwIfError(res)
        apply()
      } catch (err) {
        showError(`Failed to assign role: ${err.message}`, err)
      }
    },
    [token, roles, clients, showError, showSuccess]
  )

  const handleRemoveRole = useCallback(
    async (clientId, roleId) => {
      const roleName = roles.find((r) => r.id === roleId)?.name ?? 'role'
      const clientName = clients.find((c) => c.id === clientId)?.name ?? 'user'
      const apply = () => {
        setClients((prev) =>
          prev.map((c) =>
            c.id === clientId
              ? { ...c, role_ids: (c.role_ids || []).filter((r) => r !== roleId) }
              : c
          )
        )
        // Green like assign: a revocation we carried out is a success — red is
        // reserved for actions taken against us (see the ClientModified diff).
        showSuccess(`Revoked "${roleName}" from ${clientName}`)
      }
      try {
        const res = await authFetch(`${apiBase()}/clients/${clientId}/roles/${roleId}`, {
          method: 'DELETE'
        })
        await throwIfError(res)
        apply()
      } catch (err) {
        showError(`Failed to remove role: ${err.message}`, err)
      }
    },
    [token, roles, clients, showError, showSuccess]
  )

  // Create a vanity group (name + optional icon data URL). The server
  // broadcasts VanityCreated — echoed back to us too — which is what adds it
  // to the list, so nothing is applied locally here.
  const handleCreateVanityGroup = useCallback(
    async (name, avatar) => {
      try {
        const res = await authFetch(
          `${apiBase()}/vanity`,
          jsonInit('POST', { type: 'group', name, ...(avatar ? { avatar } : {}) })
        )
        await throwIfError(res)
        showSuccess(`Created group "${name}"`)
      } catch (err) {
        showError(`Failed to create group: ${err.message}`, err)
      }
    },
    [token, showError, showSuccess]
  )

  // Assign / remove a vanity group on a client. Mirrors roles: vanity_ids is
  // updated on success (not optimistically); the server broadcasts
  // ClientModified with vanity_ids, which the events handler merges for
  // everyone else.
  const handleToggleVanity = useCallback(
    async (clientId, vanityId, assign) => {
      const groupName = vanity.find((v) => v.id === vanityId)?.name ?? 'group'
      const clientName = clients.find((c) => c.id === clientId)?.name ?? 'user'
      try {
        const res = await authFetch(`${apiBase()}/clients/${clientId}/vanity/${vanityId}`, {
          method: assign ? 'PUT' : 'DELETE'
        })
        await throwIfError(res)
        setClients((prev) =>
          prev.map((c) => {
            if (c.id !== clientId) return c
            const ids = (c.vanity_ids || []).filter((id) => id !== vanityId)
            return { ...c, vanity_ids: assign ? [...ids, vanityId] : ids }
          })
        )
        showSuccess(
          assign
            ? `Assigned "${groupName}" to ${clientName}`
            : `Removed "${groupName}" from ${clientName}`
        )
      } catch (err) {
        showError(`Failed to update group: ${err.message}`, err)
      }
    },
    [token, vanity, clients, showError, showSuccess]
  )

  // #endregion

  // #region ─── Moderation: kick, ban, unban ──────────────────────────
  // Admin moderation. The backend designates the first user to enter a server as
  // admin and enforces these; non-admins just get an error toast. The kicked/
  // banned user leaving is broadcast back as a normal roster removal.
  const handleKickUser = useCallback(
    async (userId, reason) => {
      if (!userId || userId === client?.id) return
      try {
        const res = await authFetch(
          `${apiBase()}/clients/${userId}/kick`,
          jsonInit('POST', reason ? { reason } : {})
        )
        await throwIfError(res)
      } catch (err) {
        showError(`Failed to kick user: ${err.message}`, err)
      }
    },
    [client, token, showError]
  )

  // The current ban list (BanApiObject[] = { reason, user }). Banned users are
  // surfaced in the Users roster so they can be unbanned; refreshed after our
  // own ban/unban actions since those change the list. Gated on canBanMembers —
  // the server 403s the fetch for anyone else, so don't fire a guaranteed-
  // forbidden request on every join (it re-runs if our roles later allow it).
  const refreshBans = useCallback(() => {
    if (!token || !canBanMembers) {
      setBans([])
      return
    }
    authFetch(`${apiBase()}/bans`)
      .then((res) => res.json())
      .then((data) => setBans(Array.isArray(data) ? data : []))
      .catch((err) => console.error('Failed to load bans:', err))
  }, [token, canBanMembers])

  useEffect(() => {
    refreshBans()
  }, [refreshBans])

  // Bans with each user's avatar resolved against the active host, for the Ban
  // List popup.
  const resolvedBans = useMemo(
    () => bans.map((b) => ({ ...b, user: { ...b.user, avatar: assetUrl(b.user.avatar) } })),
    [bans]
  )

  // Banned users, shaped like roster clients (resolved avatar) so ClientIndicator
  // can render them. Marked via the returned id set below.
  const bannedUsers = useMemo(() => resolvedBans.map((b) => b.user), [resolvedBans])

  // Open the Ban List, refetching so it reflects bans made by other moderators
  // (only our own ban/unban actions and ClientBanned events update it otherwise).
  const handleOpenBanList = useCallback(() => {
    refreshBans()
    dispatchTabs({ type: 'open', content: { kind: 'bans' } })
  }, [refreshBans])

  // durationSeconds 0 = permanent (server default); reason optional. The API takes ms.
  const handleBanUser = useCallback(
    async (userId, { durationSeconds = 0, reason } = {}) => {
      if (!userId || userId === client?.id) return
      try {
        const body = { duration_ms: durationSeconds * 1000 }
        if (reason) body.reason = reason
        const res = await authFetch(`${apiBase()}/bans/${userId}`, jsonInit('PUT', body))
        await throwIfError(res)
        refreshBans()
      } catch (err) {
        showError(`Failed to ban user: ${err.message}`, err)
      }
    },
    [client, token, showError, refreshBans]
  )

  // Lift a ban. No self-guard (unbanning yourself is a harmless no-op) and no
  // local roster change — a banned client isn't connected, so there's nothing to
  // update here; the server just clears the ban entry.
  const handleUnbanUser = useCallback(
    async (userId) => {
      if (!userId) return
      try {
        const res = await authFetch(`${apiBase()}/bans/${userId}`, {
          method: 'DELETE'
        })
        await throwIfError(res)
        refreshBans()
      } catch (err) {
        showError(`Failed to unban user: ${err.message}`, err)
      }
    },
    [token, showError, refreshBans]
  )

  // #endregion

  // #region ─── Own profile (avatar, nickname) ────────────────────────
  // Edit our own profile: our row changes at once, then PATCH /clients/self, which
  // the server broadcasts to everyone else as ClientModified.
  // `patch` is { avatar }, { nickname } and/or { about }; `local` is how it maps
  // onto our client row (the server calls it nickname, the roster renders it as
  // `name`).
  const patchSelf = useCallback(
    async (patch, local, label) => {
      const selfId = client?.id
      setClients((prev) => prev.map((c) => (c.id === selfId ? { ...c, ...local } : c)))
      try {
        const res = await authFetch(`${apiBase()}/clients/self`, jsonInit('PATCH', patch))
        await throwIfError(res)
      } catch (err) {
        showError(`Failed to set ${label}: ${err.message}`, err)
      }
    },
    [client, token]
  )

  // avatar is a `data:image/...;base64,...` string, or null to remove it.
  const handleSetAvatar = useCallback(
    (avatar) => {
      if (avatar === undefined) return
      patchSelf({ avatar }, { avatar }, 'avatar')
    },
    [patchSelf]
  )

  // Display name shown to other clients; decoupled from the login username.
  const handleSetNickname = useCallback(
    (nickname) => {
      const name = nickname.trim()
      if (!name) return
      patchSelf({ nickname: name }, { name }, 'nickname')
    },
    [patchSelf]
  )

  // The About me on our profile: its text, or null to remove it.
  const handleSetAbout = useCallback(
    (about) => {
      if (about === undefined) return
      patchSelf({ about }, { about }, 'about')
    },
    [patchSelf]
  )

  // #endregion

  // #region ─── Chat history ──────────────────────────────────────────
  // Empty the feed (a new connection, or none): every request still out is
  // dropped with it.
  const clearLanding = (channelId, nonce = null) => {
    setLandings((prev) => {
      const current = prev[channelId]
      if (!current || (nonce != null && current.nonce !== nonce)) return prev
      const next = { ...prev }
      delete next[channelId]
      return next
    })
  }

  const clearChatFeed = () => {
    for (const entry of historyRef.current.values()) {
      entry.gen++
      entry.loading = null
    }
    setChatFeed(EMPTY_CHAT_FEED)
    setLandings({})
  }

  // After a load that reaches the present: a live message that came in while it
  // was out may be missing from it, so when any did, page forward from
  // `afterStart` until a page comes back empty (at most CATCH_UP_ROUNDS).
  // A full page would leave the window short of the present, where live
  // messages are not taken; `reload` (a fresh newest page) is asked for instead.
  const catchUpToPresent = async (channelId, gen, arrivalsBefore, afterStart, reload) => {
    if (historyEntry(historyRef.current, channelId).arrivals === arrivalsBefore) return
    let after = afterStart
    if (after == null) return reload()
    for (let round = 0; round < CATCH_UP_ROUNDS && after != null; round++) {
      const messages = await fetchChannelMessages(channelId, { limit: PAGE_SIZE, after })
      if (!isCurrentLoad(historyRef.current, channelId, gen)) return
      const page = (messages || []).map(messageFromApi)
      if (isFullPage(page)) return reload()
      const from = after
      setChatFeed((state) => applyNewerPage(state, channelId, page, from).state)
      if (!page.length) return
      after = newerMessageId(after, newestIdIn(page, channelId))
    }
  }

  // The newest page of a channel's history. It replaces what the feed holds
  // for the channel, apart from messages that arrive live meanwhile.
  const loadChannelHistory = useCallback(
    (channelId) => {
      if (!token || channelId == null) return
      const load = () => {
        const entry = historyEntry(historyRef.current, channelId)
        const gen = ++entry.gen
        const { arrivals } = entry
        const heldNewest = newestIdIn(feedRef.current, channelId)
        entry.loading = 'latest'
        setChatFeed((state) => startLoad(state, channelId, 'latest'))
        fetchChannelMessages(channelId, { limit: PAGE_SIZE })
          .then((messages) => {
            if (!isCurrentLoad(historyRef.current, channelId, gen)) return
            entry.loading = null
            const page = (messages || []).map(messageFromApi)
            // A poll the page replaces keeps any newer state that came in live.
            setChatFeed((state) =>
              applyLatestPage(state, channelId, keepNewerPolls(page, state.feed), heldNewest)
            )
            const newest = newerMessageId(
              newestIdIn(page, channelId),
              newestIdIn(feedRef.current, channelId)
            )
            catchUpToPresent(channelId, gen, arrivals, newest, load).catch((err) =>
              console.error('Failed to catch up on chat history:', err)
            )
          })
          .catch((err) => {
            console.error('Failed to load chat history:', err)
            if (!isCurrentLoad(historyRef.current, channelId, gen)) return
            entry.loading = null
            const hasRows = newestIdIn(feedRef.current, channelId) != null
            setChatFeed((state) => failLoad(state, channelId, hasRows ? null : 'latest'))
            if (hasRows) showError("Couldn't load the latest messages.", err)
          })
      }
      load()
    },
    [token, showError]
  )

  // Scroll-up paging: the page before the oldest message held for the channel.
  // One request per channel at a time.
  const loadOlderMessages = useCallback(
    (channelId) => {
      if (!token || channelId == null) return
      const entry = historyEntry(historyRef.current, channelId)
      if (entry.loading) return
      const before = oldestIdIn(feedRef.current, channelId)
      if (before == null) return
      const { gen } = entry
      entry.loading = 'older'
      setChatFeed((state) => startLoad(state, channelId, 'older'))
      fetchChannelMessages(channelId, { limit: PAGE_SIZE, before })
        .then((messages) => {
          if (!isCurrentLoad(historyRef.current, channelId, gen)) return
          entry.loading = null
          const page = (messages || []).map(messageFromApi)
          setChatFeed((state) => applyOlderPage(state, channelId, page, before).state)
        })
        .catch((err) => {
          console.error('Failed to load older messages:', err)
          if (!isCurrentLoad(historyRef.current, channelId, gen)) return
          entry.loading = null
          setChatFeed((state) => failLoad(state, channelId, 'older'))
        })
    },
    [token]
  )

  // Scroll-down paging in a window that stops short of the present: the page
  // after the newest message held. A short page reaches the present, so what
  // came in live while it was out is caught up on.
  const loadNewerMessages = (channelId) => {
    if (!token || channelId == null) return
    const entry = historyEntry(historyRef.current, channelId)
    if (entry.loading) return
    const after = newestIdIn(feedRef.current, channelId)
    if (after == null) return
    const { gen, arrivals } = entry
    entry.loading = 'newer'
    setChatFeed((state) => startLoad(state, channelId, 'newer'))
    fetchChannelMessages(channelId, { limit: PAGE_SIZE, after })
      .then((messages) => {
        if (!isCurrentLoad(historyRef.current, channelId, gen)) return
        entry.loading = null
        const page = (messages || []).map(messageFromApi)
        setChatFeed((state) => applyNewerPage(state, channelId, page, after).state)
        if (isFullPage(page)) return
        const newest = newerMessageId(after, newestIdIn(page, channelId))
        catchUpToPresent(channelId, gen, arrivals, newest, () =>
          loadChannelHistory(channelId)
        ).catch((err) => console.error('Failed to catch up on chat history:', err))
      })
      .catch((err) => {
        console.error('Failed to load newer messages:', err)
        if (!isCurrentLoad(historyRef.current, channelId, gen)) return
        entry.loading = null
        setChatFeed((state) => failLoad(state, channelId, 'newer'))
      })
  }

  // Back to the present from a window that stops short of it (the pill, or a
  // send): the newest page replaces the window.
  const jumpToPresent = (channelId) => {
    if (historyEntry(historyRef.current, channelId).loading === 'latest') return
    loadChannelHistory(channelId)
  }

  // Open a channel's chat at a message, or with `mode` 'unread' where its
  // unread part starts: `messageId` is then the read cursor, which may have
  // been deleted since. A message not held comes with the page around it,
  // which replaces the chat's window; the chat lands on it once it is shown.
  const landingNonceRef = useRef(0)
  const jumpToMessage = (channelId, messageId, mode = 'message') => {
    if (!channels.some((c) => c.id === channelId)) {
      showWarning("That message is in a channel you can't open.")
      return
    }
    if (!token || channelId == null) return
    // A chat already on screen (the unread bar's) stays in its own pane.
    if (!visibleChatChannelIds.has(channelId)) {
      dispatchTabs({ type: 'open', content: { kind: 'chat', ref: channelId } })
    }
    const land = (replaced) => {
      const next = { channelId, messageId, mode, replaced, nonce: ++landingNonceRef.current }
      setLandings((prev) => ({ ...prev, [channelId]: next }))
    }
    const held = feedRef.current.some(
      (e) => e.type === 'message' && e.channelId === channelId && e.id === messageId
    )
    const canUseHeld =
      held &&
      chatChannelIdsRef.current.has(channelId) &&
      (visibleChatChannelIds.has(channelId) || windowOf(feedWindowsRef.current, channelId).atLatest)
    if (canUseHeld) {
      land(false)
      return
    }
    const entry = historyEntry(historyRef.current, channelId)
    const gen = ++entry.gen
    const { arrivals } = entry
    // The chat's newest page, if one was on its way, was dropped for the jump.
    const reloadAfterFailure =
      entry.loading === 'latest' || !chatChannelIdsRef.current.has(channelId)
    // Also for whatever cancels the jump: a send, or the chat leaving the screen.
    entry.reloadAfterJump = reloadAfterFailure
    entry.loading = 'jump'
    setChatFeed((state) => startLoad(state, channelId, 'jump'))
    const giveUp = () => {
      entry.loading = null
      setChatFeed((state) => failLoad(state, channelId, null))
      if (reloadAfterFailure) loadChannelHistory(channelId)
    }
    fetchChannelMessages(channelId, { limit: PAGE_SIZE, around: messageId })
      .then((messages) => {
        if (!isCurrentLoad(historyRef.current, channelId, gen)) return
        const page = (messages || []).map(messageFromApi)
        if (mode !== 'unread' && !page.some((m) => m.id === messageId)) {
          giveUp()
          showWarning('That message no longer exists.')
          return
        }
        entry.loading = null
        const arrivedLive = entry.arrivals !== arrivals
        setChatFeed(
          (state) =>
            applyAroundPage(state, channelId, keepNewerPolls(page, state.feed), messageId, {
              anyTarget: true,
              arrivedLive
            }).state
        )
        if (page.length) land(true)
        if (isFullPage(page)) return
        catchUpToPresent(channelId, gen, arrivals, newestIdIn(page, channelId), () =>
          loadChannelHistory(channelId)
        ).catch((err) => console.error('Failed to catch up on chat history:', err))
      })
      .catch((err) => {
        console.error('Failed to load the messages around a jump:', err)
        if (!isCurrentLoad(historyRef.current, channelId, gen)) return
        giveUp()
        if (err?.status === 404) showWarning("That message is in a channel you can't open.")
        else showError("Couldn't load that message.", err)
      })
  }

  // A failed load's Retry: 'latest' (the first page), 'older' or 'newer'.
  const retryHistory = (channelId, edge) => {
    if (edge === 'older') loadOlderMessages(channelId)
    else if (edge === 'newer') loadNewerMessages(channelId)
    else loadChannelHistory(channelId)
  }

  // Load a chat's recent messages as it goes live (chatChannelIds: on screen,
  // or the joined channel's), so opening a channel shows what was said before;
  // every one again when the token changes. A new token is a new connection:
  // the feed is emptied first, before these loads start, so it never holds
  // the old connection's messages and never drops the new loads.
  const historyLoadedRef = useRef({ ids: new Set(), visible: new Set(), load: null })
  useEffect(() => {
    const prev = historyLoadedRef.current
    const newConnection = prev.load !== loadChannelHistory
    historyLoadedRef.current = {
      ids: chatChannelIds,
      visible: visibleChatChannelIds,
      load: loadChannelHistory
    }
    if (newConnection) clearChatFeed()
    // Drop a detached window, a jump still on its way and any pending landing
    // as soon as its chat leaves the screen, so re-opening it never flashes
    // the old window.
    for (const id of prev.visible) {
      if (visibleChatChannelIds.has(id)) continue
      const entry = historyEntry(historyRef.current, id)
      // A jump that had dropped a newest-page load leaves a live chat to load it again.
      const reload = entry.loading === 'jump' && entry.reloadAfterJump
      if (entry.loading === 'jump') {
        entry.gen++
        entry.loading = null
        setChatFeed((state) => failLoad(state, id, null))
      }
      clearLanding(id)
      if (!windowOf(feedWindowsRef.current, id).atLatest) {
        entry.gen++
        entry.loading = null
        setChatFeed((state) =>
          windowOf(state.windows, id).atLatest ? state : dropWindow(state, id)
        )
        if (chatChannelIds.has(id)) loadChannelHistory(id)
      } else if (reload && chatChannelIds.has(id)) {
        loadChannelHistory(id)
      }
    }
    for (const id of chatChannelIds) {
      const enteredChat = newConnection || !prev.ids.has(id)
      const enteredScreen = visibleChatChannelIds.has(id) && !prev.visible.has(id)
      if (!enteredChat && !enteredScreen) continue
      // A jump on its way brings its own window.
      if (historyEntry(historyRef.current, id).loading === 'jump') continue
      const detached = !windowOf(feedWindowsRef.current, id).atLatest
      if (!enteredChat && !detached) continue
      // A window left short of the present is not shown again: the chat opens
      // on its newest page, with no landing left over from before.
      if (detached) {
        setChatFeed((state) =>
          windowOf(state.windows, id).atLatest ? state : dropWindow(state, id)
        )
      }
      clearLanding(id)
      loadChannelHistory(id)
    }
  }, [chatChannelIds, visibleChatChannelIds, loadChannelHistory])

  // Load the saved server list from the main process on mount
  useEffect(() => {
    window.electron.ipcRenderer.invoke('get-servers').then((list) => {
      if (Array.isArray(list)) setServers(list)
    })
  }, [])

  // #endregion

  // #region ─── Saved servers and invite links ────────────────────────
  const saveServers = (list) => {
    setServers(list)
    window.electron.ipcRenderer.send('store-servers', list)
  }

  const handleAddServer = (server) => saveServers([...servers, server])

  const handleEditServer = (server) =>
    saveServers(servers.map((s) => (s.id === server.id ? { ...s, ...server } : s)))

  const handleRemoveServer = (id) => saveServers(servers.filter((s) => s.id !== id))

  // After Settings changes the password, so the saved login keeps working.
  const handlePasswordChanged = (password) => {
    if (connectedServer) {
      const { host, username } = connectedServer
      saveServers(
        servers.map((s) => (s.host === host && s.username === username ? { ...s, password } : s))
      )
    }
    showSuccess('Password changed')
  }

  // A pylon://join link the OS opened us with, { host, code }, held until
  // ServerMenu has opened the register form with it.
  const [joinRequest, setJoinRequest] = useState(null)
  useEffect(() => {
    const deepLink = window.api?.deepLink
    if (!deepLink) return
    const receive = (url) => {
      const parsed = parseInviteInput(url)
      if (parsed) setJoinRequest(parsed)
    }
    deepLink.getPending().then((url) => url && receive(url))
    return deepLink.onJoin(receive)
  }, [])
  const handleJoinConsumed = useCallback(() => setJoinRequest(null), [])

  // #endregion

  // #region ─── Channel administration ────────────────────────────────
  // One of our edits to an existing channel, sent by `request`. The server
  // broadcasts ChannelUpdated for every channel it changed, so nothing is applied
  // locally; success plays `sound` and toasts `success` under it. Resolves to
  // whether the server took the edit, so an inline editor knows to close.
  const editChannel = async (request, sound, success, failure) => {
    // Open the suppression window before sending, so the echoed ChannelUpdated
    // (which can arrive before the HTTP response resolves) doesn't also fire the
    // "your current channel was edited" cue.
    lastSelfChannelActionAtRef.current = Date.now()
    try {
      await throwIfError(await request())
      playUiSound(sound)
      showSuccess(success, sound)
      return true
    } catch (err) {
      showError(`${failure}: ${err.message}`, err)
      return false
    }
  }

  const patchChannel = (id, fields) =>
    authFetch(`${apiBase()}/channels/${id}`, jsonInit('PATCH', fields))

  // Create a channel on the server directly below the channel `after`, or last
  // when `after` is undefined (JSON.stringify drops it, which the server reads as
  // append). The backend shifts the rest. The server also broadcasts
  // ChannelCreated, so the add here is deduped by id in case that broadcast echoes back to us.
  const handleCreateChannel = async ({ name, user_limit, after }) => {
    const trimmed = name.trim()
    if (!trimmed) return

    try {
      const res = await authFetch(
        `${apiBase()}/channels`,
        jsonInit('POST', { name: trimmed, user_limit, after })
      )
      await throwIfError(res)
      const created = await res.json().catch(() => null)
      if (created && created.id != null) {
        setChannels((prev) => (prev.some((ch) => ch.id === created.id) ? prev : [...prev, created]))
      }
      playUiSound('channel_created')
    } catch (err) {
      showError(`Failed to create channel: ${err.message}`, err)
    }
  }

  // Delete a channel. Removed locally on success; the server may also broadcast
  // a deletion to other clients.
  const handleDeleteChannel = async (id) => {
    try {
      const res = await authFetch(`${apiBase()}/channels/${id}`, {
        method: 'DELETE'
      })
      await throwIfError(res)
      setChannels((prev) => prev.filter((ch) => ch.id !== id))
      playUiSound('channel_deleted')
    } catch (err) {
      showError(`Failed to delete channel: ${err.message}`, err)
    }
  }

  // Move a channel directly below the channel `after` (null = top) for
  // drag-to-reorder. The server reindexes the rest.
  const handleReorderChannel = (id, after) =>
    editChannel(
      () => patchChannel(id, { after }),
      'channel_moved',
      'Channel moved',
      'Failed to reorder channel'
    )

  // Set a channel's description (edited from the Channel Details view).
  const handleSetChannelDescription = (id, description) =>
    editChannel(
      () => patchChannel(id, { description }),
      'channel_edited',
      'Channel description updated',
      'Failed to update channel description'
    )

  // Rename a channel (from the Channel Details view).
  const handleRenameChannel = (id, name) =>
    editChannel(
      () => patchChannel(id, { name }),
      'channel_edited',
      'Channel renamed',
      'Failed to rename channel'
    )

  // Set a channel's user limit, 0 for unlimited (from the Channel Details view).
  const handleSetChannelUserLimit = (id, user_limit) =>
    editChannel(
      () => patchChannel(id, { user_limit }),
      'channel_edited',
      'User limit updated',
      'Failed to update user limit'
    )

  // Set a channel's icon (from the channel's right-click menu). channel_icon is
  // a `data:image/...;base64,...` string, same pipeline as client avatars.
  const handleSetChannelIcon = (id, channel_icon) =>
    editChannel(
      () => patchChannel(id, { channel_icon }),
      'channel_edited',
      channel_icon ? 'Channel icon updated' : 'Channel icon removed',
      'Failed to set channel icon'
    )

  // Upsert a channel permission overwrite for a role or user (allow/deny are
  // decimal bitfield strings).
  const handleSetChannelOverwrite = (channelId, targetId, targetType, allow, deny) =>
    editChannel(
      () =>
        authFetch(
          `${apiBase()}/channels/${channelId}/permissions/${targetId}`,
          jsonInit('PUT', { type: targetType, allow, deny })
        ),
      'channel_edited',
      'Channel permissions updated',
      'Failed to update channel permissions'
    )

  // The server needs `?type=role|user` to resolve the target id (a bare id is
  // ambiguous); without it the Query extractor rejects the request with a 400.
  const handleDeleteChannelOverwrite = (channelId, targetId, targetType) =>
    editChannel(
      () => {
        const query = new URLSearchParams({ type: targetType })
        return authFetch(`${apiBase()}/channels/${channelId}/permissions/${targetId}?${query}`, {
          method: 'DELETE'
        })
      },
      'channel_edited',
      'Channel permission removed',
      'Failed to remove channel permission'
    )

  // Move another client into a channel (drag their entry onto a channel header).
  // The server enforces permissions and broadcasts VoiceStateUpdate (the PATCH
  // answers with the same VoiceStateApiObject), so we don't mutate locally on
  // success.
  const handleMoveClientToChannel = useCallback(
    async (userId, channelId) => {
      if (userId == null) return
      // No-op if they're already there.
      const current = clients.find((c) => String(c.id) === String(userId))
      if (current && current.channel_id === channelId) return

      try {
        const res = await authFetch(
          `${apiBase()}/voice-states/${userId}`,
          jsonInit('PATCH', { channel_id: channelId })
        )
        await throwIfError(res)
        // Clearing their channel (channel_id null) is a kick from it. If they were
        // in our channel, that's "someone was kicked from your channel". Only we,
        // the kicker, can tell this from a normal leave, so it only chimes for us.
        if (channelId == null && current?.channel_id === selfChannelIdRef.current) {
          playUiSound('neutral_kicked_channel_awayfromcurrentchannel')
        }
      } catch (err) {
        showError(`Failed to move user: ${err.message}`, err)
      }
    },
    [clients, token, showError]
  )

  // Kick a client out of their voice channel (without disconnecting them from the
  // server): clear their channel via the same PATCH the move uses, channel_id null.
  const handleKickFromChannel = useCallback(
    (userId) => handleMoveClientToChannel(userId, null),
    [handleMoveClientToChannel]
  )

  // Gag / ungag a client: server-wide mute (PATCH /client { server_mute }) so they can't
  // speak in any channel. The server broadcasts VoiceStateUpdate with the new
  // server_mute, so we don't mutate locally on success.
  const handleGagUser = useCallback(
    async (userId, gag) => {
      try {
        const res = await authFetch(
          `${apiBase()}/voice-states/${userId}`,
          jsonInit('PATCH', { server_mute: gag })
        )
        await throwIfError(res)
      } catch (err) {
        showError(`Failed to ${gag ? 'gag' : 'ungag'} user: ${err.message}`, err)
      }
    },
    [token, showError]
  )

  // #endregion

  // #region ─── Connect / disconnect lifecycle ────────────────────────
  // The steps before login, shared by connect and password recovery. Returns GET
  // /server's answer and throws when the server cannot give one.
  const prepareConnect = async (server) => {
    // A host is global because the REST/WebSocket helpers are shared. Tear down
    // the previous session before changing it, otherwise old channel data and
    // reconnect callbacks can issue requests against the new host (or null).
    if (token || connectedServer) handleDisconnect()
    updateRequiredRef.current = false
    setServerHost(server.host)
    setConnecting(true)
    // The server's name and the limits it enforces. Unauthenticated, so it
    // comes first: a server that can't answer this can't be connected to.
    // Also lets the header/title show the real name from the first render
    // instead of flashing the nickname first.
    const info = await httpFetch(`${apiBase()}/server`).then((res) => {
      if (!res.ok) throw new Error(`Server responded ${res.status}`)
      return res.json()
    })
    setServerLimits(info.limits)
    return info
  }

  // The steps after login, from a login-shaped response.
  const finishConnect = async (server, info, authResponse) => {
    // Drafts and pending polls are kept per account on a server, the same
    // scope as auto idle; set before the session state, so no composer mounts
    // without it.
    const selfId = authResponse.client?.id
    setComposerScope(selfId != null ? JSON.stringify([server.host, selfId]) : null)
    await applyAuthResponse(authResponse)
    setConnectedServer(server)
    setServerName(info.name ?? null)
    setRoomProtocols(Array.isArray(info.protocols?.activities) ? info.protocols.activities : [])
    playUiSound('connected')
  }

  // Connect to a saved server: point all endpoints at its host, then log in with
  // its stored credentials. Setting the token triggers the data-loading effect.
  const handleConnect = async (server) => {
    const credentials = {
      username: server.username,
      password: server.password,
      device_name: 'Pylon Desktop'
    }
    const login = () =>
      httpFetch(`${apiBase()}/auth/login`, jsonInit('POST', credentials)).then(async (res) => ({
        response: res,
        data: await res.json().catch(() => ({}))
      }))

    try {
      const info = await prepareConnect(server)

      let result = await login()
      let data = result.data
      // Preserve the existing first-connect experience: an unauthorized login
      // may be a first-time account, so try registration and then retry login.
      if (result.response.status === 401) {
        const registerResponse = await httpFetch(
          `${apiBase()}/auth/register`,
          jsonInit('POST', credentials)
        )
        if (registerResponse.ok) {
          result = await login()
          data = result.data
        } else {
          const body = await registerResponse.json().catch(() => null)
          if (body?.code === 'invite_required' || body?.code === 'invite_invalid') {
            setServerHost(null)
            setServerLimits(null)
            showError('This server is invite-only; add it with an invite to create an account')
            return
          }
        }
      }

      if (result.response.ok && data.access_token) {
        await finishConnect(server, info, data)
      } else {
        setServerHost(null)
        setServerLimits(null)
        // The update-required handler has already said why.
        if (result.response.status !== 426) {
          showError(`Failed to connect to ${server.nickname}: ${data.message || 'login failed'}`)
        }
      }
    } catch {
      setServerHost(null)
      setServerLimits(null)
      setComposerScope(null)
      showError(`Failed to connect to ${server.nickname}: could not reach server`)
    } finally {
      setConnecting(false)
    }
  }

  // Password recovery already logged in, so its response is used as is.
  const handleRecovered = async (server, authResponse) => {
    try {
      const info = await prepareConnect(server)
      await finishConnect(server, info, authResponse)
    } catch {
      setServerHost(null)
      setServerLimits(null)
      setComposerScope(null)
      showError(`Failed to connect to ${server.nickname}: could not reach server`)
    } finally {
      setConnecting(false)
    }
  }

  // Single source of truth for dropping back to the disconnected state (the
  // reconnect paths call it too on a rejected token, so none leave half-cleared
  // state). Clearing the token tears down the events socket via effect cleanup.
  const handleDisconnect = useCallback(
    (opts) => {
      if (popoutWindowRef.current && !popoutWindowRef.current.closed) {
        popoutWindowRef.current.close()
      }
      popoutWindowRef.current = null
      setPoppedOut(false)
      // A closed event socket no longer means "leave voice": the backend keeps
      // us in the channel for its event-socket grace. Say so while we still can.
      if (
        voiceStateRef.current.channel_id != null &&
        eventsWsRef.current?.readyState === WebSocket.OPEN
      ) {
        eventsWsRef.current.send(JSON.stringify({ op: 5, data: { channel_id: null } }))
      }
      serverVoiceChannelRef.current = null
      rejoinAfterReadyRef.current = false
      awaitingRejoinRef.current = null
      voiceRebuildKindRef.current = null
      preDropChannelRef.current = null
      requiredVoiceMediaUpdateRef.current = null
      eventsRecoveringRef.current = false
      clearTimeout(rejoinTimeoutRef.current)
      voiceStateRef.current = {
        self_mute: micMutedRef.current,
        self_deaf: deafenedRef.current,
        channel_id: null
      }
      resetVoice()
      commitRings(new Map())
      clearAuth()
      setChannels([])
      setClients([])
      setPresences({})
      clearChatFeed()
      setSelectedTileId(null)
      setWatchedTileIds(new Set())
      setConnectedServer(null)
      setServerName(null)
      setServerHost(null)
      setServerLimits(null)
      setComposerScope(null)
      setRosterReady(false)
      setReadStates({})
      setLastMentions({})
      setUnreadMarkers({})
      readingChatIdsRef.current = new Set()
      caughtUpChatIdsRef.current = new Set()
      heldChatIdsRef.current = new Set()
      setRooms([])
      setRoomProtocols([])
      setConnectionStatus('connected')
      setEventsStatus('connected')
      // Kick/ban paths play their own specific cue and pass skipSound.
      if (!opts?.skipSound) playUiSound('disconnected')
    },
    [clearAuth, resetVoice, commitRings]
  )

  // A refresh the server rejects means the device session is revoked or
  // expired — drop to the disconnected state and require a fresh login.
  useEffect(() => {
    setOnSessionExpired(() => {
      showError('Session expired — please reconnect', { silent: true })
      handleDisconnect()
    })
    return () => setOnSessionExpired(null)
  }, [handleDisconnect, showError])

  // A 426 from any request: handled like the event socket's 4000 close.
  useEffect(() => {
    setOnUpdateRequired(() => {
      if (updateRequiredRef.current) return
      updateRequiredRef.current = true
      showError('This version of Pylon is no longer supported by the server; update to continue')
      handleDisconnect()
    })
    return () => setOnUpdateRequired(null)
  }, [handleDisconnect, showError])

  // Warn when we speak while our mic is muted. soup detects this downstream of
  // noise reduction and the volume gate, so it only fires on audio peers would
  // actually have received, and throttles the callback, so no rate limiting here.
  useEffect(() => {
    setTalkingWhileMutedHandler(() => {
      showWarning('Your microphone is muted', 'stop_talking')
      playUiSound('stop_talking')
    })
    return () => setTalkingWhileMutedHandler(null)
  }, [showWarning])

  // #endregion

  // #region ─── Event socket: transport and dispatch ──────────────────
  // The event socket of a session (one per token): handshake, heartbeat,
  // reconnects, and every server event applied to state.
  useEffect(() => {
    if (!token) return

    // Reset any session carried over from a previous token/server so the first
    // IDENTIFY of this session is fresh — we must never resume into a session
    // that belongs to a different server.
    sessionIdRef.current = null
    lastEventSeqRef.current = null
    setConnectionStatus('connected')
    setEventsStatus('connected')

    // Resync after losing our session (we can't replay the events we missed).
    // Channels/clients are restored by the server's Ready event on fresh re-auth;
    // here we only need to reload the live chats' message history, which Ready
    // does not include.
    const reloadHistory = () => {
      readingChatIdsRef.current = new Set()
      setLandings({})
      for (const id of chatChannelIdsRef.current) loadChannelHistory(id)
    }

    // Seed the inbox from DM channels that are unread per the read cursors (i.e.
    // messages arrived while we were offline). `clientList` is Ready's clients —
    // the refs aren't populated yet when Ready fires, so resolve names from it.
    const seedUnreadDms = (chans, reads, clientList) => {
      const self = selfIdRef.current
      const seeded = chans
        .filter((c) => c.type === 'dm' && isChannelUnread(c.last_message_id, reads[c.id]))
        .map((c) => {
          const o = dmOther(c, self)
          const name =
            o.name || clientList.find((cl) => cl.id === o.id)?.name || c.name || 'Someone'
          return {
            id: `unread-${c.id}`,
            channelId: c.id,
            authorId: o.id,
            message: `${name} sent you a direct message`,
            timestamp: Date.now()
          }
        })
      if (!seeded.length) return
      const seededChannels = new Set(seeded.map((s) => s.channelId))
      setDmNotifications((prev) => [
        ...seeded,
        ...prev.filter((p) => !seededChannels.has(p.channelId))
      ])
    }

    // Reconnect bookkeeping. `closedByUs` suppresses reconnects on intentional
    // teardown (effect cleanup, disconnect, or an auth failure).
    let closedByUs = false
    let reconnectAttempts = 0
    // 4002 closes in a row, each followed by a forced token refresh. One that
    // keeps coming back means the session is gone for good.
    let authFailures = 0
    let forceTokenRefresh = false
    let reconnectTimer = null
    let heartbeatTimer = null
    let ws = null
    // Whether the user has already been told about the current outage. Separate
    // from reconnectAttempts because the OS `online` signal resets the backoff
    // mid-outage, and that must not re-chime or re-stamp the pre-drop channel.
    let dropAnnounced = false

    const clearHeartbeat = () => {
      if (heartbeatTimer) clearInterval(heartbeatTimer)
      heartbeatTimer = null
    }

    // Exponential backoff with jitter, capped, so a blip recovers quickly but a
    // downed server isn't hammered. Reset to 0 on a successful handshake.
    const scheduleReconnect = () => {
      if (closedByUs) return
      eventsRecoveringRef.current = true
      // A voice-recovery timeout must never claim the app is connected while
      // the events link is down. It is re-armed after a successful identify.
      clearTimeout(rejoinTimeoutRef.current)
      if (reconnectTimer) return
      // Chime once on the drop (the overlay appears now), not on each retry.
      if (!dropAnnounced) {
        dropAnnounced = true
        playUiSound('connection_lost')
        // Taken away again when the link is back (handleIdentifyReply).
        notifyOs('connection_lost', {
          key: 'server:connection',
          title: CONNECTION_LOST_TITLE,
          body: connectionLostBody(osServerNameRef.current)
        })
        // The connection is actually down now, so this counts as an outage
        // no matter what we thought it was before.
        voiceRebuildKindRef.current = 'outage'
        // Remember the voice channel we were in, so recovery can wait until we're
        // actually back in it before declaring "connected".
        preDropChannelRef.current =
          awaitingRejoinRef.current ?? preDropChannelRef.current ?? selfChannelIdRef.current
        requiredVoiceMediaUpdateRef.current = voiceMediaUpdateIdRef.current
      }
      // Surface the drop to the user (full-app overlay) while we retry.
      setConnectionStatus('reconnecting')
      setEventsStatus('reconnecting')
      const delay = Math.min(
        RECONNECT_MAX_DELAY_MS,
        RECONNECT_BASE_DELAY_MS * 2 ** reconnectAttempts
      )
      reconnectAttempts++
      const jittered = Math.round(delay * (0.5 + Math.random() * 0.5))
      console.warn(`[Events] Reconnecting in ${jittered}ms`)
      reconnectTimer = setTimeout(() => {
        reconnectTimer = null
        connect()
      }, jittered)
    }

    // The server's one-shot reply to IDENTIFY (op 1) is op 15:
    // { session_id, resumed, heartbeat_interval_ms }. `resumed: false` is a fresh
    // session, including a resume the server refused, and Ready follows it. A
    // refused token closes the socket with 4002 instead.
    const handleIdentifyReply = (reply) => {
      // A completed handshake (fresh or resumed) means we're healthy again.
      // An announced drop means this handshake is a recovery, not the first
      // connect (which handleConnect already chimed for). Keyed off the
      // announcement rather than the attempt counter, which the OS `online`
      // signal resets mid-outage to shorten the backoff.
      const wasReconnecting = dropAnnounced
      const resumed = reply?.resumed === true
      if (wasReconnecting) {
        // Warn level deliberately: the renderer log bridge drops anything
        // below it, so without this an export shows only the failures and
        // never says whether the link came back.
        console.warn(
          `[Events] Reconnected after ${reconnectAttempts} attempt(s) (${resumed ? 'resumed' : 'fresh'})`
        )
        closeOsNotification('server:connection')
      }
      reconnectAttempts = 0
      authFailures = 0
      dropAnnounced = false
      eventsRecoveringRef.current = false
      // The events link is back, so the overlay comes down even if voice is
      // still rebuilding below (the voice connection bar shows that).
      setEventsStatus('connected')
      if (!wasReconnecting) {
        // Initial connect — handleConnect already chimed.
        setConnectionStatus('connected')
      } else if (preDropChannelRef.current == null) {
        // Recovered, and we weren't in a voice channel — fully back now.
        requiredVoiceMediaUpdateRef.current = null
        setConnectionStatus('connected')
        playUiSound('connected')
      } else {
        // The events link is back. Voice may have carried on through the outage
        // (the backend keeps our membership for its event-socket grace), or the
        // backend may have dropped us. Stay "reconnecting" until soup reports
        // media ready in our channel — completeRecovery fires from the
        // selfChannelId effect then.
        // Keep waiting if media is still missing. Soup's bounded media
        // watchdog performs one full voice reconnect; this timer only records
        // why we are still waiting and must never turn a failed recovery into
        // a false "connected" success.
        awaitingRejoinRef.current ??= preDropChannelRef.current
        // The ref assignment itself is invisible to React. Wake the readiness
        // effect, which now requires a media update newer than the outage so a
        // cached ready state cannot complete recovery before voice is rebuilt.
        setRecoveryEpoch((epoch) => epoch + 1)
        clearTimeout(rejoinTimeoutRef.current)
        rejoinTimeoutRef.current = setTimeout(() => {
          if (awaitingRejoinRef.current != null) {
            console.warn('[Events] Voice membership/media recovery is still pending after timeout')
            failRecovery(
              'Server connection recovered, but voice audio did not. Leave and rejoin the channel to retry.'
            )
          }
        }, VOICE_REJOIN_TIMEOUT_MS)
      }
      if (!resumed) {
        // Fresh session: store its id and reset our position (we've processed no
        // events yet). If we were holding a session before, our resume was
        // refused — resync so we don't trust state that may have drifted during
        // the outage.
        const hadSession = sessionIdRef.current != null
        sessionIdRef.current = reply?.session_id ?? null
        lastEventSeqRef.current = null
        if (hadSession) reloadHistory()
        // Ready follows and carries a presence snapshot, so no resync needed here.
        // A fresh session also knows nothing about our declared voice state, so
        // re-assert it — otherwise mute/deafen intent held here silently diverges
        // from what the new server session believes. Only the flags go out: channel
        // re-assertion is the voice reconnect's job (that is what mints a ticket),
        // and a pending rejoin's join already carries the flags.
        const { self_mute: selfMute, self_deaf: selfDeaf } = voiceStateRef.current
        if (awaitingRejoinRef.current == null && (selfMute || selfDeaf)) {
          sendVoiceState({ self_mute: selfMute, self_deaf: selfDeaf })
        }
      } else {
        // Replay should redeliver the PresenceUpdates we missed, but a resume that
        // outlived the server's buffer would silently leave stale dots on screen.
        // A resync is one small request — cheap insurance on a rare path.
        refreshPresencesRef.current?.()
        // Resume accepted: the events we missed replay next as ordered, dup-free
        // dispatches, then live events continue. Keep our position; refresh id.
        if (reply.session_id != null) sessionIdRef.current = reply.session_id
      }

      // Last, so the recovery refs above are settled before soup can declare a
      // rejoin against them. Voice recovery is hard-blocked on this socket
      // (its rejoin declaration can't be sent while the events link is down),
      // so a voice reconnect sitting in backoff is waiting on something
      // that's already fixed, and that backoff outlasts the rejoin timeout.
      notifyEventsSessionRestored()
    }

    // A create/reorder makes the server broadcast one ChannelCreated/Updated per
    // affected channel, each in its own ws message — and each message is its own
    // task, so React commits them separately and the sidebar's reorder animation
    // plays as several out-of-sync partial moves. Coalesce the burst into one
    // setChannels so a whole reorder lands in a single commit (= one animation).
    let pendingChannelUpserts = new Map()
    let channelFlushTimer = null
    const queueChannelUpsert = (data) => {
      pendingChannelUpserts.set(data.id, { ...pendingChannelUpserts.get(data.id), ...data })
      clearTimeout(channelFlushTimer)
      // ponytail: 150ms debounce window; if server bursts ever span longer, batch server-side instead
      channelFlushTimer = setTimeout(() => {
        const pending = pendingChannelUpserts
        pendingChannelUpserts = new Map()
        setChannels((prev) => mergeChannelUpserts(prev, pending))
      }, 150)
    }

    // A message event moves a channel's newest message id. The channel may
    // still be waiting in the batch above (a brand-new DM, or one edited a
    // moment ago), so that copy moves too: otherwise the flush would add the
    // channel without this message, or put the older id back.
    const foldLastMessageId = (channelId, fold) => {
      foldPending(pendingChannelUpserts, channelId, fold)
      setChannels((prev) => foldChannels(prev, channelId, fold))
    }

    // The voice channel the roster has a client in. Client objects carry no
    // voice state; it lives on the roster entry (VoiceStateUpdate).
    const rosterChannelOf = (clientId) =>
      clientsRef.current.find((c) => c.id === clientId)?.channel_id ?? null

    // Add a bell notification; the bell keeps the newest 50.
    const pushNotification = (entry) => setNotifications((prev) => [entry, ...prev].slice(0, 50))

    // Toast, chime and pop up a change someone else made to our roles or groups:
    // the first id gained (`after` minus `before`), else the first one lost.
    // `nameOf` may answer undefined; the texts supply their own fallback.
    const announceOwnGroupChange = (before, after, nameOf, gainedText, lostText) => {
      const added = [...after].find((id) => !before.has(id))
      const removed = [...before].find((id) => !after.has(id))
      if (added != null) {
        showSuccess(gainedText(added), 'servergroup_assigned')
        playUiSound('servergroup_assigned')
        notifyOs('servergroup_assigned', {
          key: 'roles',
          title: roleTitle(nameOf(added), { given: true })
        })
      } else if (removed != null) {
        showError(lostText(removed), { silent: true, soundId: 'servergroup_revoked' })
        playUiSound('servergroup_revoked')
        notifyOs('servergroup_revoked', {
          key: 'roles',
          title: roleTitle(nameOf(removed), { given: false })
        })
      }
    }

    // Apply a dispatched event to local state.
    const handleEvent = (ev, data) => {
      // Initial snapshot pushed by the server right after a fresh, non-resuming
      // auth. Replaces (not merges) the lists with the authoritative state.
      if (ev === 'Ready') {
        // Channel events still batched predate this snapshot.
        clearTimeout(channelFlushTimer)
        pendingChannelUpserts = new Map()
        setChannels(data.channels)
        // Authoritative presence snapshot. Keyed by client_id; absent = offline.
        setPresences(Object.fromEntries((data.presences || []).map((p) => [p.client_id, p])))
        // Voice state comes separately, only for clients in voice: merge it
        // onto the roster (see normalizeClientVoice).
        const voiceStates = new Map((data.voice_states || []).map((v) => [v.client_id, v]))
        setClients(data.clients.map((c) => normalizeClientVoice(c, voiceStates.get(c.id))))
        setRosterReady(true)
        // A fresh Ready is the truth about our voice state. If it
        // doesn't list us in the channel we mean to be in, the backend lost us
        // (its event-socket grace ran out, or it restarted): the voice session
        // is over, and soup gets back in with op 5.
        const selfVoiceChannel = voiceStates.get(selfIdRef.current)?.channel_id ?? null
        serverVoiceChannelRef.current = selfVoiceChannel
        rejoinAfterReadyRef.current = false
        if (voiceStateRef.current.channel_id != null && selfVoiceChannel == null) {
          rejoinAfterReadyRef.current = true
          restartVoiceSession('A fresh Ready does not list us in voice')
        }
        // Seed read cursors (one entry per visible channel).
        const reads = {}
        for (const rs of data.read_states || []) {
          reads[rs.channel_id] = rs.last_acknowledged_message_id
        }
        setReadStates(reads)
        // Surface DMs that went unread while we were away in the inbox.
        seedUnreadDms(data.channels || [], reads, data.clients || [])
        // DM calls ringing us right now.
        commitRings(applyReady(ringsRef.current, data.rings, Date.now()))
        // Live screen streams and their viewers. Soup keeps these: it needs
        // them to watch a stream and to say who is watching ours.
        applyReadyStreams(data.streams || [])
        // Open activity rooms in channels we can see, replacing what we had.
        setRooms(roomsFromReady(data.rooms))
        return
      }

      // StreamStarted / StreamViewersUpdated / StreamEnded, applied on top of
      // Ready.streams (soup tolerates repeats of what Ready already had).
      if (applyStreamEvent(ev, data)) return

      // Public presence broadcast. The object is authoritative for that user —
      // replace it wholesale rather than merging, so a cleared status_message
      // (null) doesn't leave the previous one behind.
      if (ev === 'PresenceUpdate') {
        // Server traffic: log a crossing of the online/offline boundary (someone
        // else). Invisible == offline, so an invisible user never crosses into
        // visible (no "came online"), and going invisible reads as "went offline".
        const wasOffline = statusOf(presencesRef.current[data.client_id]) === 'offline'
        const isOffline = statusOf(data) === 'offline'
        if (wasOffline !== isOffline && data.client_id !== selfIdRef.current) {
          const name = clientsRef.current.find((c) => c.id === data.client_id)?.name || 'Someone'
          logTraffic(data.client_id, name, isOffline ? 'went offline' : 'came online', !isOffline)
        }
        // Our own away status toggling (set from the status menu, echoed back).
        if (data.client_id === selfIdRef.current) {
          const wasAway = statusOf(presencesRef.current[data.client_id]) === 'away'
          const isAway = statusOf(data) === 'away'
          if (isAway !== wasAway) playUiSound(isAway ? 'away_activated' : 'away_deactivated')
        }
        setPresences((prev) => ({ ...prev, [data.client_id]: data }))
        return
      }

      // A client's whole voice state (VoiceStateApiObject): join, move, leave
      // (`channel_id: null`), every mute or deafen change, and every
      // `connected` change. The only source of voice state; ClientModified is
      // profile, roles and vanity only.
      if (ev === 'VoiceStateUpdate') {
        const clientId = data.client_id
        const isSelf = clientId === selfIdRef.current
        const newChannelId = data.channel_id ?? null
        const previous = clientsRef.current.find((c) => c.id === clientId)
        const oldChannelId = previous?.channel_id ?? null
        // What channel WE last declared (pre-sync). If it still differs from what
        // the server now reports for us, we never asked for this change — it was
        // forced (a moderator kick/move), not our own leave/switch.
        const selfDeclaredChannel = voiceStateRef.current.channel_id
        // Moving into a DM call: the update naming the DM follows this one.
        if (
          isSelf &&
          isDmMoveFirstHalf({
            oldChannelId,
            newChannelId,
            selfDeclaredChannel,
            declaredIsDm:
              channelsRef.current.find((c) => c.id === selfDeclaredChannel)?.type === 'dm'
          })
        ) {
          return
        }
        // A change to our own server_mute is a gag/ungag by a moderator (our own
        // mic mute is self_mute, not this). Chime on the transition only.
        if (isSelf) {
          const wasGagged = !!previous?.server_mute
          if (!!data.server_mute !== wasGagged) {
            playUiSound(data.server_mute ? 'you_were_gagged' : 'you_were_ungagged')
          }
          serverVoiceChannelRef.current = newChannelId
          if (newChannelId != null) rejoinAfterReadyRef.current = false
          // Landing in a DM's call answers its ring (the server says so too).
          if (newChannelId != null) {
            commitRings(
              applyRingEnded(ringsRef.current, { channel_id: newChannelId, reason: 'answered' })
                .rings
            )
            closeOsNotification(`call:${newChannelId}`)
          }
        }
        setClients((prev) =>
          prev.map((c) => (c.id === clientId ? { ...c, ...voiceFields(data) } : c))
        )
        if (oldChannelId === newChannelId) return

        // A forced move (a moderator's PATCH /client) changes our channel without
        // us sending a VoiceStateUpdate, so sync the voice-state intent. Otherwise
        // a rejoin after a reconnect would take us back to the channel we were
        // moved out of. A reconnect no longer leaves and rejoins (it resumes, or
        // asks for a ticket with op 14), so a null here is always a real removal.
        if (isSelf) {
          voiceStateRef.current = { ...voiceStateRef.current, channel_id: newChannelId }
        }

        // A moderator move between two channels explains any voice rebuild
        // that's currently in flight, even though the voice reset can arrive
        // before this event does. Mark it here instead of waiting for the
        // channel component to notice, since that happens after a re-render.
        if (
          isSelf &&
          oldChannelId != null &&
          newChannelId != null &&
          awaitingRejoinRef.current != null &&
          !eventsRecoveringRef.current &&
          preDropChannelRef.current == null
        ) {
          voiceRebuildKindRef.current = 'intentional'
          setConnectionStatus('connected')
        }

        // Join/leave chimes. For ourselves: a move into a channel is a "join",
        // dropping out (channel_id null) is a "leave". For others: only sound
        // when they enter or leave the channel we're currently in.
        const myChannel = selfChannelIdRef.current
        if (isSelf) {
          // A voice rebuild can briefly report us out of voice and back in,
          // which is not a real join or kick. Let the helper decide what
          // cue, if any, this change actually deserves.
          const cue = selfChannelChime({
            oldChannelId,
            newChannelId,
            awaitingRejoin: awaitingRejoinRef.current,
            rebuildKind: voiceRebuildKindRef.current,
            selfDeclaredChannel
          })
          if (cue) playUiSound(cue)
        } else if (myChannel != null) {
          if (newChannelId === myChannel && oldChannelId !== myChannel) {
            playUiSound('channel-join')
            const joined = channelsRef.current.find((c) => c.id === myChannel)
            notifyOs('neutral_switched_tocurrentchannel', {
              key: 'channel-join',
              title: channelJoinTitle(previous?.name, joined?.name)
            })
          } else if (oldChannelId === myChannel && newChannelId !== myChannel) {
            playUiSound('channel-leave')
          }
        }
        return
      }

      if (ev === 'NewUser') {
        const entry = normalizeClientVoice(data)
        // Upsert by id: a kicked client is kept in the roster (kick = disconnect,
        // not removal), so should the server ever re-announce one on rejoin, we
        // replace the stale entry rather than adding a duplicate.
        setClients((prev) =>
          prev.some((c) => c.id === entry.id)
            ? prev.map((c) => (c.id === entry.id ? entry : c))
            : [...prev, entry]
        )
        // Surface lobby arrivals in the bell — NewUser fires when someone joins
        // the server (Ready already seeded everyone present at connect), so this
        // catches people lurking before they enter any channel.
        const now = Date.now()
        pushNotification({
          id: `join-${data.id}-${now}`,
          message: `${data.name || 'Someone'} joined the server.`,
          timestamp: now
        })
      } else if (ev === 'ClientModified') {
        // Someone changed OUR roles: diff old vs new ids and toast. When we
        // changed them ourselves, handleAssignRole/handleRemoveRole already
        // updated local state (and toasted), so the diff here is empty and
        // this stays silent — no double toast.
        if (data.id === selfIdRef.current && 'role_ids' in data) {
          const roleNameOf = (id) => rolesRef.current.find((r) => r.id === id)?.name
          announceOwnGroupChange(
            new Set(clientsRef.current.find((c) => c.id === data.id)?.role_ids || []),
            new Set(data.role_ids || []),
            roleNameOf,
            (id) => `You were given the "${roleNameOf(id) ?? 'a role'}" role`,
            (id) => `Your "${roleNameOf(id) ?? 'a role'}" role was revoked`
          )
        }
        // Same for OUR vanity groups: green when another user adds us to one,
        // red when they remove us. Our own toggles were already applied (and
        // toasted green) by handleToggleVanity, so the diff here stays empty.
        if (data.id === selfIdRef.current && 'vanity' in data) {
          const groupNameOf = (id) =>
            (data.vanity || []).find((v) => v.id === id)?.name ??
            vanityRef.current.find((v) => v.id === id)?.name
          announceOwnGroupChange(
            new Set(clientsRef.current.find((c) => c.id === data.id)?.vanity_ids || []),
            new Set((data.vanity || []).map((v) => v.id)),
            groupNameOf,
            (id) => `You were added to the "${groupNameOf(id) ?? 'a group'}" group`,
            (id) => `You were removed from the "${groupNameOf(id) ?? 'a group'}" group`
          )
        }
        // ClientModified also carries profile changes (avatar / nickname / about
        // me). Merge whatever fields are present so we don't clobber the others;
        // `in` guards keep an event that omits a field from wiping it. The about
        // me is always sent, null when they have none. Voice state is never in
        // it (VoiceStateUpdate).
        setClients((prev) =>
          prev.map((c) => {
            if (c.id !== data.id) return c
            const next = { ...c }
            if ('role_ids' in data) next.role_ids = data.role_ids
            if ('vanity' in data) next.vanity_ids = (data.vanity || []).map((v) => v.id)
            if ('avatar' in data) next.avatar = assetUrl(data.avatar)
            next.about = data.about
            if (data.nickname != null) next.name = data.nickname
            if (data.name != null) next.name = data.name
            return next
          })
        )
      } else if (ev === 'MessageCreated') {
        const kind = data.kind ?? 'default'
        // Written by the server when a DM call starts or ends: unread like any
        // message, but not chat (no chime, and the author isn't done typing).
        const callKind = isCallMessage(data)
        // Written by the server when an activity room opens. It chimes and
        // alerts like a message, but does not mean the author is done typing.
        const activityKind = isActivityMessage(data)
        historyEntry(historyRef.current, data.channel_id).arrivals++
        setChatFeed((state) => appendLive(state, data.channel_id, messageFromApi(data)))
        // New files: refresh a file browser on screen for this channel.
        if (data.attachments?.length && visibleFilesChannelIdsRef.current.has(data.channel_id)) {
          setFilesRevisions(bumpRevision(data.channel_id))
        }
        // Advance the channel's newest-message pointer — unread is derived from
        // this vs. our read cursor. (The server does not auto-ack the sender, so
        // our own sends rely on the view→ack effect to mark them read.)
        foldLastMessageId(data.channel_id, createdFold(data.id))
        // Sending a message ends that author's typing indicator immediately,
        // leaving anyone else still typing untouched.
        if (!callKind && !activityKind) {
          setTypingEntries((prev) => prev.filter((t) => t.clientId !== data.author))
        }
        const fromOther = data.author !== selfIdRef.current
        // The text sent with a poll comes as its own message right after the
        // poll, which has already chimed and alerted for both.
        const pollComment = isPollComment(data, lastPollsRef.current.get(String(data.channel_id)))
        if (isPollMessage(data)) rememberPoll(lastPollsRef.current, data)
        // Chime for messages arriving in a live chat (on screen, or the joined
        // channel's while none is), from anyone but ourselves. A poke has its
        // own cue below.
        if (
          !callKind &&
          kind !== 'poke' &&
          !pollComment &&
          fromOther &&
          chatChannelIdsRef.current.has(data.channel_id) &&
          !dndRef.current
        ) {
          playUiSound('new-message')
        }
        // Someone poked us. A resume replaying an older poke stays quiet, and so
        // does DND.
        if (
          kind === 'poke' &&
          fromOther &&
          Math.abs(Date.now() - data.timestamp) <= 5000 &&
          !dndRef.current
        ) {
          playUiSound('you_were_poked')
        }
        // A DM message from someone else, while we're not reading it, raises a
        // clickable inbox alert (deduped to the latest message per DM channel).
        const readingHere = visibleChatChannelIdsRef.current.has(data.channel_id)
        const knownChannel = channelsRef.current.find((c) => c.id === data.channel_id)
        // Being mentioned (directly or via @everyone) rings the bell — even
        // while viewing that channel. Snowflakes compared as strings since
        // JSON may carry them as numbers.
        const mentioned =
          data.mention_everyone ||
          (data.mentions || []).some((id) => String(id) === String(selfIdRef.current))
        if (mentioned && fromOther) {
          const now = Date.now()
          if (data.id != null) {
            setLastMentions((prev) => ({
              ...prev,
              [data.channel_id]: newerMessageId(prev[data.channel_id], data.id)
            }))
          }
          pushNotification({
            id: `mention-${data.id ?? now}`,
            channelId: data.channel_id,
            message: `You were mentioned in ${knownChannel?.name || 'a channel'}`,
            timestamp: now
          })
        }
        // A call that ended raises nothing, and one that started only while
        // we're not in it.
        const alerts =
          kind === 'call_started'
            ? data.channel_id !== serverVoiceChannelRef.current
            : kind !== 'call_ended'
        // A channel still in the 150 ms ChannelCreated batch counts too, so the
        // first message of a brand-new DM is found.
        const messageChannel = knownChannel ?? pendingChannelUpserts.get(data.channel_id)
        if (fromOther && !readingHere && alerts && !pollComment) {
          if (messageChannel?.type === 'dm') {
            const name = clientsRef.current.find((c) => c.id === data.author)?.name || 'Someone'
            setDmNotifications((prev) => [
              {
                id: data.id ?? `${data.channel_id}-${Date.now()}`,
                channelId: data.channel_id,
                authorId: data.author,
                message:
                  kind === 'call_started'
                    ? `${name} started a call`
                    : kind === 'poke'
                      ? `${name} poked you`
                      : kind === 'activity'
                        ? activityAlertText(data, name)
                        : isPollMessage(data)
                          ? pollAlertText(name)
                          : `${name} sent you a direct message`,
                timestamp: Date.now()
              },
              ...prev.filter((n) => n.channelId !== data.channel_id)
            ])
          }
        }
        // A desktop notification for a DM, a mention or a poke (lib/osNotifyEvents
        // says which; notifyOs applies the settings, DND and deafen).
        const popup = messagePopup(data, {
          selfId: selfIdRef.current,
          channel: messageChannel,
          nameOf: (id) => clientNameIn(clientsRef.current, id),
          now: Date.now(),
          notified: osNotifiedIdsRef.current
        })
        // A poll's text would replace the poll's own DM popup with less; a
        // mention in it still pops up.
        if (popup && !(pollComment && popup.row === 'dm_received')) {
          rememberNotified(osNotifiedIdsRef.current, data.id)
          const { row, ...shown } = popup
          notifyOs(row, shown)
        }
      } else if (ev === 'CallRinging') {
        const now = Date.now()
        const { rings: next, added } = applyRinging(
          ringsRef.current,
          data,
          now,
          serverVoiceChannelRef.current
        )
        commitRings(next)
        // A ring this close to its deadline is a resume replaying it.
        const freshRing = added && data.deadline - now > 5000
        if (freshRing && !dndRef.current) playUiSound('new-message')
        if (freshRing) {
          const nameOf = (id) => clientNameIn(clientsRef.current, id)
          const dm = channelsRef.current.find((c) => c.id === data.channel_id)
          notifyOs('call_ringing', {
            key: `call:${data.channel_id}`,
            title: callTitle(nameOf(data.caller_id)),
            body: callBody(groupDmName(dm, selfIdRef.current, nameOf)),
            target: { kind: 'dm', channelId: data.channel_id, authorId: data.caller_id }
          })
        }
      } else if (ev === 'CallRingEnded') {
        const { rings: next, ended } = applyRingEnded(ringsRef.current, data)
        commitRings(next)
        if (ended && isMissedRing(ended.reason)) noteMissedCall(ended)
        closeOsNotification(`call:${data.channel_id}`)
      } else if (ev === 'ReadStateUpdated') {
        // Private to us: another session (or our own ack) moved a read cursor.
        setReadStates((prev) => ({
          ...prev,
          [data.channel_id]: data.last_acknowledged_message_id
        }))
      } else if (ev === 'ReactionAdded' || ev === 'ReactionRemoved') {
        // { channel_id, message_id, user_id, emoji } — one user's toggle.
        if (data.emoji?.type === 'basic') {
          const added = ev === 'ReactionAdded'
          setChatFeed(
            patchFeed((prev) =>
              prev.map((e) =>
                e.type === 'message' && e.id === data.message_id
                  ? {
                      ...e,
                      reactions: applyReaction(
                        e.reactions || [],
                        data.emoji.value,
                        data.user_id,
                        added,
                        selfIdRef.current
                      )
                    }
                  : e
              )
            )
          )
        }
      } else if (ev === 'InteractableUpdated') {
        // A poll's shared state changed (votes, options, closing). Applied only
        // when newer than what the feed holds (lib/polls/model).
        const poll = data.interactable?.type === 'poll' ? pollFromApi(data.interactable) : null
        if (poll) {
          setChatFeed(
            patchFeed((prev) => patchPoll(prev, data.message_id, (held) => mergePoll(held, poll)))
          )
        }
      } else if (ev === 'InteractableViewerUpdated') {
        // Our own votes on a poll, from any of our devices.
        if (data.state?.type === 'poll') {
          setChatFeed(
            patchFeed((prev) =>
              patchPoll(prev, data.message_id, (held) =>
                applyViewerState(held, data.generation, data.state.my_answer_ids)
              )
            )
          )
        }
      } else if (ev === 'MessageUpdated') {
        // An edit, or async work such as link-unfurl embeds; never a reaction.
        // Carries either the full updated message, or a partial
        // { message_id, embeds }. Patch the matching feed entry in place by id.
        const isFull = data.content !== undefined && data.author !== undefined
        const targetId = data.id ?? data.message_id
        setChatFeed(
          patchFeed((prev) =>
            prev.map((e) => {
              if (e.type !== 'message' || e.id !== targetId) return e
              // A poll keeps whichever of its states is newer.
              return isFull
                ? withHeldPoll(messageFromApi(data), e)
                : { ...e, embeds: embedsFromApi(data.embeds) }
            })
          )
        )
        // A file made public/private or deleted lands here too: refresh a
        // file browser on screen for this channel.
        if (data.channel_id != null && visibleFilesChannelIdsRef.current.has(data.channel_id)) {
          setFilesRevisions(bumpRevision(data.channel_id))
        }
      } else if (ev === 'MessageDeleted') {
        // Tolerate either a full message object or a bare { message_id } / id.
        const removedId =
          data !== null && typeof data === 'object' ? (data.id ?? data.message_id) : data
        setChatFeed(
          patchFeed((prev) => prev.filter((e) => !(e.type === 'message' && e.id === removedId)))
        )
        setLastMentions((prev) =>
          prev[data?.channel_id] === removedId ? { ...prev, [data.channel_id]: null } : prev
        )
        // The event carries the channel's new newest-message id (null if now
        // empty); keep last_message_id in sync so unread derivation stays correct.
        if (data !== null && typeof data === 'object' && 'last_message_id' in data) {
          foldLastMessageId(data.channel_id, deletedFold(data.last_message_id))
        }
        if (data?.channel_id != null && visibleFilesChannelIdsRef.current.has(data.channel_id)) {
          setFilesRevisions(bumpRevision(data.channel_id))
        }
      } else if (ev === 'ChannelCreated' || ev === 'ChannelUpdated') {
        queueChannelUpsert(data)
        // DMs are private, so only server channels reach the traffic log.
        if (ev === 'ChannelCreated' && data.type !== 'dm') {
          logTraffic(data.id, data.name || 'A channel', 'was created', null)
        }
        // Someone else edited the channel we're currently in. Our own edits play
        // the plain "channel edited" cue and mark the echo (consumed here) so this
        // stays silent for them.
        if (
          ev === 'ChannelUpdated' &&
          data.id === selfChannelIdRef.current &&
          Date.now() - lastSelfChannelActionAtRef.current > SELF_CHANNEL_ACTION_MS
        ) {
          playUiSound('your_channel_was_edited')
        }
      } else if (ev === 'ChannelDeleted') {
        // Tolerate either a full channel object or a bare id.
        const removedId = data !== null && typeof data === 'object' ? data.id : data
        // Name only travels on the full-object form, so fall back to the roster
        // copy (still present — this runs before the filter below).
        const removed = channelsRef.current.find((ch) => ch.id === removedId)
        if (removed?.type !== 'dm') {
          logTraffic(removedId, removed?.name || data?.name || 'A channel', 'was deleted', null)
        }
        // A channel event still batched for it would add it back on the flush.
        pendingChannelUpserts.delete(removedId)
        setChannels((prev) => prev.filter((ch) => ch.id !== removedId))
        clearDraft(removedId)
        clearPendingPoll(removedId)
        // Its activity rooms go with it; no ActivityRoomClosed follows.
        setRooms((prev) => channelRoomsDeleted(prev, removedId))
      } else if (ev === 'ActivityRoomOpened') {
        setRooms((prev) => roomOpened(prev, data?.room))
      } else if (ev === 'ActivityRoomUpdated') {
        setRooms((prev) => roomUpdated(prev, data))
      } else if (ev === 'ActivityRoomClosed') {
        setRooms((prev) => roomClosed(prev, data))
      } else if (ev === 'TypingStarted') {
        // { channel_id, client_id, timestamp } — refresh this client's typing
        // entry with a fresh 10s expiry (replacing any existing one). Names come
        // from the roster and self is filtered out at render time.
        const { channel_id, client_id } = data
        setTypingEntries((prev) => [
          ...prev.filter((t) => t.clientId !== client_id),
          { clientId: client_id, channelId: channel_id, expiresAt: Date.now() + TYPING_DURATION_MS }
        ])
      } else if (ev === 'ClientRemoved') {
        // Authoritative roster removal (leave / kick / ban all emit this). `data`
        // is the ClientApiObject itself.
        setClients((prev) => prev.filter((c) => c.id !== data.id))
      } else if (ev === 'ClientKicked') {
        // { client, reason }. A kick only disconnects the client — they stay a
        // server member and may rejoin — so we deliberately DON'T prune the
        // roster here. Pruning would desync: the server still considers them a
        // member and so never re-announces them (NewUser) on rejoin, leaving them
        // invisible to everyone else. Ban is different (see ClientBanned).
        // Chime if someone in our channel was kicked (not our own kick — that's
        // handled on the socket close).
        if (
          data.client?.id !== selfIdRef.current &&
          selfChannelIdRef.current != null &&
          rosterChannelOf(data.client?.id) === selfChannelIdRef.current
        ) {
          playUiSound('neutral_kicked_server_currentchannel')
        }
        if (data.client?.id !== selfIdRef.current) {
          logTraffic(data.client?.id, data.client?.name || 'Someone', 'was kicked', false)
        }
      } else if (ev === 'ClientBanned') {
        // { client, expires_at, reason }. Drop from the roster and record
        // the ban so they surface in the Users tab (where they can be unbanned).
        // The event carries the full client, so no /bans refetch is needed.
        if (
          data.client?.id !== selfIdRef.current &&
          selfChannelIdRef.current != null &&
          rosterChannelOf(data.client?.id) === selfChannelIdRef.current
        ) {
          playUiSound('neutral_banned_server_currentchannel')
        }
        if (data.client?.id !== selfIdRef.current) {
          logTraffic(data.client.id, data.client.name || 'Someone', 'was banned', false)
        }
        setClients((prev) => prev.filter((c) => c.id !== data.client.id))
        setBans((prev) =>
          prev.some((b) => b.user.id === data.client.id)
            ? prev
            : [
                ...prev,
                {
                  reason: data.reason ?? null,
                  expires_at: data.expires_at ?? null,
                  user: data.client
                }
              ]
        )
      } else if (ev === 'VanityCreated') {
        // data is the VanityItem ({ id, type: 'group', name, avatar }). Upsert
        // by id — our own POST gets this broadcast echoed back too.
        const item = { ...data, avatar: assetUrl(data.avatar) }
        setVanity((prev) =>
          prev.some((v) => v.id === item.id)
            ? prev.map((v) => (v.id === item.id ? item : v))
            : [...prev, item]
        )
      } else if (ev === 'VanityDeleted') {
        setVanity((prev) => prev.filter((v) => v.id !== data.id))
        // Strip the dead id from anyone still wearing it.
        setClients((prev) =>
          prev.map((c) =>
            (c.vanity_ids || []).includes(data.id)
              ? { ...c, vanity_ids: c.vanity_ids.filter((id) => id !== data.id) }
              : c
          )
        )
      } else {
        console.warn('[Events] Ignoring unknown event:', ev)
      }
    }

    // Open a socket and run the handshake. Reused for the initial connection and
    // every reconnect; `connect` reassigns the shared `ws` each time.
    const connect = async () => {
      // Identify must carry a live access token: the one from login may have
      // expired while we were disconnected, so refresh first when needed.
      let accessToken
      try {
        const force = forceTokenRefresh
        forceTokenRefresh = false
        accessToken = await getFreshToken({ force })
      } catch {
        // Couldn't refresh (network). Back off and retry; a dead session fires
        // the session-expired handler instead, which tears this effect down.
        scheduleReconnect()
        return
      }
      // App version to report in the Identify handshake (server attaches it to
      // our client record). Best-effort — null if the IPC isn't available.
      const appVersion = withOsName(
        await window.electron?.ipcRenderer?.invoke('get-app-version').catch(() => null)
      )
      if (closedByUs) return
      setIdentifiedVersion(appVersion ?? null)
      ws = new WebSocket(eventSocketUrl())
      eventsWsRef.current = ws
      // True between sending a heartbeat (op 2) and receiving its ack (op 4). If a
      // beat is still unacknowledged when the next is due, the connection is dead.
      let awaitingAck = false

      ws.onopen = () => {
        console.log('WebSocket connected')
        // Resume only when we hold a session and a position to resume from;
        // otherwise identify fresh. The server's reply tells us which we got.
        const canResume = sessionIdRef.current != null && lastEventSeqRef.current != null
        const data = canResume
          ? {
              token: accessToken,
              version: appVersion,
              resume: { session_id: sessionIdRef.current, seq: lastEventSeqRef.current }
            }
          : { token: accessToken, version: appVersion }
        ws.send(JSON.stringify({ op: 1, data }))
      }

      // Heartbeat: prove we're still alive every interval, reporting the last
      // event sequence we've processed. If these stop arriving the server
      // evicts us, so clients that crash or are force-killed (Ctrl+C) stop
      // appearing in the channel. Started by op 15, which names the interval;
      // the server's heartbeat deadline starts there too.
      const startHeartbeat = (intervalMs) => {
        clearHeartbeat()
        awaitingAck = false
        heartbeatTimer = setInterval(() => {
          if (ws.readyState !== WebSocket.OPEN) return
          if (awaitingAck) {
            // Previous heartbeat was never acknowledged — treat as a zombie
            // connection and close it (fires onclose → reconnect).
            console.warn('[Events] Heartbeat not acknowledged; closing dead connection')
            ws.close()
            return
          }
          awaitingAck = true
          ws.send(JSON.stringify({ op: 2, data: lastEventSeqRef.current }))
        }, intervalMs)
      }

      ws.onmessage = (event) => {
        // A malformed frame is one bad message, not a bad connection: throwing
        // out of onmessage would skip the routing below for no reason.
        let msg
        try {
          msg = JSON.parse(event.data)
        } catch (err) {
          console.error('[Events] Dropping unparseable frame:', err)
          return
        }

        // Every frame is { op, data, nonce? }; route by op alone.
        switch (msg?.op) {
          // One-shot reply to our IDENTIFY (op 1): the session and the heartbeat
          // interval the server expects.
          case 15: {
            const interval = msg.data?.heartbeat_interval_ms
            startHeartbeat(
              Number.isFinite(interval) && interval > 0 ? interval : DEFAULT_HEARTBEAT_INTERVAL_MS
            )
            handleIdentifyReply(msg.data)
            return
          }

          // Heartbeat acknowledgement — clears the outstanding beat; no event body.
          case 4:
            awaitingAck = false
            return

          // Voice ticket (op 7): the server's reply to a VoiceStateUpdate that
          // moved us from no channel into a voice one, or to op 14. Hand it to
          // soup, which is opening (or about to open) the voice socket that needs
          // it. The optional voice_endpoint says which host that ticket is good
          // for, and has to travel with it.
          case 7:
            receiveVoiceTicket(msg.data?.ticket, msg.data?.voice_endpoint, msg.nonce)
            return

          // Stream replies (op 12 StreamCreated, op 13 StreamWatching): the
          // answers to soup's CreateStream and WatchStream, matched by nonce.
          case 12:
          case 13:
            receiveStreamReply(msg)
            return

          // A refused request or frame (e.g. an invalid presence update). This is
          // a reply to one message, not a connection fault: surface it and keep
          // the socket. It may answer one of soup's stream or ticket requests; a
          // failed share start or ticket wait is reported by its owner, so it
          // isn't shown twice. An EndStream for a stream already gone is what we asked
          // for: nothing is shown.
          case 0:
            if (isEndOfGoneStream(msg.data)) {
              console.debug('[Events] EndStream: the stream had already ended', msg.data)
              return
            }
            console.warn('[Events] Request refused:', msg.data)
            if (!receiveEventSocketError(msg.data, msg.nonce)) {
              showError(msg.data?.message || 'Request refused by the server')
            }
            return

          // Dispatch: { op: 3, seq, event, data }. Remember the latest sequence
          // so the heartbeat and any resume can report our position.
          case 3:
            if (typeof msg.seq === 'number') lastEventSeqRef.current = msg.seq
            handleEvent(msg.event, msg.data)
            return

          default:
            console.warn('[Events] Dropping frame with unknown op:', msg?.op)
        }
      }

      ws.onclose = (event) => {
        console.log('WebSocket disconnected', event.code, event.reason)
        clearHeartbeat()
        if (eventsWsRef.current === ws) {
          eventsWsRef.current = null
          // Stream replies still owed on this socket will never arrive.
          eventSocketClosed()
        }
        if (closedByUs) return
        // The close code says what to do (the shared table, classifyClose).
        const close = classifyClose(event.code)
        if (close.action === CloseAction.Stop || close.action === CloseAction.Update) {
          closedByUs = true // suppress the reconnect path below
          if (event.code === CloseCode.Kicked || event.code === CloseCode.Banned) {
            // Forced removal by an admin: a reconnect would just be rejected, so
            // tell the user instead of silently dropping to the disconnected screen.
            const banned = event.code === CloseCode.Banned
            showError(`You have been ${banned ? 'banned' : 'kicked'} from the server`, {
              silent: true,
              soundId: banned ? 'you_were_banned' : 'you_kicked_server'
            })
            playUiSound(banned ? 'you_were_banned' : 'you_kicked_server')
            notifyOs(banned ? 'you_were_banned' : 'you_kicked_server', {
              key: 'server:removed',
              title: removedTitle(osServerNameRef.current, { banned })
            })
            handleDisconnect({ skipSound: true })
          } else if (close.action === CloseAction.Update) {
            showError(
              'This version of Pylon is no longer supported by the server; update to continue'
            )
            handleDisconnect()
          } else {
            // Replaced: a newer connection of this login took over.
            showError('Disconnected: this session connected again elsewhere')
            handleDisconnect()
          }
          return
        }
        if (close.action === CloseAction.Reauth) {
          // The server refused our access token (expired, revoked, or the
          // identify was rate limited). Refresh it before the next identify; a
          // refresh the server rejects fires the session-expired handler, which
          // logs us out. One that keeps being refused ends the session here.
          authFailures++
          if (authFailures > MAX_EVENT_AUTH_FAILURES) {
            closedByUs = true
            showError('Session expired — please reconnect', { silent: true })
            handleDisconnect()
            return
          }
          forceTokenRefresh = true
        } else if (close.action === CloseAction.Fresh) {
          // The server couldn't read what we sent: a client bug. Start over
          // without resuming rather than replaying into the same state.
          console.error(`[Events] Server closed the socket: ${close.reason} (${event.code})`)
          sessionIdRef.current = null
          lastEventSeqRef.current = null
          reloadHistory()
        }
        // Recover. We resume if we still hold a session; the next handshake reply
        // decides resume vs. fresh.
        scheduleReconnect()
      }

      ws.onerror = (err) => console.error('WebSocket error:', err)
    }

    // OS connectivity signals, mirroring soup.js's voice socket. On their own the
    // heartbeat needs up to two intervals to notice a zombie link and then waits
    // out the full backoff even though the machine is demonstrably back — the OS
    // already knows both facts sooner.
    const handleOffline = () => {
      if (closedByUs || !ws) return
      if (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING) {
        console.warn('[Events] Network offline; closing socket to recover')
        ws.close() // fires onclose → scheduleReconnect (overlay + chime as usual)
      }
    }
    const handleOnline = () => {
      // Only a scheduled retry is ours to pull forward; a connect already in
      // flight will report for itself.
      if (closedByUs || !reconnectTimer) return
      clearTimeout(reconnectTimer)
      reconnectTimer = null
      // The wait was for the network, not for the server to recover — start the
      // ladder over so a long-backed-off outage doesn't stay down for another
      // 30s after connectivity returns.
      reconnectAttempts = 0
      console.log('[Events] Network back; reconnecting now')
      connect()
    }
    window.addEventListener('offline', handleOffline)
    window.addEventListener('online', handleOnline)

    // First connection. The first IDENTIFY is always fresh (session refs were
    // cleared above), so the server's Ready event — pushed right after the
    // Authenticated handshake — is our starting channel/client state.
    connect()

    return () => {
      closedByUs = true
      window.removeEventListener('offline', handleOffline)
      window.removeEventListener('online', handleOnline)
      if (reconnectTimer) clearTimeout(reconnectTimer)
      clearTimeout(rejoinTimeoutRef.current)
      clearTimeout(channelFlushTimer)
      clearHeartbeat()
      if (ws) ws.close()
      eventsWsRef.current = null
    }
  }, [
    token,
    loadChannelHistory,
    handleDisconnect,
    logTraffic,
    failRecovery,
    isReconnectRecovering,
    commitRings,
    noteMissedCall
  ])

  // #endregion

  // #region ─── Messages: typing, send, edit, react, files ────────────
  // Drop typing entries as they expire. Re-scheduled to the soonest expiry each
  // time the set changes (no always-on interval); a fresh TypingStarted bumps an
  // entry's expiry and re-runs this.
  useEffect(() => {
    if (typingEntries.length === 0) return
    const soonest = Math.min(...typingEntries.map((t) => t.expiresAt))
    const id = setTimeout(
      () => {
        setTypingEntries((prev) => prev.filter((t) => t.expiresAt > Date.now()))
      },
      Math.max(0, soonest - Date.now())
    )
    return () => clearTimeout(id)
  }, [typingEntries])

  // Announce to the server that we're typing in a channel, throttled to one
  // ping per TYPING_DURATION there so we don't hit the endpoint on every
  // keystroke.
  const handleTyping = (channelId) => {
    if (channelId == null) return
    const now = Date.now()
    if (now - (lastTypingSentRef.current.get(channelId) ?? 0) < TYPING_DURATION_MS) return
    lastTypingSentRef.current.set(channelId, now)
    authFetch(`${apiBase()}/channels/${channelId}/typing`, {
      method: 'POST'
    }).catch((err) => console.error('Failed to send typing:', err))
  }

  // Send a chat message (with any attachments) from a chat tab to its channel.
  // Each attachment goes up under the name and description set in the
  // composer. `public` mints a share token for that file at upload and is
  // left off for a private one. `poll`, an `interactable` (lib/polls/draft
  // draftToWire), sends a poll instead, with the text as its comment and no
  // files. Resolves to whether the server took the message.
  const handleSendMessage = async (tab, text, attachments, replyToId, poll = null) => {
    const channelId = tab.ref
    if (channelId == null) return false
    // Sending from a preview tab pins it.
    if (!tab.pinned) dispatchTabs({ type: 'pin', tabId: tab.id })
    // Answering means the conversation has been caught up on.
    setUnreadMarkers((prev) => withoutMarker(prev, channelId))
    // From a window short of the present, the chat goes back to it first, so
    // the message lands in view (it is started before the send, so the echo
    // counts as arriving during that load and is caught up on). An in-flight
    // jump is cancelled so it cannot yank the view away after sending; one that
    // had dropped a newest-page load gives way to that load again.
    if (!windowOf(feedWindows, channelId).atLatest) {
      jumpToPresent(channelId)
    } else if (historyEntry(historyRef.current, channelId).loading === 'jump') {
      const entry = historyEntry(historyRef.current, channelId)
      if (entry.reloadAfterJump) {
        loadChannelHistory(channelId)
      } else {
        entry.gen++
        entry.loading = null
        setChatFeed((state) => failLoad(state, channelId, null))
      }
    }

    const payload = {
      content: text || undefined,
      ...(poll
        ? { interactable: poll }
        : {
            attachments: attachments.map((a, i) => ({
              ref: i,
              filename: a.name,
              description: a.description.trim() || null,
              ...(a.public ? { public: true } : {})
            }))
          }),
      // Replies are same-channel only, so `channel_id` is left off (the server
      // rejects it when it names another channel). `fail_if_not_exists` keeps
      // its default: replying to a message that's since been deleted fails
      // loudly rather than silently sending a bare message.
      message_reference: replyToId ? { message_id: replyToId } : undefined
    }

    const formData = new FormData()
    formData.append(
      'payload_json',
      new Blob([JSON.stringify(payload)], { type: 'application/json' })
    )
    attachments.forEach((a, i) => formData.append(`files[${i}]`, a.file, a.name))
    attachments.forEach((a) => URL.revokeObjectURL(a.url))

    try {
      const res = await authFetch(`${apiBase()}/channels/${channelId}/messages`, {
        method: 'POST',
        body: formData
      })
      await throwIfError(res)
      playUiSound('chat_message_outbound')
      // The server broadcasts MessageCreated back to us too, which appends it to the feed
      return true
    } catch (err) {
      if (poll) {
        showError(pollSendErrorText(err), err)
        return false
      }
      // fetch rejects with a TypeError when the connection drops. Mid-upload
      // that is usually the server (or a proxy in front of it) refusing the
      // body and closing the socket before its error response could be read.
      const reason =
        err instanceof TypeError && attachments.length
          ? 'the server closed the connection during the upload. The attachment may be larger than it accepts.'
          : err.message
      showError(`Failed to send message: ${reason}`, err)
      return false
    }
  }

  // Run a poll action from a chat (`action`: 'vote', 'unvote', 'add',
  // 'remove', 'close', or 'voters' for a page of voter ids). A changed poll
  // comes back whole and goes through the same merge as the live events, so
  // a late answer never rolls the card back. Refusals are explained here and
  // rethrown for the card: a closed poll shows closed, a removed option goes,
  // and a refused new option is left to the card to explain beside its field.
  const handlePollAction = async (channelId, messageId, action, payload = {}) => {
    if (action === 'voters') {
      const { answerId, after, limit } = payload
      return pollApi.listVoters(channelId, messageId, answerId, { after, limit })
    }
    const patch = (update) => setChatFeed(patchFeed((prev) => patchPoll(prev, messageId, update)))
    try {
      const poll = await POLL_REQUESTS[action](channelId, messageId, payload)
      patch((held) => mergePoll(held, poll))
      return poll
    } catch (err) {
      if (err.code === 'poll_closed') {
        patch((held) => markPollClosed(held, serverNow()))
        showWarning('This poll has closed.')
      } else if (err.code === 'poll_answer_not_found') {
        patch((held) => withoutAnswer(held, payload.answerId))
        // Removing an option someone else already removed is done, not a problem.
        if (action !== 'remove') showWarning('That option was removed from the poll.')
      } else if (!(action === 'add' && addOptionErrorText(err.code))) {
        showError(pollActionErrorText(action, err), err)
      }
      throw err
    }
  }

  // A poll's access in a channel, as activityAccessIn: 'unsupported' on a
  // server without polls, 'forbidden' without CREATE_POLLS (a DM participant
  // always may). The server also applies channel overwrites and answers 403.
  const pollAccessIn = (channelId) => {
    if (!pollLimits(getServerLimits())) return 'unsupported'
    const dm = channels.find((c) => c.id === channelId)?.type === 'dm'
    return dm || hasPermission(PERM_CREATE_POLLS) ? 'ok' : 'forbidden'
  }

  // Edit one of our own messages. The server validates ownership (only the
  // author may edit) and broadcasts MessageUpdated with the new content and an
  // edited_timestamp, which patches the feed entry in place — so we don't touch
  // local state here on success, mirroring how send relies on MessageCreated.
  const handleEditMessage = async (channelId, messageId, content) => {
    const trimmed = content.trim()
    if (!trimmed) return

    if (channelId == null) return

    try {
      const res = await authFetch(
        `${apiBase()}/channels/${channelId}/messages/${messageId}`,
        jsonInit('PATCH', { content: trimmed })
      )
      await throwIfError(res)
      // The server broadcasts MessageUpdated back to us, patching the feed entry.
    } catch (err) {
      showError(`Failed to edit message: ${err.message}`, err)
    }
  }

  // Flip our own reaction in the local feed (add / bump / un-react).
  const toggleReactionLocal = (messageId, emoji) => {
    const self = selfIdRef.current
    setChatFeed(
      patchFeed((prev) =>
        prev.map((e) => {
          if (e.type !== 'message' || e.id !== messageId) return e
          const reactions = e.reactions || []
          const had = !!reactions.find((r) => r.emoji === emoji)?.me
          return { ...e, reactions: applyReaction(reactions, emoji, self, !had, self) }
        })
      )
    )
  }

  // Toggle a reaction: optimistic local flip, then PUT (add) or DELETE
  // (remove) with the emoji as the path segment. The server's ReactionAdded /
  // ReactionRemoved echo then matches the flip and changes nothing; on request
  // failure we flip back.
  const handleReactMessage = async (messageId, emoji) => {
    const entry = feed.find((e) => e.type === 'message' && e.id === messageId)
    if (!entry) return
    const had = !!(entry.reactions || []).find((r) => r.emoji === emoji)?.me
    toggleReactionLocal(messageId, emoji)

    try {
      const res = await authFetch(
        `${apiBase()}/channels/${entry.channelId}/messages/${messageId}/reactions/${encodeURIComponent(emoji)}`,
        { method: had ? 'DELETE' : 'PUT' }
      )
      await throwIfError(res)
    } catch (err) {
      toggleReactionLocal(messageId, emoji)
      showError(`Failed to ${had ? 'remove' : 'add'} reaction: ${err.message}`, err)
    }
  }

  // Fill a reaction chip's reactors for its hover tooltip, once per chip. Skipped
  // when the ids we already know (plus ourselves via `me`) account for every
  // reaction. Live events keep the list current afterwards. If the count moved
  // while the request was out, the page may be stale (it could still list
  // someone who just un-reacted), so it's dropped and the next hover refetches.
  const reactorRequestsRef = useRef(new Set())
  const handleLoadReactors = async (messageId, emoji, limit) => {
    const entry = feed.find((e) => e.type === 'message' && e.id === messageId)
    const chip = entry?.reactions?.find((r) => r.emoji === emoji)
    if (!chip || chip.reactorsLoaded) return
    const self = String(selfIdRef.current)
    const others = (chip.userIds || []).filter((id) => String(id) !== self).length
    if (others + (chip.me ? 1 : 0) >= chip.count) return

    const key = `${messageId}:${emoji}`
    if (reactorRequestsRef.current.has(key)) return
    reactorRequestsRef.current.add(key)
    try {
      const fetched = await fetchReactors(entry.channelId, messageId, emoji, limit)
      setChatFeed(
        patchFeed((prev) =>
          prev.map((e) =>
            e.type === 'message' && e.id === messageId
              ? {
                  ...e,
                  reactions: (e.reactions || []).map((r) => {
                    if (r.emoji !== emoji || r.count !== chip.count) return r
                    const known = new Set((r.userIds || []).map(String))
                    const added = fetched.filter((id) => !known.has(String(id)))
                    return {
                      ...r,
                      userIds: [...(r.userIds || []), ...added],
                      reactorsLoaded: true
                    }
                  })
                }
              : e
          )
        )
      )
    } catch (err) {
      // Only the tooltip suffers; the next hover tries again.
      console.error('Failed to load reactors:', err)
    } finally {
      reactorRequestsRef.current.delete(key)
    }
  }

  // Delete a message: ours, or anyone's as a moderator (see canModerateIn). The
  // server validates the permission and broadcasts MessageDeleted; we also drop
  // it locally on success so it disappears immediately even if the broadcast is
  // delayed (the broadcast is idempotent).
  const handleDeleteMessage = async (channelId, messageId) => {
    if (channelId == null) return

    try {
      const res = await authFetch(`${apiBase()}/channels/${channelId}/messages/${messageId}`, {
        method: 'DELETE'
      })
      await throwIfError(res)
      setChatFeed(
        patchFeed((prev) => prev.filter((e) => !(e.type === 'message' && e.id === messageId)))
      )
    } catch (err) {
      showError(`Failed to delete message: ${err.message}`, err)
    }
  }

  // Right-click a channel → Files: open that channel's Files tab.
  const handleOpenFiles = (channelId) => openTab('files', channelId)

  // Connection Info, from the voice bar's status strip or its e2ee badge and the
  // self context menu: opens as the active pane's preview, brings an open one to
  // the front (with its pane), or closes it when it is already in front. `show`
  // (the badge, the context menu) never closes.
  const connectionInfoActive = currentTab?.kind === 'connection-info'
  const handleConnectionInfo = ({ show = false } = {}) => {
    if (connectionInfoActive) {
      if (!show) dispatchTabs({ type: 'close', tabId: currentTab.id })
      return
    }
    const tabId = [activePane(layout), ...layout.panes.filter((p) => p.id !== layout.activePaneId)]
      .flatMap((p) => p.tabIds)
      .find((id) => layout.tabs[id].kind === 'connection-info')
    if (tabId) dispatchTabs({ type: 'activate', tabId })
    else openTab('connection-info')
  }

  // One page of a channel's files (FileApiObject[], newest first). Unset
  // filters are left out of the query. Rethrows after the toast so the browser
  // can show its inline error line too.
  const handleListFiles = async (channelId, { before, q, type, limit = 50 } = {}) => {
    const query = new URLSearchParams({ limit: String(limit) })
    if (before != null) query.set('before', before)
    if (q) query.set('q', q)
    if (type) query.set('type', type)
    try {
      const res = await authFetch(`${apiBase()}/channels/${channelId}/files?${query}`)
      await throwIfError(res)
      const data = await res.json()
      return Array.isArray(data) ? data : []
    } catch (err) {
      showError(`Failed to load files: ${err.message}`, err)
      throw err
    }
  }

  // Make a file public (mint a share link) or private (revoke it). The server
  // broadcasts MessageUpdated when something changed, which updates the feed
  // and the file browser; nothing is patched locally. Returns the updated
  // FileApiObject, or null on failure.
  const handleSetFilePublic = async (channelId, fileId, isPublic) => {
    try {
      const res = await authFetch(
        `${apiBase()}/channels/${channelId}/files/${fileId}`,
        jsonInit('PATCH', { public: isPublic })
      )
      await throwIfError(res)
      return await res.json()
    } catch (err) {
      showError(`Failed to make file ${isPublic ? 'public' : 'private'}: ${err.message}`, err)
      return null
    }
  }

  // Delete a file. Its message stays (ChatPanel shows "File removed" once it is
  // empty); the MessageUpdated broadcast carries the change. Returns success.
  const handleDeleteFile = async (channelId, fileId) => {
    try {
      const res = await authFetch(`${apiBase()}/channels/${channelId}/files/${fileId}`, {
        method: 'DELETE'
      })
      await throwIfError(res)
      return true
    } catch (err) {
      showError(`Failed to delete file: ${err.message}`, err)
      return false
    }
  }

  // A reset code is shown once, in a small modal with a Copy button.
  const [resetCode, setResetCode] = useState(null)
  const handleIssueResetCode = async (clientId) => {
    const name = clients.find((c) => c.id === clientId)?.name ?? 'this user'
    try {
      const res = await authFetch(`${apiBase()}/clients/${clientId}/reset-code`, {
        method: 'POST'
      })
      await throwIfError(res)
      const data = await res.json()
      setResetCode({ name, code: formatResetCode(data.code), expiresAt: data.expires_at })
    } catch (err) {
      showError(`Failed to issue a reset code: ${err.message}`, err)
    }
  }
  const copyResetCode = () =>
    navigator.clipboard.writeText(resetCode.code).then(
      () => showSuccess('Reset code copied'),
      (err) => console.error('Copy reset code failed:', err)
    )

  // Copy a file's share link: the absolute URL, which is what someone without
  // a session needs.
  const handleCopyLink = (publicUrl) => {
    const url = assetUrl(publicUrl)
    if (!url) return
    navigator.clipboard.writeText(url).then(
      () => showSuccess('Link copied'),
      (err) => console.error('Copy link failed:', err)
    )
  }

  // Save a file from the browser through the main process's save dialog (same
  // path as ChatPanel's attachment download).
  const handleDownloadFile = async ({ url, name }) => {
    const result = await window.electron.ipcRenderer
      .invoke('download-file', { url, filename: name })
      .catch((err) => ({ ok: false, error: err.message }))
    if (!result?.ok && !result?.canceled) {
      showError(`Failed to download ${name}: ${result?.error || 'unknown error'}`)
    }
  }

  // #endregion

  // #region ─── Presence and auto-idle ────────────────────────────────
  // Broadcast our mic-mute / deafen status, keeping our current channel.
  const sendStatus = (selfMute, selfDeaf) =>
    sendVoiceState({ self_mute: selfMute, self_deaf: selfDeaf })

  useEffect(() => {
    sendStatus(micMuted, deafened)
  }, [micMuted, deafened])

  // Soup asks for, watches and ends screen streams (ops 8-11) on this socket.
  // Registered once: the ref always names the live socket.
  useEffect(() => {
    setEventSocketSender((frame) => {
      if (eventsWsRef.current?.readyState !== WebSocket.OPEN) return false
      eventsWsRef.current.send(JSON.stringify(frame))
      return true
    })
    return () => setEventSocketSender(null)
  }, [])

  // Soup gets its voice tickets through this socket (see setVoiceServerHooks):
  // op 14 while the backend lists us in voice, or an op 5 back into our
  // channel when a fresh Ready showed the backend lost us.
  useEffect(() => {
    setVoiceServerHooks({
      requestTicket: () => {
        const socket = eventsWsRef.current
        if (socket?.readyState !== WebSocket.OPEN) return 'offline'
        if (serverVoiceChannelRef.current != null) {
          socket.send(
            JSON.stringify({ op: REQUEST_VOICE_TICKET_OP, data: null, nonce: nextNonce() })
          )
          return 'sent'
        }
        const channelId = voiceStateRef.current.channel_id
        if (channelId == null) return 'not-in-voice'
        return sendVoiceState({ channel_id: channelId }) ? 'sent' : 'offline'
      },
      inVoice: () => serverVoiceChannelRef.current != null || rejoinAfterReadyRef.current
    })
    return () => setVoiceServerHooks({})
  }, [sendVoiceState])

  // Closing the window or reloading the renderer ends our voice session, but a
  // closed event socket no longer takes us out of voice (the backend waits out
  // its grace first). So leave explicitly.
  useEffect(() => {
    const leaveVoice = () => {
      const socket = eventsWsRef.current
      if (voiceStateRef.current.channel_id == null || socket?.readyState !== WebSocket.OPEN) return
      socket.send(JSON.stringify({ op: 5, data: { channel_id: null } }))
    }
    window.addEventListener('pagehide', leaveVoice)
    return () => window.removeEventListener('pagehide', leaveVoice)
  }, [])

  // Automatic updates wait for the gateway handshake and retry silently if
  // disconnected. The hook tracks which Away transitions belong to auto idle.
  const sendAutoPresence = useCallback((patch) => {
    if (!sessionIdRef.current || eventsWsRef.current?.readyState !== WebSocket.OPEN) return false
    eventsWsRef.current.send(JSON.stringify({ op: 6, data: patch, nonce: nextNonce() }))
    return true
  }, [])

  const manualStatusSelected = useAutoIdle({
    scope: token ? JSON.stringify([connectedServer?.host, client?.id]) : null,
    connected: !!token && connectionStatus === 'connected',
    status: statusOf(presences[client?.id]),
    send: sendAutoPresence,
    // Talking unmuted in voice counts as activity (no mouse/keyboard needed).
    talking: voice.selfTalkingStore,
    muted: micMuted || deafened
  })

  // Manual presence (op 6) is a patch: omitted fields are preserved server-side.
  // `status_message: null` clears the message and must survive the trip.
  const sendPresence = useCallback(
    (patch) => {
      if (patch.status == null && !('status_message' in patch)) return
      if ('status_message' in patch) {
        const { message, error } = validateMessage(patch.status_message)
        if (error) {
          showError(error)
          return
        }
        patch = { ...patch, status_message: message }
      }
      if (eventsWsRef.current?.readyState !== WebSocket.OPEN) {
        showError('Not connected — presence not updated')
        return
      }
      eventsWsRef.current.send(JSON.stringify({ op: 6, data: patch, nonce: nextNonce() }))
      if (patch.status != null) manualStatusSelected()
      // No optimistic update: the server echoes PresenceUpdate to us too, and it
      // arbitrates between our devices (last write wins). Guessing here would
      // flicker whenever another device wins the race.
    },
    [showError, manualStatusSelected]
  )

  // Full resync. The gateway is the live path; this is for recovering after a
  // reconnect that resumed (no fresh Ready, so no new presence snapshot).
  const refreshPresences = useCallback(async () => {
    if (!token) return
    try {
      const res = await authFetch(`${apiBase()}/presences`)
      const list = await (await throwIfError(res)).json()
      setPresences(Object.fromEntries((list || []).map((p) => [p.client_id, p])))
    } catch (err) {
      console.warn('[Presence] resync failed:', err.message)
    }
  }, [token])

  // Mirrored into a ref so the socket effect can call it without listing it as a
  // dep — that effect owns the connection and must not re-run when a callback
  // identity changes, or every render would drop and rebuild the WebSocket.
  useEffect(() => {
    refreshPresencesRef.current = refreshPresences
  }, [refreshPresences])

  // #endregion

  // #region ─── Settings overlay and app shortcuts ────────────────────
  const [showSettings, setShowSettings] = useState(false)
  // Exit animation is handled by AnimatePresence in the JSX below, so open/
  // close are plain state flips — closing never blocks on a timer.
  const openSettings = () => setShowSettings(true)
  const closeSettings = () => setShowSettings(false)
  const overlayAnim = useAnimationCategory('overlays')

  const ringOverlayOpen = !!token && rings.size > 0 && !ringsHidden

  // Focused Escape closes the topmost open layer, one per press, in stacking
  // order (incoming calls → settings overlay → roles/groups menu → an image
  // opened from a Files tab → the active pane's tab when it is a preview → a
  // focused stream in the active pane). Skips when a nested control already handled the key
  // (defaultPrevented, e.g. an open picker or a right-click menu) so it never
  // yanks a layer out from under one. Incoming calls are only hidden, never
  // declined. Pinned tabs never close on Escape. The stream layer is last:
  // with 2+ streams it drops back to the grid, unless that would change nothing
  // (a sole stream and the only watched stream are always focused), never while
  // OS-fullscreen, where Escape belongs to the browser, and theatre mode's own
  // captured Escape runs before this ever sees the key.
  useEffect(() => {
    const activeShowsStreams = activeTab(layout)?.kind === 'streams'
    const streamFocusEscapable = () => {
      if (!activeShowsStreams || poppedOut || document.fullscreenElement) return false
      const { canUnfocus } = resolveStreamFocus({
        streams: allVideoStreamsRef.current,
        selectedTileId: selectedTileIdRef.current,
        watchedTileIds: watchedTileIdsRef.current
      })
      return canUnfocus
    }
    const { activeTabId, previewTabId } = activePane(layout)
    const previewActive = activeTabId != null && activeTabId === previewTabId
    const onKeyDown = (e) => {
      if (e.key !== 'Escape' || e.defaultPrevented) return
      if (ringOverlayOpen) setRingsHidden(true)
      else if (showSettings) setShowSettings(false)
      else if (rolesGroupsOpen) setRolesGroupsOpen(false)
      else if (resetCode) setResetCode(null)
      // ImageViewer closes itself on Escape without claiming the key, so its
      // layer is listed here to keep the Files tab under it open.
      else if (filesViewerImage) setFilesViewerImage(null)
      else if (previewActive) dispatchTabs({ type: 'close', tabId: activeTabId })
      else if (streamFocusEscapable()) setSelectedTileId(null)
      else return
      e.preventDefault()
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [
    ringOverlayOpen,
    showSettings,
    rolesGroupsOpen,
    resetCode,
    filesViewerImage,
    layout,
    poppedOut
  ])

  // #endregion

  // #region ─── Tab navigation helpers ────────────────────────────────
  // In-app tab shortcuts (Settings → Keybinds), off while Settings is open so
  // nothing changes behind it.
  const { appShortcutSettings } = useSettings()
  const goToTab = (tabId) => {
    if (tabId) dispatchTabs({ type: 'activate', tabId })
  }
  // Whether a closed tab's subject still exists (the prune's test), for
  // reopening the last such tab.
  const closedTabExists = () => {
    const subjects = {
      channelIds: new Set(visibleChannels.map((c) => c.id)),
      clientIds: new Set(clients.map((c) => c.id)),
      bansGone: !canBanMembers,
      adminGone: !canManageServer
    }
    return (content) => !tabSubjectGone(content, subjects)
  }
  const reopenClosedTab = () => dispatchTabs({ type: 'reopen', exists: closedTabExists() })
  useAppShortcuts(
    appShortcutSettings,
    {
      nextTab: () => goToTab(cycleTarget(layout, 1)),
      prevTab: () => goToTab(cycleTarget(layout, -1)),
      // Never the connected group: a shortcut must not hang up.
      closeTab: () => {
        if (currentTab && !isGroupTab(layout, currentTab.id)) {
          guardedDispatchTabs({ type: 'close', tabId: currentTab.id })
        }
      },
      reopenTab: reopenClosedTab,
      ...Object.fromEntries(
        Array.from({ length: 8 }, (_, i) => [`tab${i + 1}`, () => goToTab(tabAtIndex(layout, i))])
      ),
      lastTab: () => goToTab(tabAtIndex(layout, -1))
    },
    !!token && !showSettings
  )

  // #endregion

  // #region ─── Display helpers: names, icons, call bar ───────────────
  const connected = !!token
  const serverDisplayName = serverName ?? connectedServer?.nickname ?? 'Connected'
  const titleText = connectedServer
    ? `${serverDisplayName} | Joined as ${connectedServer.username}`
    : ''

  // Names of other clients typing in a channel (self excluded).
  const typingUsersIn = (channelId) =>
    typingEntries
      .filter((t) => t.channelId === channelId && t.clientId !== client?.id)
      .map((t) => clients.find((c) => c.id === t.clientId)?.name)
      .filter(Boolean)

  const nameOf = (id) => clients.find((c) => c.id === id)?.name
  const channelOf = (id) => channels.find((c) => c.id === id)
  const channelName = (ch) =>
    ch?.type === 'dm' ? dmDisplayName(ch, client?.id, nameOf) : (ch?.name ?? 'Channel')
  // A DM's header icon: the other participant's avatar in a 1:1, a group glyph
  // (isGroupDm) otherwise.
  const dmAvatarOf = (dm) => {
    const others = dmOthers(dm, client?.id)
    return others.length === 1 ? clients.find((c) => c.id === others[0].id)?.avatar : undefined
  }
  const isGroupDm = (dm) => dmOthers(dm, client?.id).length > 1

  // The session's error has no sidebar row in a DM call, so it shows at the top
  // of a pane showing that DM's Chat or Streams, under its call bar.
  const dmCallErrorIn = (tab) => {
    const dmId =
      (tab?.kind === 'chat' || tab?.kind === 'streams') &&
      channels.find((c) => c.id === tab.ref)?.type === 'dm'
        ? tab.ref
        : null
    return voice.error && dmId != null && voice.errorChannelId === dmId ? (
      <div className="channel-error dm-call-error">{voice.error}</div>
    ) : null
  }

  // The voice channel or call we are in, as a warning before leaving it names it.
  const voiceChannel =
    voice.channelId != null ? channels.find((c) => c.id === voice.channelId) : null
  const leavingVoice = voiceChannel
    ? leavingText(channelName(voiceChannel), voiceChannel.type === 'dm')
    : null
  const movingToCall =
    pendingMove && (pendingMove.kind === 'user' || channelOf(pendingMove.toId)?.type === 'dm')
  const callRunning = pendingMove && clients.some((c) => c.channel_id === pendingMove.toId)
  const voiceSwitch =
    pendingMove && leavingVoice
      ? voiceSwitchText({
          leaving: leavingVoice,
          to: pendingMove.to,
          into: !movingToCall ? 'channel' : callRunning ? 'running-call' : 'call'
        })
      : null

  // One card per DM call ringing us; a group DM's card also names the group.
  const incomingCalls = [...rings].map(([channelId, ring]) => {
    const dm = channels.find((c) => c.id === channelId)
    const caller = clients.find((c) => c.id === ring.callerId)
    return {
      channelId,
      deadline: ring.deadline,
      callerName: caller?.name || 'Someone',
      callerAvatar: caller?.avatar,
      groupName: dm && isGroupDm(dm) ? dmDisplayName(dm, client?.id, nameOf) : null,
      leaving: voice.channelId !== channelId ? leavingVoice : null
    }
  })

  // A DM's display name (its chat's poke target), undefined for a channel.
  const dmNameOf = (channelId) => {
    const ch = channels.find((c) => c.id === channelId)
    return ch?.type === 'dm' ? dmDisplayName(ch, client?.id, nameOf) : undefined
  }

  // Sidebar rows lit as being looked at: the chat, Channel Details or Files
  // tab each pane has in front, except the joined channel's own chat.
  const previewingChannelIds = useMemo(
    () => visibleChannelRefs(layout, selfChannelId),
    [layout, selfChannelId]
  )

  // A channel's icon for its tab: a DM's partner avatar (a group glyph for a
  // group DM), a channel's own icon, else `fallback`.
  const channelIconOf = (ch, fallback) => {
    const dm = ch?.type === 'dm' ? ch : null
    const src = dm ? dmAvatarOf(dm) : assetUrl(ch?.channel_icon)
    if (src) return <img src={src} alt="" />
    if (dm && isGroupDm(dm)) return <IconUsersGroup size={17} stroke={2} />
    if (dm) return <IconUser size={17} stroke={2} />
    return fallback
  }
  // What a chat's beginning-of-history marker shows: the channel's or DM's
  // name, and its icon (a 1:1 DM's partner avatar), or null for the fallback.
  const chatChannelInfo = (channelId) => {
    const ch = channelOf(channelId)
    const dm = ch?.type === 'dm'
    return {
      type: dm ? 'dm' : 'channel',
      name: channelName(ch),
      icon: (dm ? dmAvatarOf(ch) : assetUrl(ch?.channel_icon)) || null
    }
  }

  // A DM chat's call button beside its composer; a channel's chat has none.
  const chatCallAction = (tab) => {
    const dm = channelOf(tab.ref)
    if (dm?.type !== 'dm') return null
    if (voice.pendingChannelId === dm.id) {
      return { state: 'joining', title: 'Joining…', disabled: true }
    }
    if (voice.pendingChannelId != null) {
      return { state: 'switching', title: 'Switching call…', disabled: true }
    }
    if (voice.channelId === dm.id) {
      return voice.joined
        ? { state: 'leave', title: 'Leave call', onClick: () => voice.leave() }
        : { state: 'joining', title: 'Joining…', disabled: true }
    }
    // Who is already in the DM's call (we aren't).
    const members = clients.filter((c) => c.channel_id === dm.id && c.id !== client?.id)
    const onClick = () => handleJoinDmCall(dm, tab)
    if (!members.length) return { state: 'start', title: 'Start call', onClick }
    const names = members.map((m) => m.name || 'Unknown')
    return { state: 'join', title: `Join call — ${inCallText(names)}`, onClick }
  }

  // The call bar over a DM's Chat or Streams view while the DM has a call, or
  // null. With the DM's Chat in front in another pane, its Streams has none.
  const callBarFor = (tab) => {
    if (tab?.kind !== 'chat' && tab?.kind !== 'streams') return null
    const dm = channelOf(tab.ref)
    if (dm?.type !== 'dm') return null
    const state = dmCallState(dm.id, selfChannelId, clients)
    if (state == null) return null
    const chatInFront =
      tab.kind === 'streams' &&
      layout.panes.some((p) => {
        const shown = layout.tabs[p.activeTabId]
        return shown?.kind === 'chat' && shown.ref === dm.id
      })
    if (chatInFront) return null
    const joined = state === 'joined'
    // Join follows the composer's call button.
    const action = joined ? null : chatCallAction(tab)
    let join = null
    if (action?.state === 'join') {
      join = { label: 'Join', title: action.title, onClick: action.onClick }
    } else if (action?.state === 'joining') {
      join = { label: 'Joining…', title: action.title, disabled: true }
    } else if (action?.state === 'switching') {
      join = { label: 'Join', title: action.title, disabled: true }
    }
    const tileOwners = joined
      ? allVideoStreams.filter((s) => s.kind === 'video').map((s) => s.clientId)
      : []
    return {
      channelId: dm.id,
      // The bar reads who is speaking from the store and builds its entries with it.
      speaking: voice.speaking,
      entriesFor: (speaking) =>
        callBarEntries({
          channelId: dm.id,
          participants: [{ id: client?.id }, ...dmOthers(dm, client?.id)],
          selfId: client?.id,
          joined,
          clientsById: new Map(clients.map((c) => [c.id, c])),
          speaking,
          selfMuted: micMuted,
          selfDeafened: deafened,
          streamers: new Set(liveStreams.get(dm.id) ?? []),
          tileOwners: new Set(tileOwners),
          ringing: new Set(outgoingRings.channelId === dm.id ? outgoingRings.rings.keys() : []),
          isOffline: (id) => statusOf(presences[id]) === 'offline'
        }),
      joined,
      startedAt: callStartedAt(feed, dm.id),
      compact: tab.kind === 'streams',
      expanded: callBarExpanded,
      onToggleExpanded: toggleCallBarExpanded,
      join,
      onRing: (userId) => handleRingParticipant(dm.id, userId),
      onWatchStream: handleWatchStream
    }
  }

  const focusPopout = () => {
    if (popoutWindowRef.current && !popoutWindowRef.current.closed) popoutWindowRef.current.focus()
  }

  // #endregion

  // #region ─── Tab chrome: render, describe, menus ───────────────────
  // Each chat's rows, filtered once per change of the feed rather than on
  // every render, so a chat's feed keeps its identity while the feed does.
  const chatFeedOf = useMemo(() => {
    const byChannel = new Map()
    return (channelId) => {
      if (!byChannel.has(channelId)) {
        byChannel.set(
          channelId,
          feed.filter((e) => e.type === 'system' || e.channelId === channelId)
        )
      }
      return byChannel.get(channelId)
    }
  }, [feed])

  // What a chat's callbacks run: this render's code, behind wrappers that keep
  // one identity, so ChatPanel's callbacks stay the same from render to render.
  const chatHandlers = useLatestHandlers({
    send: (tabId, ...args) => handleSendMessage(layout.tabs[tabId], ...args),
    edit: handleEditMessage,
    deleteMessage: handleDeleteMessage,
    setFilePublic: handleSetFilePublic,
    deleteFile: handleDeleteFile,
    copyLink: handleCopyLink,
    react: handleReactMessage,
    loadReactors: handleLoadReactors,
    typing: handleTyping,
    loadOlder: loadOlderMessages,
    loadNewer: loadNewerMessages,
    retry: retryHistory,
    jumpToPresent,
    landed: clearLanding,
    jumpTo: jumpToMessage,
    // "Mark as read" is a command, so it acks at once wherever the list is
    // scrolled; left to the caught-up rule, a refocus while scrolled up would
    // bring the divider back at the old cursor.
    dismissUnread: (channelId) => {
      setUnreadMarkers((prev) => withoutMarker(prev, channelId))
      const latest = channels.find((c) => c.id === channelId)?.last_message_id ?? null
      if (!token || latest === (readStates[channelId] ?? null)) return
      setReadStates((prev) => ({ ...prev, [channelId]: latest }))
      markChannelRead(channelId, latest)
    },
    unreadSeen: (channelId, afterId) =>
      setUnreadMarkers((prev) => withMarkerSeen(prev, channelId, afterId)),
    atBottom: (tabId, channelId, atBottom) =>
      setChatsAtBottom((prev) => withPanelAtBottom(prev, tabId, channelId, atBottom)),
    startActivity: handleStartActivity,
    joinRoom: handleJoinRoom,
    watchTogether: handleWatchTogether,
    poll: handlePollAction
  })
  // Each chat tab's callbacks, bound once to its tab and channel; a tab that
  // moves to another channel gets a new set.
  const [chatHandlerSets] = useState(() => new Map())
  const chatHandlersOf = (tab) => {
    const held = chatHandlerSets.get(tab.id)
    if (held?.channelId === tab.ref) return held.handlers
    const handlers = bindChatHandlers(chatHandlers, tab.id, tab.ref)
    chatHandlerSets.set(tab.id, { channelId: tab.ref, handlers })
    return handlers
  }
  useEffect(() => {
    for (const tabId of chatHandlerSets.keys()) {
      if (!layout.tabs[tabId]) chatHandlerSets.delete(tabId)
    }
  }, [layout, chatHandlerSets])

  // A pane's view of its active tab; with no tab, the home view (the server
  // traffic log). A chat or Files view works on its own tab's channel.
  const renderTab = (tab) => {
    switch (tab?.kind) {
      case 'chat': {
        const channelId = tab.ref
        const on = chatHandlersOf(tab)
        return (
          <ChatPanel
            feed={chatFeedOf(channelId)}
            clients={clients}
            selfId={client?.id}
            onSend={on.onSend}
            onEditMessage={on.onEditMessage}
            onDeleteMessage={on.onDeleteMessage}
            onSetFilePublic={on.onSetFilePublic}
            onDeleteFile={on.onDeleteFile}
            onCopyLink={on.onCopyLink}
            onReactMessage={on.onReactMessage}
            onLoadReactors={on.onLoadReactors}
            onTyping={on.onTyping}
            onError={showError}
            typingUsers={typingUsersIn(channelId)}
            disabled={channelId == null}
            canModerate={canModerateIn(channelId)}
            channelKey={channelId}
            window={windowOf(feedWindows, channelId)}
            channelInfo={chatChannelInfo(channelId)}
            onLoadOlder={on.onLoadOlder}
            onLoadNewer={on.onLoadNewer}
            onRetry={on.onRetry}
            onJumpToPresent={on.onJumpToPresent}
            landing={landings[channelId] ?? null}
            onLanded={on.onLanded}
            unreadMarker={unreadMarkers[channelId] ?? null}
            onJumpToUnread={on.onJumpToUnread}
            onDismissUnread={on.onDismissUnread}
            onUnreadSeen={on.onUnreadSeen}
            onAtBottom={on.onAtBottom}
            pokeTargetName={dmNameOf(channelId)}
            callAction={chatCallAction(tab)}
            activityCatalog={activityCatalog}
            channelRooms={roomsInChannel(rooms, channelId)}
            roomTabs={activityTabRefs}
            activityAccess={activityAccessIn(channelId)}
            onStartActivity={on.onStartActivity}
            onJoinRoom={on.onJoinRoom}
            onWatchTogether={on.onWatchTogether}
            pollAccess={pollAccessIn(channelId)}
            onPoll={on.onPoll}
          />
        )
      }
      case 'streams':
        return poppedOut ? (
          <div className="streams-popped-out">
            <IconExternalLink size={26} stroke={1.6} />
            <p>Video is open in a separate window</p>
            <button type="button" className="streams-popped-out-btn" onClick={focusPopout}>
              Focus window
            </button>
          </div>
        ) : (
          <VideoGrid
            streams={allVideoStreams}
            clients={clients}
            selectedTileId={selectedTileId}
            onSelect={setSelectedTileId}
            onPopout={handlePopout}
            watchedTileIds={watchedTileIds}
            onSetStreamWatched={handleSetStreamWatched}
            onStopSharing={shareControl.stop}
            shareControl={shareControl}
            onSetStreamAudio={setStreamAudioState}
            theatre={theatre}
            onToggleTheatre={toggleTheatre}
            voiceClients={clients
              .filter((c) => c.channel_id === selfChannelId)
              .sort((a, b) => (a.name || '').localeCompare(b.name || ''))}
            speaking={voice.speaking}
            selfId={client?.id}
            micMuted={micMuted}
            deafened={deafened}
            onToggleMic={toggleMic}
            onToggleDeafen={toggleDeafen}
          />
        )
      case 'client': {
        const shown = clients.find((c) => c.id === tab.ref)
        return (
          <ClientSummary
            client={shown}
            roles={roles}
            vanity={vanity}
            isSelf={shown?.id === client?.id}
            onSetAvatar={handleSetAvatar}
            onSetAbout={handleSetAbout}
            appVersion={identifiedVersion}
            selfId={client?.id}
            selfChannelId={selfChannelId}
            channels={visibleChannels}
            rooms={rooms}
            roomTabs={activityTabRefs}
            liveStreams={liveStreams}
            activityNameOf={activityNameOf}
            onJoinChannel={handleJoinChannel}
            onJoinDmCall={handleJoinDmCall}
            onJoinAndWatch={handleJoinAndWatch}
            onJoinRoom={handleJoinRoom}
            onOpenChannel={handlePreviewChannel}
          />
        )
      }
      case 'channel-details':
        // Mounted once the channel is known: it seeds its description at mount.
        return channelOf(tab.ref) ? (
          <ChannelSummary
            channel={channelOf(tab.ref)}
            memberCount={clients.filter((c) => c.channel_id === tab.ref).length}
            onSaveDescription={handleSetChannelDescription}
            onSetIcon={handleSetChannelIcon}
            roles={roles}
            clients={clients}
            canManagePermissions={canManageChannels}
            onSetOverwrite={handleSetChannelOverwrite}
            onDeleteOverwrite={handleDeleteChannelOverwrite}
            canEdit={canEditChannels}
            onRename={handleRenameChannel}
            onSetUserLimit={handleSetChannelUserLimit}
          />
        ) : null
      case 'server-summary':
        return <ServerSummary />
      case 'files': {
        const filesChannel = visibleChannels.find((c) => c.id === tab.ref)
        const source = filesSource(tab)
        return filesChannel ? (
          <FileBrowser
            key={filesChannel.id}
            clients={clients}
            selfId={client?.id}
            canModerate={canModerateIn(filesChannel.id)}
            revision={filesRevisions[filesChannel.id] ?? 0}
            onList={(opts) => handleListFiles(filesChannel.id, opts)}
            onSetPublic={(fileId, isPublic) =>
              handleSetFilePublic(filesChannel.id, fileId, isPublic)
            }
            onDelete={(fileId) => handleDeleteFile(filesChannel.id, fileId)}
            onCopyLink={handleCopyLink}
            onOpenImage={(image) => setFilesViewerImage({ ...image, source })}
            onPreviewFile={(file) => setFilesViewerFile({ ...file, source })}
            onDownload={handleDownloadFile}
          />
        ) : null
      }
      case 'bans':
        // Nothing renders without BAN_MEMBERS (the tab is pruned once the roles
        // say so).
        return canBanMembers ? <BanListMenu bans={resolvedBans} onUnban={handleUnbanUser} /> : null
      case 'server-admin':
        return canManageServer ? (
          <ServerAdminMenu
            isAdmin={isAdmin}
            canCreateInvites={canCreateInvites}
            host={connectedServer?.host}
            clients={clients}
            onError={showError}
            onSuccess={showSuccess}
          />
        ) : null
      case 'connection-info':
        return (
          <StreamDebugPanel
            clients={clients}
            selfId={client?.id}
            mediaState={
              voiceMediaRecovery.channelId === voice.channelId
                ? voiceMediaRecovery.state
                : undefined
            }
          />
        )
      case 'activity': {
        const controller = activitySessions.get(tab.ref)
        const room = controller?.state.room ?? findRoom(rooms, tab.ref)
        return (
          <ActivityView controller={controller} activityId={room?.activity_id} roster={clients} />
        )
      }
      default:
        return <ServerTraffic entries={traffic} clients={clients} />
    }
  }

  // The connected group's leave control: hangs up a DM call or leaves the voice
  // channel. Never titled "Leave Channel", the dock button the e2e harness
  // drives.
  const groupIsDm = channelOf(layout.connected?.channelId)?.type === 'dm'
  const LeaveIcon = groupIsDm ? IconPhoneOff : IconDoorExit
  const groupLeave = layout.connected
    ? {
        title: groupIsDm ? 'Leave call' : 'Leave voice channel',
        icon: <LeaveIcon size={16} stroke={2} />,
        onLeave: voice.leave
      }
    : null

  // What the strip shows for a tab.
  const describeTab = (tab, pane) => {
    const group = isGroupTab(layout, tab.id)
    const active = pane.activeTabId === tab.id
    const glyph = (Icon) => <Icon size={17} stroke={2} />
    let title = serverDisplayName
    let icon = glyph(tab.kind === 'server-summary' ? IconServer : IconUsersGroup)
    let call = null
    let closeIcon = null
    let closeTitle = null
    if (tab.kind === 'chat') {
      const ch = channelOf(tab.ref)
      title = channelName(ch)
      icon = channelIconOf(ch, glyph(IconMessage))
      if (ch?.type === 'dm') call = dmCallState(ch.id, selfChannelId, clients)
    } else if (tab.kind === 'streams') {
      title = 'Streams'
      icon = glyph(IconVideo)
    } else if (tab.kind === 'client') {
      const shown = clients.find((c) => c.id === tab.ref)
      title = shown?.name ?? 'User'
      icon = shown?.avatar ? <img src={shown.avatar} alt="" /> : glyph(IconUser)
    } else if (tab.kind === 'channel-details') {
      title = channelName(channelOf(tab.ref))
      icon = glyph(IconInfoCircle)
    } else if (tab.kind === 'files') {
      title = channelName(channelOf(tab.ref))
      icon = glyph(IconFiles)
    } else if (tab.kind === 'bans') {
      title = 'Bans'
      icon = glyph(IconBan)
    } else if (tab.kind === 'server-admin') {
      title = 'Server Settings'
      icon = glyph(IconSettings)
    } else if (tab.kind === 'connection-info') {
      title = 'Connection Info'
      icon = glyph(IconActivity)
    } else if (tab.kind === 'activity') {
      title = activityNameOf(roomOf(tab.ref))
      icon = glyph(speakerRooms.has(tab.ref) ? IconVolume : IconDeviceGamepad2)
      // Closing an activity's tab leaves its room, so the tab says so.
      closeIcon = <IconDoorExit size={16} stroke={2} />
      closeTitle = 'Leave activity'
    }
    return {
      id: tab.id,
      title,
      icon,
      active,
      preview: pane.previewTabId === tab.id,
      pinned: tab.pinned,
      unread: tab.kind === 'chat' && !active && unreadChannelIds.has(tab.ref),
      call,
      group,
      // Streams extends its channel's tab rather than standing on its own.
      narrow: tab.kind === 'streams',
      closable: !group && !isHomeTab(layout, tab.id),
      pinnable: !group && tab.kind !== 'activity',
      closeIcon,
      closeTitle
    }
  }

  // A tab's right-click menu. Group tabs are never pinned or closed on their
  // own; leaving is how they close.
  const tabMenuItems = (tabId) => {
    const tab = layout.tabs[tabId]
    if (!tab) return []
    const group = isGroupTab(layout, tabId)
    const home = isHomeTab(layout, tabId)
    const item = (key, label, Icon, onSelect, danger = false) => ({
      key,
      label,
      icon: <Icon size={16} />,
      onSelect,
      danger
    })
    const act = (type) => () => guardedDispatchTabs({ type, tabId })
    // A split is offered only where it can happen and the canvas has room.
    const canvas = canvasRef.current
    const splitOffers = (side) =>
      canSplit(layout, tabId) &&
      !!canvas &&
      splitFits(side, canvas.clientWidth, canvas.clientHeight)
    return [
      // The bar no longer has a title chip to click, so a channel's tab is
      // the way into its details.
      ...(['chat', 'streams', 'files'].includes(tab.kind)
        ? [
            item('details', 'Channel Details', IconInfoCircle, () =>
              handleShowChannelSummary(tab.ref)
            )
          ]
        : []),
      ...(group
        ? []
        : [
            // An activity tab stays pinned: as a preview it would go, leaving the room.
            ...(tab.kind === 'activity'
              ? []
              : [
                  tab.pinned
                    ? item('unpin', 'Unpin', IconPinnedOff, act('unpin'))
                    : item('pin', 'Pin', IconPin, act('pin'))
                ]),
            ...(home
              ? []
              : tab.kind === 'activity'
                ? [item('leave-activity', 'Leave activity', IconDoorExit, act('close'))]
                : [item('close', 'Close', IconX, act('close'))])
          ]),
      item('close-others', 'Close Others', IconSquareX, act('closeOthers')),
      item('close-right', 'Close to the Right', IconArrowBarToRight, act('closeToRight')),
      ...(canReopen(layout, closedTabExists())
        ? [item('reopen', 'Reopen Closed Tab', IconArrowBackUp, reopenClosedTab)]
        : []),
      ...(splitOffers('right')
        ? [
            item('split-right', 'Split Right', IconLayoutColumns, () =>
              dispatchTabs({ type: 'splitWith', tabId, side: 'right' })
            )
          ]
        : []),
      ...(splitOffers('bottom')
        ? [
            item('split-down', 'Split Down', IconLayoutRows, () =>
              dispatchTabs({ type: 'splitWith', tabId, side: 'bottom' })
            )
          ]
        : []),
      ...(tab.kind === 'streams'
        ? [item('popout', 'Pop Out', IconExternalLink, handlePopout)]
        : []),
      ...(tab.kind === 'activity' && canEndRoom(roomOf(tab.ref))
        ? [
            'divider',
            item('end-activity', 'End activity', IconPlayerStop, () => setEndingRoom(tab.ref), true)
          ]
        : []),
      ...(group && groupLeave
        ? ['divider', item('leave', groupLeave.title, LeaveIcon, groupLeave.onLeave, true)]
        : [])
    ]
  }

  // Each pane's strip, call bar and view, rendered here so a drag inside
  // PaneLayout never re-renders the views. A view is keyed by its tab's
  // content identity (tabKey), not the tab, so a change of content remounts it
  // and replays the switch animation: a preview of channel X and the group
  // Chat it folds into on joining are both `chat:X`, so the fade doesn't
  // redundantly replay, while a preview replaced in place, a channel switch,
  // or Chat ↔ Streams still changes the key. The traffic tab shares the home
  // view's key. The call bar gets the same key, to tell a view switch from a
  // call starting or ending.
  const paneViews = connected
    ? layout.panes.map((pane) => {
        const tab = pane.activeTabId != null ? layout.tabs[pane.activeTabId] : null
        const bodyKey = !tab || tab.kind === 'server-traffic' ? 'lobby' : tabKey(tab)
        return {
          id: pane.id,
          tabs: pane.tabIds.map((id) => describeTab(layout.tabs[id], pane)),
          banner: <DmCallBarSlot viewKey={bodyKey} call={callBarFor(tab)} />,
          error: dmCallErrorIn(tab),
          body: renderTab(tab),
          bodyKey
        }
      })
    : null

  // #endregion

  // #region ─── Client actions (context value) ────────────────────────
  // Handed to ClientActionsProvider so a client context menu can be opened from
  // anywhere (currently the sidebar roster and chat message authors). The
  // handlers keep one identity and run the latest render's code, so the value
  // changes only with the data it carries.
  const clientHandlers = useLatestHandlers({
    onOpenDm: handleOpenDm,
    onCall: handleCallUser,
    onPoke: handlePoke,
    onKick: handleKickUser,
    onKickFromChannel: handleKickFromChannel,
    onGag: handleGagUser,
    onBan: handleBanUser,
    onUnban: handleUnbanUser,
    onSetAvatar: handleSetAvatar,
    onSetNickname: handleSetNickname,
    onSetPresence: sendPresence,
    onShowClientSummary: handleShowClientSummary,
    onAssignRole: handleAssignRole,
    onRemoveRole: handleRemoveRole,
    onToggleVanity: handleToggleVanity,
    onOpenRolesGroups: () => setRolesGroupsOpen(true),
    onOpenStreamDebug: () => handleConnectionInfo({ show: true }),
    onWatchStream: handleWatchStream,
    onIssueResetCode: handleIssueResetCode
  })
  const clientActions = useMemo(
    () => ({
      // The live roster, so an open context menu re-reads its client each render
      // instead of showing the snapshot it was opened with.
      clients,
      onOpenDm: clientHandlers.onOpenDm,
      onCall: clientHandlers.onCall,
      onPoke: clientHandlers.onPoke,
      onKick: clientHandlers.onKick,
      onKickFromChannel: clientHandlers.onKickFromChannel,
      onGag: clientHandlers.onGag,
      onBan: clientHandlers.onBan,
      onUnban: clientHandlers.onUnban,
      onSetAvatar: clientHandlers.onSetAvatar,
      onSetNickname: clientHandlers.onSetNickname,
      presences,
      onSetPresence: clientHandlers.onSetPresence,
      onShowClientSummary: clientHandlers.onShowClientSummary,
      roles,
      onAssignRole: clientHandlers.onAssignRole,
      onRemoveRole: clientHandlers.onRemoveRole,
      vanity,
      onToggleVanity: clientHandlers.onToggleVanity,
      onOpenRolesGroups: clientHandlers.onOpenRolesGroups,
      onOpenStreamDebug: clientHandlers.onOpenStreamDebug,
      onWatchStream: clientHandlers.onWatchStream,
      canKickMembers,
      canBanMembers,
      canMuteMembers,
      canManageRoles,
      isAdmin,
      onIssueResetCode: clientHandlers.onIssueResetCode
    }),
    [
      clients,
      presences,
      roles,
      vanity,
      canKickMembers,
      canBanMembers,
      canMuteMembers,
      canManageRoles,
      isAdmin,
      clientHandlers
    ]
  )

  // #endregion

  // #region ─── Render ────────────────────────────────────────────────
  return (
    <ClientActionsProvider value={clientActions}>
      <VoiceSessionProvider value={voice}>
        <div className="app-shell">
          <Toast toast={toast} onDismiss={dismissToast} />
          <UpdatePrompt />
          {rolesGroupsOpen && (
            <RolesGroupsMenu
              roles={roles}
              vanity={vanity}
              onCreateVanity={handleCreateVanityGroup}
              onClose={() => setRolesGroupsOpen(false)}
            />
          )}
          {resetCode && (
            <div className="rg-overlay" onClick={() => setResetCode(null)}>
              <motion.div
                className="rg-modal"
                onClick={(e) => e.stopPropagation()}
                {...overlayPop(overlayAnim)}
              >
                <div className="rg-header">
                  <span className="rg-title">Password reset code</span>
                  <button
                    type="button"
                    className="rg-close"
                    onClick={() => setResetCode(null)}
                    aria-label="Close"
                  >
                    <IconX size={16} />
                  </button>
                </div>
                <div className="rg-body">
                  <div className="reset-code-value">{resetCode.code}</div>
                  <p className="reset-code-note">
                    Give this code to {resetCode.name}. It works once, until{' '}
                    {new Date(resetCode.expiresAt).toLocaleTimeString([], {
                      hour: 'numeric',
                      minute: '2-digit'
                    })}
                    , and is not shown again.
                  </p>
                  <div className="reset-code-actions">
                    <button type="button" className="rg-icon-btn" onClick={copyResetCode}>
                      Copy
                    </button>
                  </div>
                </div>
              </motion.div>
            </div>
          )}
          <AnimatePresence>
            {filesViewerImage && (
              <ImageViewer
                src={filesViewerImage.url}
                name={filesViewerImage.name}
                onClose={() => setFilesViewerImage(null)}
              />
            )}
          </AnimatePresence>
          <AnimatePresence>
            {filesViewerFile && (
              <FileViewer
                key={filesViewerFile.url}
                src={filesViewerFile.url}
                name={filesViewerFile.name}
                size={filesViewerFile.size}
                kind={previewKind(filesViewerFile.name, filesViewerFile.contentType)}
                onClose={() => setFilesViewerFile(null)}
                onDownload={() => handleDownloadFile(filesViewerFile)}
              />
            )}
          </AnimatePresence>
          {voice.sourcePickerOpen && (
            <ScreenSourcePicker
              initialTab={voice.sourcePickerOpen}
              onSelect={voice.startShareWithSource}
              onCancel={voice.closeSourcePicker}
            />
          )}
          <AnimatePresence>
            {voiceSwitch && (
              <ConfirmDialog
                title={voiceSwitch.title}
                confirmLabel={voiceSwitch.confirmLabel}
                onCancel={cancelPendingMove}
                onConfirm={confirmPendingMove}
              >
                <p>{voiceSwitch.body}</p>
              </ConfirmDialog>
            )}
          </AnimatePresence>
          {ringOverlayOpen && (
            <IncomingCallOverlay
              calls={incomingCalls}
              onAnswer={handleAnswerCall}
              onDecline={handleDeclineCall}
              onClose={() => setRingsHidden(true)}
            />
          )}
          <TitleBar
            title={titleText}
            notifications={notifications}
            onClearNotifications={() => setNotifications([])}
            onOpenNotification={handleOpenNotification}
            silentNotifications={dnd}
            dmNotifications={dmNotifications}
            onOpenDmNotification={handleOpenDmNotification}
            onClearDmNotifications={() => setDmNotifications([])}
          />
          <div className="layout">
            <SideBar
              channels={visibleChannels}
              clients={clients}
              self={client}
              micMuted={micMuted}
              deafened={deafened}
              onToggleMic={toggleMic}
              onToggleDeafen={toggleDeafen}
              voiceMediaState={voiceMediaRecovery}
              onToggleConnectionInfo={handleConnectionInfo}
              onViewServerTraffic={handleViewServerTraffic}
              onViewServerSummary={handleViewServerSummary}
              onOpenBanList={handleOpenBanList}
              canManageServer={canManageServer}
              onOpenServerAdmin={handleOpenServerAdmin}
              joinRequest={joinRequest}
              onJoinConsumed={handleJoinConsumed}
              onOpenSettings={openSettings}
              servers={servers}
              connectedServer={connectedServer}
              serverName={serverName}
              onConnect={handleConnect}
              onRecovered={handleRecovered}
              onDisconnect={handleDisconnect}
              onAddServer={handleAddServer}
              onEditServer={handleEditServer}
              onRemoveServer={handleRemoveServer}
              onNotify={showSuccess}
              onCreateChannel={handleCreateChannel}
              onDeleteChannel={handleDeleteChannel}
              canEditChannels={canEditChannels}
              onReorderChannel={handleReorderChannel}
              onJoinChannel={handleJoinChannel}
              onMoveClient={handleMoveClientToChannel}
              onPreviewChannel={handlePreviewChannel}
              onShowChannelSummary={handleShowChannelSummary}
              onOpenFiles={handleOpenFiles}
              onOpenDm={handleOpenDm}
              onPoke={handlePoke}
              onKick={handleKickUser}
              onKickFromChannel={handleKickFromChannel}
              onGag={handleGagUser}
              onBan={handleBanUser}
              onUnban={handleUnbanUser}
              onSetAvatar={handleSetAvatar}
              onShowClientSummary={handleShowClientSummary}
              roles={roles}
              onAssignRole={handleAssignRole}
              onRemoveRole={handleRemoveRole}
              vanity={vanity}
              onToggleVanity={handleToggleVanity}
              onOpenRolesGroups={() => setRolesGroupsOpen(true)}
              bannedUsers={bannedUsers}
              canKickMembers={canKickMembers}
              canBanMembers={canBanMembers}
              canMuteMembers={canMuteMembers}
              previewingChannelIds={previewingChannelIds}
              unreadChannelIds={unreadChannelIds}
            />

            <main className="chat-area" ref={canvasRef}>
              {connected ? (
                <PaneLayout
                  layout={layout}
                  panes={paneViews}
                  menuItems={tabMenuItems}
                  dispatch={guardedDispatchTabs}
                />
              ) : (
                <>
                  {/* The empty header bar, so the canvas looks the same as it
                      will once connected. */}
                  <div className="pane-bar" />
                  <div className="chat-switch-region" key="disconnected">
                    <IdleAnimation connecting={connecting} hasBookmarks={servers.length > 0} />
                  </div>
                </>
              )}
            </main>
            <AnimatePresence>
              {showSettings && (
                <motion.div
                  className="settings-overlay"
                  onClick={closeSettings}
                  {...scrimFade(overlayAnim)}
                >
                  <motion.div
                    className="settings-modal"
                    onClick={(e) => e.stopPropagation()}
                    {...overlayPop(overlayAnim)}
                  >
                    <button
                      className="settings-close-btn"
                      onClick={closeSettings}
                      aria-label="Close settings"
                    >
                      <IconX size={18} />
                    </button>
                    <Settings
                      account={{
                        connected,
                        username: connectedServer?.username,
                        onChangePassword: handlePasswordChanged
                      }}
                    />
                  </motion.div>
                </motion.div>
              )}
            </AnimatePresence>
          </div>
          {/* The bodies of activities that play on while their tab is not shown. */}
          <ActivityHostLayer roster={clients} layout={layout} onSpeakers={setSpeakerRooms} />
          {connected && eventsStatus === 'reconnecting' && (
            <ConnectionOverlay onAbort={handleDisconnect} />
          )}
          {pendingTabClose && (
            <ActivityLeaveDialog onCancel={cancelTabClose} onLeave={confirmTabClose} />
          )}
          {endingRoom != null && (
            <ActivityEndDialog
              name={activityNameOf(roomOf(endingRoom))}
              onCancel={cancelEndActivity}
              onEnd={() => {
                setEndingRoom(null)
                handleEndActivity(endingRoom)
              }}
            />
          )}
        </div>
      </VoiceSessionProvider>
    </ClientActionsProvider>
  )
  // #endregion
}

export default Main
