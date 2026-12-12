import {
  useState,
  useRef,
  useEffect,
  useLayoutEffect,
  useMemo,
  memo,
  useId,
  useSyncExternalStore
} from 'react'
import {
  IconMoodSmile,
  IconX,
  IconFileText,
  IconPlayerPlayFilled,
  IconPencil,
  IconTrash,
  IconCopy,
  IconPhoto,
  IconArrowDown,
  IconArrowUp,
  IconMoodPlus,
  IconUsers,
  IconArrowBackUp,
  IconSearch,
  IconChevronUp,
  IconChevronDown,
  IconDownload,
  IconEye,
  IconLink,
  IconWorld,
  IconLock,
  IconPhoneCall,
  IconPhoneEnd,
  IconPhoneOff,
  IconHandFinger,
  IconClockStop
} from '@tabler/icons-react'
import { motion, AnimatePresence } from 'motion/react'
import ImageViewer from './ImageViewer'
import FileViewer from './FileViewer'
import EmojiPicker from './EmojiPicker'
import ComposerPlusMenu from './ComposerPlusMenu'
import ComposerEditor from './ComposerEditor'
import ComposerAttachments from './ComposerAttachments'
import AttachmentEditModal from './AttachmentEditModal'
import { sameWire } from '../lib/composer/wire'
import { renderMarkdown } from '../lib/markdown'
import { callMessageLabel, isCallMessage } from '../lib/callMessages'
import { activityMessageLabel, clientLookup, isActivityMessage } from '../lib/activities/cards'
import { findRoom } from '../lib/activities/rooms'
import ActivityCard from './ActivityCard'
import { WATCH_TOGETHER } from '../lib/activities/watchTogether'
import { isUnknownMessage, UNKNOWN_MESSAGE_TEXT } from '../lib/messageKinds'
import PollCard from './PollCard'
import PollCreateModal from './PollCreateModal'
import ComposerPoll from './ComposerPoll'
import { canManagePoll, isPollClosed, isPollMessage } from '../lib/polls/model'
import { draftToWire, durationChoices, pollLimits } from '../lib/polls/draft'
import {
  clearPendingPoll,
  forgetPendingPoll,
  getPendingPoll,
  isPendingPollSending,
  setPendingPoll,
  setPendingPollSending,
  subscribePendingPolls
} from '../lib/polls/pending'
import { CLOSE_POLL_PROMPT, pollLabel, removeOptionPrompt } from '../lib/polls/text'
import { durationWords } from '../lib/polls/time'
import { serverNow } from '../lib/serverClock'
import { fitAttachments, formatBytes, getServerLimits, previewKind } from '../lib/attachments'
import { messageCharLimit, messageTooLong } from '../lib/messageLength'
import TextAttachmentPreview from './TextAttachmentPreview'
import AudioAttachment from './AudioAttachment'
import { isPlayableAudio } from '../lib/audioPlayback'
import { galleryItems, sameItems } from '../lib/gallery'
import ChatFeedEdge, { ChatFeedFirstLoad } from './ChatFeedEdge'
import {
  anchoredTop,
  edgeToLoad,
  landingTop,
  pickAnchor,
  UNREAD_LANDING_AT
} from '../lib/chatScroll'
import { compareIds, DEFAULT_WINDOW, firstUnreadId, unreadStartsAbove } from '../lib/messageWindow'
import { clearDraft, getDraft, setDraftReply, setDraftText } from '../lib/drafts'
import { useLatestHandlers } from '../lib/useLatestHandlers'
import { formatHourMinute, formatLongDate } from '../lib/timeFormat'
import { useClientMenu } from './ClientContextMenu'
import { useClientActions } from '../context/ClientActionsContext'
import { useAnimationCategory, useSettings } from '../context/SettingsContext'
import { useAnimatedPresence } from '../lib/animation'
import { menuPop, overlayPop, scrimFade, spring } from '../lib/motionPresets'
import { fitMenuAxis, useMenuPosition } from '../lib/menuPosition'
import './ChatPanel.css'

// Distance from the bottom, in px, under which the view counts as "at the
// newest message" and keeps following it. The jump-to-bottom pill uses a looser
// threshold so it doesn't flash on and off around the boundary.
const FOLLOW_SLACK_PX = 80
const PILL_SLACK_PX = 160

// More new rows than this in one update is a page of history, not live chat:
// they appear without the per-row slide.
const MAX_SLIDING_ROWS = 3

// The list's message rows, in display order, and one row's place on screen.
// A row's top is its message's, below any day or unread divider it carries:
// those lines come and go above the message, and what is being read is the
// message.
const messageRows = (list) => list.querySelectorAll(':scope > [data-mid]')
const measureRow = (row) => ({
  id: row.dataset.mid,
  top: (row.lastElementChild ?? row).getBoundingClientRect().top,
  bottom: row.getBoundingClientRect().bottom
})

// Whether the rendered rows (from useAnimatedPresence, a commit behind) still
// trail the feed.
const rowsTrail = (presence, feed) =>
  presence.length !== feed.length ||
  presence[0]?.item !== feed[0] ||
  presence.at(-1)?.item !== feed.at(-1)

// The message list's scroll handling. `s` is the panel's scroll state, kept
// across renders:
//  - follow: whether the view follows the newest message. A chat opens
//    following it and stops only when the user scrolls up themselves — it is
//    deliberately NOT re-derived from the scroll position at arbitrary moments,
//    because that position is meaningless while content is still loading in.
//    Only a window that reaches the present can be followed.
//  - anchor: while not following, the row being read and where it sat
//    ({ id, offset } from pickAnchor, plus the scrollTop it was taken at).
//    Whatever loads, resizes or disappears around it, it is put back there.
//  - writtenTop: where our own last write left the scroll, so the scroll event
//    it fires can be told apart from the user moving the list (handleScroll).
//  - window, onLoadOlder, rowsBehind: the latest props, and whether the
//    rendered rows still trail the feed, for the resize observer.
function scrollListTo(el, s, top) {
  el.scrollTop = top
  s.writtenTop = el.scrollTop
}

// Jump to the newest message and record where that landed.
const pinBottom = (el, s) => {
  s.anchor = null
  scrollListTo(el, s, el.scrollHeight)
}

function captureAnchor(el, s) {
  const anchor = pickAnchor(messageRows(el), el.getBoundingClientRect().top, measureRow, {
    // The start counts once its rows are on screen: until then a page is landing.
    atStart: s.window.atStart && !s.rowsBehind
  })
  s.anchor = anchor && { ...anchor, takenAt: el.scrollTop }
}

// Put the anchor row back where it sat. With no anchor, or its row gone, the
// position stays and the row now at the top becomes the anchor. Under a pixel
// off is left alone: at fractional display scaling layout values never match
// exactly, and a write would cut a smooth scroll short.
function restoreAnchor(el, s) {
  const { anchor } = s
  const row = anchor && el.querySelector(`:scope > [data-mid="${CSS.escape(String(anchor.id))}"]`)
  if (row) {
    const scrolled = Math.abs(el.scrollTop - anchor.takenAt) >= 1
    const top = anchoredTop({
      scrollTop: el.scrollTop,
      rowTop: measureRow(row).top,
      viewTop: el.getBoundingClientRect().top,
      offset: anchor.offset,
      takenAt: anchor.takenAt,
      maxScrollTop: el.scrollHeight - el.clientHeight
    })
    if (Math.abs(top - el.scrollTop) >= 1) scrollListTo(el, s, top)
    if (!scrolled) {
      s.anchor = {
        id: anchor.id,
        offset: measureRow(row).top - el.getBoundingClientRect().top,
        takenAt: el.scrollTop
      }
      return
    }
  }
  captureAnchor(el, s)
}

// Following the newest message pins the bottom; anything else holds the
// anchor row still. A return to the present (`returning`) follows once the
// present's rows are on screen. Returns true when pinned to the bottom.
function holdPosition(el, s) {
  if (s.returning && s.window.atLatest && !s.rowsBehind) {
    s.returning = false
    s.returningStarted = false
    s.follow = true
  }
  if (s.follow && s.window.atLatest) {
    pinBottom(el, s)
    return true
  }
  restoreAnchor(el, s)
  return false
}

// Ask for the next page when the view is near an end the window does not hold
// yet. Main ignores a repeat while one is on its way. Not while the rows on
// screen trail the feed: the window's flags already describe the new rows, and
// measuring the old ones would ask again for the page that just arrived.
function loadEdge(el, s) {
  if (s.rowsBehind) return
  const hasRows = el.querySelector(':scope > [data-mid]') != null
  const edge = edgeToLoad(el, s.window, hasRows)
  if (edge === 'older') s.onLoadOlder?.()
  if (edge === 'newer') s.onLoadNewer?.()
}

// Put a jump's target in place and hold it there: for an unread jump the
// divider 30 % down the view (with no divider, the first message past the
// cursor), else the message in the middle. False while it is not on screen.
function land(el, s, { messageId, mode, replaced = true }, animate) {
  const rows = [...messageRows(el)]
  const target =
    mode === 'unread'
      ? (unreadDividerIn(el) ??
        rows.find((row) => compareIds(row.dataset.mid, messageId) > 0) ??
        rows.at(-1))
      : rows.find((row) => row.dataset.mid === String(messageId))
  if (!target) return false
  const box = mode === 'unread' ? target : (target.lastElementChild ?? target)
  const rect = box.getBoundingClientRect()
  const at = mode === 'unread' ? UNREAD_LANDING_AT : 0.5
  const top = landingTop({
    scrollTop: el.scrollTop,
    targetTop: mode === 'unread' ? rect.top : rect.top + rect.height / 2,
    viewTop: el.getBoundingClientRect().top,
    viewHeight: el.clientHeight,
    maxScrollTop: el.scrollHeight - el.clientHeight,
    at
  })
  s.follow = false
  s.returning = false
  s.returningStarted = false
  if (!replaced && animate && Math.abs(top - el.scrollTop) >= 1) {
    if (mode === 'unread') {
      el.addEventListener('scrollend', () => drawUnreadDivider(el), { once: true })
    }
    el.scrollTo({ top, behavior: 'smooth' })
  } else {
    scrollListTo(el, s, top)
    if (mode === 'unread' && animate) drawUnreadDivider(el)
  }
  const anchorRow = target.closest('[data-mid]') ?? target
  const { id, top: anchorTop } = measureRow(anchorRow)
  s.anchor = { id, offset: anchorTop - el.getBoundingClientRect().top, takenAt: el.scrollTop }
  return true
}

const unreadDividerIn = (list) => list.querySelector(':scope > [data-mid] > .chat-unread-divider')

// Where the first unread message is against the scrollport: 'above' it (its
// divider is above the top edge, or it is not loaded and comes before every
// row held), 'reached' (the divider is inside the scrollport) or null (no
// divider, or still below the scrollport).
function unreadPlace(list, startsAbove) {
  if (startsAbove) return 'above'
  const divider = unreadDividerIn(list)
  if (!divider) return null
  const top = divider.getBoundingClientRect().top
  const view = list.getBoundingClientRect()
  if (top < view.top) return 'above'
  return top < view.bottom ? 'reached' : null
}

// The unread divider's line draws in from its "New" tag, once, when a jump
// lands on it.
function drawUnreadDivider(list) {
  const line = unreadDividerIn(list)?.querySelector('.chat-unread-divider-line')
  line?.animate([{ transform: 'scaleX(0.4)' }, { transform: 'scaleX(1)' }], {
    duration: 240,
    easing: 'cubic-bezier(0.2, 0.9, 0.3, 1)'
  })
}

// The divider arriving in a chat already on screen: its line draws out from
// the "New" tag as the tag settles in. Transform and opacity only, so the rows
// around it hold still.
function revealUnreadDivider(list) {
  const divider = unreadDividerIn(list)
  const timing = { duration: 350, easing: 'cubic-bezier(0.2, 0.9, 0.3, 1)' }
  divider
    ?.querySelector('.chat-unread-divider-line')
    ?.animate([{ transform: 'scaleX(0)' }, { transform: 'scaleX(1)' }], timing)
  divider?.querySelector('.chat-unread-divider-tag')?.animate(
    [
      { opacity: 0, transform: 'scale(0.85)' },
      { opacity: 1, transform: 'scale(1)' }
    ],
    timing
  )
}

// The jump pill rises into place, fades out quickly, and gives when pressed.
const pillMotion = (enabled, busy = false) =>
  enabled
    ? {
        initial: { opacity: 0, y: 8 },
        animate: { opacity: 1, y: 0, transition: spring },
        exit: { opacity: 0, transition: { duration: 0.1, ease: 'easeIn' } },
        ...(busy ? {} : { whileTap: { scale: 0.97 } })
      }
    : { initial: false }

// The unread bar drops in from above and fades out quickly.
const unreadBarMotion = (enabled) =>
  enabled
    ? {
        initial: { opacity: 0, y: -8 },
        animate: { opacity: 1, y: 0, transition: spring },
        exit: { opacity: 0, transition: { duration: 0.1, ease: 'easeIn' } }
      }
    : { initial: false }

// Consecutive messages from the same author within this window are grouped under
// one header (avatar + name + time), like Discord.
const GROUP_WINDOW_MS = 7 * 60 * 1000

// Quick reactions shown in the hover bar on every message.
const QUICK_REACTIONS = ['👍', '👎', '😂', '❤️', '🍅']

// Names listed in a reaction's hover tooltip before the rest become "+N others".
const MAX_REACTION_NAMES = 8
const reactionNameList = new Intl.ListFormat('en', { type: 'conjunction' })

// The channel's newest page has come in: a window exists, reaches the present
// and is not still loading or failing it. A window held from an earlier visit
// that stops short of the present is about to be replaced by that page.
const firstPageLoaded = (win) =>
  win !== DEFAULT_WINDOW && win.atLatest && win.loading !== 'latest' && win.error !== 'latest'

// The rows on screen are the window's own: no newest page or jump is on its
// way to replace them, and the newest page did not fail.
const windowSettled = (win) =>
  win !== DEFAULT_WINDOW &&
  win.loading !== 'latest' &&
  win.loading !== 'jump' &&
  win.error !== 'latest'

const feedMessage = (feed, id) => feed.find((e) => e.type === 'message' && e.id === id) ?? null

// Audio this Chromium will not even try to decode keeps the plain file card.
const audioProbe = document.createElement('audio')
const canPlayAudio = (contentType) =>
  isPlayableAudio(contentType, (type) => audioProbe.canPlayType(type))

function attachmentKind(file) {
  if (file.type.startsWith('image/')) return 'image'
  if (file.type.startsWith('video/')) return 'video'
  return 'file'
}

function formatTime(ts) {
  if (!ts) return ''
  return formatHourMinute(ts)
}

// "Today" / "Yesterday" / "June 24, 2026" label for a day divider.
function formatDateLabel(ts) {
  const d = new Date(ts)
  const today = new Date()
  const yesterday = new Date(today)
  yesterday.setDate(today.getDate() - 1)
  if (d.toDateString() === today.toDateString()) return 'Today'
  if (d.toDateString() === yesterday.toDateString()) return 'Yesterday'
  return formatLongDate(d)
}

// Splits text into grapheme clusters so a ZWJ sequence, flag, or skin-tone
// variant counts as one visual emoji rather than its component code points.
// Created once — Segmenter construction isn't cheap.
const graphemeSegmenter =
  typeof Intl !== 'undefined' && Intl.Segmenter
    ? new Intl.Segmenter(undefined, { granularity: 'grapheme' })
    : null

// A grapheme renders as emoji if it carries a pictographic char, a regional-
// indicator (a flag's halves), or an emoji-presentation selector (U+FE0F, which
// promotes keycaps and other text-default glyphs). Plain letters/digits don't
// match, so "1" or "hi" alone stay normal-sized.
const EMOJI_RE = /\p{Extended_Pictographic}|\p{Regional_Indicator}|\uFE0F/u

function emojiOnlySizeClass(text) {
  const trimmed = (text || '').trim()
  if (!trimmed || !graphemeSegmenter) return null
  let count = 0
  for (const { segment } of graphemeSegmenter.segment(trimmed)) {
    if (/^\s+$/.test(segment)) continue // whitespace between emoji is allowed
    if (!EMOJI_RE.test(segment)) return null // any other glyph → normal size
    count++
  }
  if (count === 1) return 'emoji-jumbo'
  if (count <= 3) return 'emoji-medium'
  return null // 0 (unreachable) or 4+ → normal size
}

// A message body as markdown. Memoized so the parse only re-runs when the text
// changes, not on every feed re-render. Emoji-only messages get a jumbo/medium
// size class.
const MessageText = memo(
  // eslint-disable-next-line react/prop-types -- The renderer does not use runtime PropTypes.
  function MessageText({ text, resolveMention, onImageClick }) {
    const sizeClass = emojiOnlySizeClass(text)
    return (
      <div className={`chat-message-text${sizeClass ? ` ${sizeClass}` : ''}`}>
        {renderMarkdown(text, resolveMention, onImageClick)}
      </div>
    )
  },
  // resolveMention follows the roster, which changes on every mute, join or
  // leave; only a `<@id>` token reads it, so a text without one keeps its parse.
  (prev, next) =>
    prev.text === next.text &&
    prev.onImageClick === next.onImageClick &&
    (prev.resolveMention === next.resolveMention || !next.text?.includes('<@'))
)

// The @mention popup's rows, from a ComposerEditor's mention state. `onPick`
// and `onHover` take the row's index.
function MentionList({ matches, index, onPick, onHover }) {
  return matches.map((c, i) => (
    <button
      key={c.id}
      type="button"
      className={`chat-mention-item${i === index ? ' active' : ''}`}
      // mousedown, and no focus change, so this fires before the editor's
      // blur closes the popup
      onMouseDown={(e) => {
        e.preventDefault()
        onPick(i)
      }}
      onMouseEnter={() => onHover(i)}
    >
      <span className="chat-avatar chat-mention-avatar" aria-hidden="true">
        {c.everyone ? (
          <IconUsers size={13} />
        ) : c.avatar ? (
          <img className="chat-avatar-img" src={c.avatar} alt="" />
        ) : (
          (c.name || '?').charAt(0).toUpperCase()
        )}
      </span>
      {c.everyone ? '@everyone' : c.name}
      {c.everyone && (
        <span className="chat-mention-hint">Notify everyone with visibility to this channel</span>
      )}
    </button>
  ))
}

// Inline editor swapped in for a message's text while it's being edited: the
// message's wire text, as sent. Enter saves, Shift+Enter newlines, Escape
// cancels.
// eslint-disable-next-line react/prop-types -- The renderer does not use runtime PropTypes.
function MessageEditor({ initialWire, clients, onSave, onCancel }) {
  const editorRef = useRef(null)
  const wrapRef = useRef(null)
  const [blank, setBlank] = useState(() => !initialWire.trim())
  const [mention, setMention] = useState(null)
  const overlayAnim = useAnimationCategory('overlays')
  // The list would clip a popup positioned inside it, so this one is fixed to
  // the window: below the editor, or ending just above it when there's no room.
  const popRef = useRef(null)
  const anchor = mention?.anchorRect
  const popPos = useMemo(
    () => anchor && { x: anchor.left, y: anchor.bottom + 6, flipY: anchor.top - 6 },
    [anchor]
  )
  const popStyle = useMenuPosition(popRef, popPos)

  // Caret at the end (the editor starts there), then reveal the whole editor,
  // hint line included; focusing does not scroll.
  useLayoutEffect(() => {
    editorRef.current.focus()
    wrapRef.current.scrollIntoView({ block: 'nearest' })
  }, [])

  const submit = () => {
    const editor = editorRef.current
    if (editor.isBlank()) return
    const wire = editor.getWire()
    // No change → just close, so we don't issue a needless edit (which would
    // stamp an edited_timestamp for nothing).
    if (sameWire(wire, initialWire)) onCancel()
    else onSave(wire.trim())
  }

  return (
    <div className="chat-message-edit" ref={wrapRef}>
      <ComposerEditor
        ref={editorRef}
        initialWire={initialWire}
        roster={clients}
        onChange={(wire) => setBlank(!wire.trim())}
        onEnter={() => {
          submit()
          return true
        }}
        onEscape={() => {
          onCancel()
          return true
        }}
        onMentionState={setMention}
      />
      <div className="chat-message-edit-hint">
        escape to{' '}
        <button type="button" onClick={onCancel}>
          cancel
        </button>
        {' • '}enter to{' '}
        <button type="button" onClick={submit} disabled={blank}>
          save
        </button>
      </div>
      <AnimatePresence>
        {mention && (
          <motion.div
            ref={popRef}
            className="chat-mention-pop in-editor"
            style={popStyle}
            {...menuPop(overlayAnim)}
          >
            <MentionList
              matches={mention.matches}
              index={mention.index}
              onPick={mention.pick}
              onHover={mention.setIndex}
            />
          </motion.div>
        )}
      </AnimatePresence>
    </div>
  )
}

// Extract a YouTube video id from a watch / youtu.be / embed / shorts URL.
function youtubeId(url) {
  if (!url) return null
  try {
    const u = new URL(url)
    const host = u.hostname.replace(/^www\./, '')
    if (host === 'youtu.be') return u.pathname.slice(1) || null
    if (host.endsWith('youtube.com')) {
      if (u.pathname === '/watch') return u.searchParams.get('v')
      const parts = u.pathname.split('/')
      if (parts[1] === 'embed' || parts[1] === 'shorts') return parts[2] || null
    }
  } catch {
    /* not a URL */
  }
  return null
}

// Only treat a video embed as a <video> when it's a real media file; provider
// "video" URLs (e.g. YouTube) are iframe players, not files.
const isDirectVideo = (url) => /\.(mp4|webm|mov|m4v)(\?|$)/i.test(url || '')

// The viewer's set from the feed, each image with its author's name for the
// caption (the message's own name when they have left).
function viewerSet(feed, clients) {
  const byId = new Map(feed.map((e) => [e.id, e]))
  const names = new Map((clients || []).map((c) => [c.id, c.name]))
  return galleryItems(feed, { embedOpens: embedOpensImage }).map((it) => ({
    ...it,
    author: names.get(it.authorId) || byId.get(it.messageId)?.author || null
  }))
}

// An embed whose picture opens the image viewer (MessageEmbed's image branch).
const embedOpensImage = (embed) =>
  !youtubeId(embed.url) && !(embed.video?.url && isDirectVideo(embed.video.url))

// How long a Watch together button reads Added.
const WATCH_ADDED_MS = 2000

// A single embed card: link preview, image/video, or — for YouTube — a click-to-
// play facade that swaps in the (cookieless) iframe player only when clicked.
// `onWatchTogether(videoId, title)`, when given, adds a Watch together button to a
// YouTube embed; it resolves 'added' when the video went to a room this client was already in.
function MessageEmbed({ embed, onImageClick, onWatchTogether }) {
  const [playing, setPlaying] = useState(false)
  const [watch, setWatch] = useState('idle')
  const watchTimer = useRef(null)
  useEffect(() => () => clearTimeout(watchTimer.current), [])
  const ytId = youtubeId(embed.url)
  const watchTogether = async () => {
    setWatch('busy')
    const result = await onWatchTogether(ytId, embed.title || '')
    if (result !== 'added') return setWatch('idle')
    setWatch('added')
    clearTimeout(watchTimer.current)
    watchTimer.current = setTimeout(() => setWatch('idle'), WATCH_ADDED_MS)
  }
  const media = embed.image || embed.thumbnail
  const poster = media?.url || (ytId ? `https://i.ytimg.com/vi/${ytId}/hqdefault.jpg` : null)

  return (
    <div className="chat-embed">
      {embed.title &&
        (embed.url ? (
          <a
            href={embed.url}
            target="_blank"
            rel="noreferrer noopener"
            className="chat-embed-title"
          >
            {embed.title}
          </a>
        ) : (
          <div className="chat-embed-title">{embed.title}</div>
        ))}
      {embed.description && <div className="chat-embed-description">{embed.description}</div>}

      {ytId ? (
        playing ? (
          <div className="chat-embed-player">
            <iframe
              src={`https://www.youtube-nocookie.com/embed/${ytId}?autoplay=1`}
              title={embed.title || 'YouTube video'}
              allow="autoplay; encrypted-media; picture-in-picture; fullscreen"
              allowFullScreen
            />
          </div>
        ) : (
          <button
            type="button"
            className="chat-embed-play"
            onClick={() => setPlaying(true)}
            aria-label="Play"
          >
            {poster && <img src={poster} alt={embed.title || ''} className="chat-embed-media" />}
            <span className="chat-embed-play-icon" aria-hidden="true">
              <span className="chat-embed-play-badge">
                <IconPlayerPlayFilled size={22} />
              </span>
            </span>
          </button>
        )
      ) : embed.video?.url && isDirectVideo(embed.video.url) ? (
        <video className="chat-embed-media" src={embed.video.url} controls />
      ) : media?.url ? (
        <img
          className="chat-embed-media chat-embed-image"
          src={media.url}
          alt={embed.title || ''}
          onClick={() => onImageClick({ url: media.url, name: embed.title || 'image' })}
        />
      ) : null}
      {ytId && onWatchTogether && (
        <button
          type="button"
          className="chat-embed-watch"
          data-state={watch}
          disabled={watch !== 'idle'}
          onClick={watchTogether}
        >
          {watch === 'added' ? 'Added' : 'Watch together'}
        </button>
      )}
    </div>
  )
}

// A non-image, non-video attachment: name and size, plus Preview for text
// formats the file viewer can show and Download for everything.
function FileAttachment({ attachment, onPreview, onDownload }) {
  const [downloading, setDownloading] = useState(false)
  const canPreview = previewKind(attachment.name, attachment.contentType) != null

  const download = async () => {
    setDownloading(true)
    try {
      await onDownload(attachment)
    } finally {
      setDownloading(false)
    }
  }

  return (
    // eslint-disable-next-line react/prop-types -- The renderer does not use runtime PropTypes.
    <div className="chat-attachment-file" data-tooltip={attachment.description || undefined}>
      <IconFileText size={24} className="chat-attachment-file-icon" />
      <div className="chat-attachment-file-info">
        {canPreview ? (
          <button
            type="button"
            className="chat-attachment-file-name chat-attachment-file-link"
            data-tooltip={`Preview ${attachment.name}`}
            aria-label={`Preview ${attachment.name}`}
            onClick={() => onPreview(attachment)}
          >
            {attachment.name}
          </button>
        ) : (
          <span className="chat-attachment-file-name" data-tooltip={attachment.name}>
            {attachment.name}
          </span>
        )}
        {attachment.size != null && (
          <span className="chat-attachment-file-size">{formatBytes(attachment.size)}</span>
        )}
      </div>
      {canPreview && (
        <button
          type="button"
          className="chat-attachment-file-action"
          aria-label="Preview"
          onClick={() => onPreview(attachment)}
        >
          <IconEye size={18} />
        </button>
      )}
      <button
        type="button"
        className="chat-attachment-file-action"
        aria-label="Download"
        onClick={download}
        disabled={downloading}
      >
        <IconDownload size={18} />
      </button>
    </div>
  )
}

// Copy an image to the clipboard. The clipboard only accepts PNG, so anything
// else is re-encoded through a canvas first.
async function copyImageToClipboard(url) {
  try {
    const blob = await fetch(url).then((r) => r.blob())
    let png = blob
    if (blob.type !== 'image/png') {
      const bitmap = await createImageBitmap(blob)
      const canvas = new OffscreenCanvas(bitmap.width, bitmap.height)
      canvas.getContext('2d').drawImage(bitmap, 0, 0)
      png = await canvas.convertToBlob({ type: 'image/png' })
    }
    await navigator.clipboard.write([new ClipboardItem({ 'image/png': png })])
  } catch (err) {
    console.error('Copy image failed:', err)
  }
}

// One-line summary of a message for a reply preview. Markdown is left as-is
// (a preview isn't the place to render it), but `<@id>` tokens are resolved the
// same way the message body resolves them, and newlines collapse so a
// multi-line quote can't push the preview open — CSS truncates the rest. Call,
// activity and poll messages and pokes read as their label, a poke's note after it.
function previewText(msg, resolveMention, label) {
  if (isCallMessage(msg) || isActivityMessage(msg) || isPollMessage(msg)) return label
  const text = (msg.text || '')
    .replace(/<@(\d+)>/g, (raw, id) => `@${resolveMention(id) ?? 'unknown'}`)
    .replace(/\s+/g, ' ')
    .trim()
  if (msg.kind === 'poke') return text ? `${label}: ${text}` : label
  if (text) return text
  const count = msg.attachments?.length || 0
  if (count) return `${count} attachment${count === 1 ? '' : 's'}`
  if (msg.embeds?.length) return 'Embed'
  return isUnknownMessage(msg) ? UNKNOWN_MESSAGE_TEXT : ''
}

// "Alice is typing", "Alice and Bob are typing", etc.
function formatTyping(names) {
  if (names.length === 1) return `${names[0]} is typing`
  if (names.length === 2) return `${names[0]} and ${names[1]} are typing`
  if (names.length === 3) return `${names[0]}, ${names[1]} and ${names[2]} are typing`
  return 'Several people are typing'
}

// Whether two rosters give the same names to the same ids, in the same order.
const sameNames = (a, b) =>
  a === b ||
  (!!a &&
    !!b &&
    a.length === b.length &&
    a.every((c, i) => String(c.id) === String(b[i].id) && c.name === b[i].name))

// Hover text for a reaction chip: who reacted, with anyone we can't name
// folded into "+N others". `userIds` is the first page of reactors, fetched on
// the chip's first hover (onLoadReactors) and kept current by live events, so
// it can be a subset; `count` covers the rest and `me` supplies "You". Ids
// compare as strings — roster ids may be numbers while the server's are
// snowflake strings.
function reactionTitle(r, selfId, nameOf) {
  const names = (r.userIds || [])
    .filter((id) => String(id) !== String(selfId))
    .map((id) => nameOf(String(id)) || null)
  if (r.me) names.unshift('You')
  const known = names.filter(Boolean).slice(0, MAX_REACTION_NAMES)
  const others = r.count - known.length
  if (!known.length) return `${r.count} reaction${r.count === 1 ? '' : 's'}`
  const list = reactionNameList.format(
    others > 0 ? [...known, `${others} other${others === 1 ? '' : 's'}`] : known
  )
  return `${list} reacted with ${r.emoji}`
}

// One row of the feed: a message, or a system notice. Memoised, and fed only
// values that keep their identity while its own data is unchanged (the
// panel's handlers come in as `handlers`, which always run the panel's latest
// code), so a panel render redraws just the rows that changed: a full pass
// over 500 rows cost 11 ms. `dayLabel` is the day divider's text, or null
// when there is none. `utcOffset` is not read: the time formatters are
// rebuilt when it changes, and a new one redraws the row's times with them.
/* eslint-disable react/prop-types -- The renderer does not use runtime PropTypes. */
const MessageRow = memo(function MessageRow({
  entry,
  status,
  dayLabel,
  grouped,
  unreadDivider,
  searchMatch,
  isEditing,
  authorKnown,
  authorName,
  authorAvatar,
  replyAuthorName,
  replyText,
  kindText,
  room,
  hasTab,
  lookup,
  editClients,
  resolveMention,
  selfId,
  disabled,
  canModerate,
  msgAnim,
  activityAccess,
  onJoinRoom,
  onWatchTogether,
  handlers
}) {
  const dayDivider =
    dayLabel != null ? (
      <div key={`day-${entry.id}`} className="chat-day-divider">
        <span>{dayLabel}</span>
      </div>
    ) : null

  if (entry.type === 'system') {
    return (
      <div data-anim-status={status}>
        {dayDivider}
        <div className="chat-system-entry">{entry.text}</div>
      </div>
    )
  }
  const callEntry = isCallMessage(entry) || isActivityMessage(entry)
  // An uploaded file referenced by an embed resolves to the same URL, so
  // it's shown through the embed card — drop it from standalone attachments.
  const embedUrls = new Set()
  for (const em of entry.embeds || []) {
    for (const med of [em.image, em.thumbnail, em.video]) {
      if (med?.url) embedUrls.add(med.url)
    }
  }
  const visibleAttachments = (entry.attachments || []).filter((a) => !embedUrls.has(a.url))
  // Only the author may edit, and only a plain message; the author or a
  // moderator (canModerate: MANAGE_MESSAGES outside DMs) may delete,
  // except a call or activity message, which nobody can. The server
  // enforces both; hide the controls while that row is in edit mode.
  const isOwn = selfId != null && entry.authorId === selfId
  const canEdit = isOwn && entry.kind === 'default' && !disabled && !isEditing
  const canDelete = !callEntry && (isOwn || canModerate) && !disabled && !isEditing
  const edited = !!entry.editedTs && !isEditing
  // First image in the message (attachment, else embed image) for Copy Image.
  const imageUrl =
    visibleAttachments.find((a) => a.kind === 'image')?.url ||
    (entry.embeds || []).map((em) => (em.image || em.thumbnail)?.url).find(Boolean) ||
    null
  // Replying needs a live composer, but copying doesn't — so a peeked
  // (disabled) channel still gets a menu, just without Reply.
  const canReply = !disabled && !isEditing
  const hasMenu = canReply || canEdit || canDelete || entry.text || imageUrl
  // A poll's author or a moderator may close it early while it is open.
  const pollEntry = isPollMessage(entry)
  const managesPoll = pollEntry && !disabled && canManagePoll(entry, selfId, canModerate)
  // Who may make a file public/private or delete it: the uploader (the
  // message author) or a moderator. The server enforces the real rule.
  const canManageFiles = (isOwn || canModerate) && !disabled
  // Opens the shared message menu; from an attachment it also carries
  // that file, which adds Copy Link / Make Public / Delete File.
  const openMessageMenu = (e, attachment = null) => {
    e.preventDefault()
    e.stopPropagation()
    handlers.openMenu({
      id: entry.id,
      x: e.clientX,
      y: e.clientY,
      text: entry.text || null,
      imageUrl,
      canEdit,
      canDelete,
      // Judged at the click, so a poll that expired meanwhile is not offered.
      closePoll: managesPoll && !!entry.poll && !isPollClosed(entry.poll, serverNow()),
      // The whole entry, so Reply can seed the composer bar
      // with the author's name as well as the id.
      entry: canReply ? entry : null,
      attachment: attachment ? { ...attachment, canManage: canManageFiles } : null
    })
  }
  // The author's name and avatar open their summary and client menu; the
  // client is looked up when that happens. One who has left stays inert.
  const authorProps = authorKnown
    ? {
        onContextMenu: (e) => handlers.authorMenu(e, entry.authorId),
        onClick: () => handlers.showAuthor(entry.authorId)
      }
    : {}
  // Nothing left to show: the message's only file was deleted.
  const removed =
    entry.kind === 'default' &&
    !isEditing &&
    !entry.text &&
    !visibleAttachments.length &&
    !entry.embeds?.length
  // Accent wash on messages that mention us (directly or @everyone).
  const mentionsMe =
    entry.mentionEveryone || (selfId != null && (entry.mentions || []).includes(selfId))
  return (
    <div data-mid={entry.id} data-anim-status={status}>
      {dayDivider}
      {unreadDivider && (
        <div className="chat-unread-divider" role="separator" aria-label="New messages">
          <span className="chat-unread-divider-line" />
          <span className="chat-unread-divider-tag" aria-hidden="true">
            New
          </span>
        </div>
      )}
      <div
        className={`chat-message${grouped ? ' grouped' : ''}${isCallMessage(entry) ? ' chat-call-message' : ''}${mentionsMe ? ' mentioned' : ''}${searchMatch ? ' search-match' : ''}`}
        onContextMenu={hasMenu ? (e) => openMessageMenu(e) : undefined}
      >
        {!disabled && !isEditing && (
          <div className="chat-hover-actions">
            {QUICK_REACTIONS.map((emoji) => (
              <button
                key={emoji}
                type="button"
                className="chat-hover-action"
                data-tooltip={`React with ${emoji}`}
                aria-label={`React with ${emoji}`}
                onClick={() => handlers.react(entry.id, emoji)}
              >
                {emoji}
              </button>
            ))}
            <button
              type="button"
              className="chat-hover-action"
              aria-label="More reactions"
              onClick={(e) => {
                const r = e.currentTarget.getBoundingClientRect()
                handlers.pickReaction({ id: entry.id, x: r.right, y: r.bottom + 4 })
              }}
            >
              <IconMoodPlus size={16} />
            </button>
            <button
              type="button"
              className="chat-hover-action"
              aria-label="Reply"
              onClick={() => handlers.reply(entry)}
            >
              <IconArrowBackUp size={16} />
            </button>
          </div>
        )}
        {callEntry ? null : grouped ? (
          <span className="chat-avatar-spacer" aria-hidden="true" />
        ) : (
          // aria-hidden: the avatar duplicates the author name beside it,
          // which carries the accessible link/menu affordance.
          <span
            className={`chat-avatar${authorKnown ? ' chat-avatar-actionable' : ''}`}
            aria-hidden="true"
            {...authorProps}
          >
            {authorAvatar ? (
              <img className="chat-avatar-img" src={authorAvatar} alt="" />
            ) : (
              authorName.charAt(0).toUpperCase()
            )}
          </span>
        )}
        <div className="chat-message-body">
          {entry.replyTo &&
            (entry.replyTo.message ? (
              <button
                type="button"
                className="chat-reply-preview"
                data-tooltip="Jump to the replied message"
                aria-label="Jump to the replied message"
                onClick={() => handlers.jumpTo(entry.replyTo.id)}
              >
                <IconArrowBackUp size={13} className="chat-reply-icon" />
                <span className="chat-reply-author">{replyAuthorName}</span>
                <span className="chat-reply-text">{replyText}</span>
              </button>
            ) : (
              <div className="chat-reply-preview chat-reply-gone">
                <IconArrowBackUp size={13} className="chat-reply-icon" />
                <span className="chat-reply-text">Original message was deleted</span>
              </div>
            ))}
          {!grouped && !callEntry && (
            <div className="chat-message-header">
              {authorKnown ? (
                <span
                  className="chat-message-author chat-message-author-link"
                  role="button"
                  tabIndex={0}
                  data-tooltip={`View ${authorName}'s profile`}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter' || e.key === ' ') {
                      e.preventDefault()
                      handlers.showAuthor(entry.authorId)
                    }
                  }}
                  {...authorProps}
                >
                  {authorName}
                </span>
              ) : (
                <span className="chat-message-author">{authorName}</span>
              )}
              <span className="chat-message-time">{formatTime(entry.ts)}</span>
              {edited && <span className="chat-message-edited">(edited)</span>}
            </div>
          )}
          {isEditing ? (
            <MessageEditor
              initialWire={entry.text || ''}
              clients={editClients}
              onSave={(content) => handlers.saveEdit(entry.id, content)}
              onCancel={handlers.cancelEdit}
            />
          ) : removed ? (
            <div className="chat-message-removed">File removed</div>
          ) : pollEntry ? (
            <PollCard
              entry={entry}
              selfId={selfId}
              canModerate={canModerate}
              disabled={disabled}
              lookup={lookup}
              onPoll={handlers.poll}
              onConfirm={handlers.confirmPoll}
              anim={msgAnim}
            />
          ) : entry.kind === 'activity' ? (
            <ActivityCard
              entry={entry}
              room={room}
              lookup={lookup}
              selfId={selfId}
              hasTab={hasTab}
              access={activityAccess}
              onJoinRoom={onJoinRoom}
              formatTime={formatTime}
            />
          ) : callEntry ? (
            <div className="chat-system-entry chat-call-entry">
              {entry.kind === 'call_ended' ? (
                <IconPhoneEnd size={14} stroke={2} />
              ) : (
                <IconPhoneCall size={14} stroke={2} />
              )}
              <span>{kindText}</span>
              <span className="chat-call-time">{formatTime(entry.ts)}</span>
            </div>
          ) : (
            <>
              {entry.kind === 'poke' && (
                <div className="chat-poke">
                  <IconHandFinger size={13} stroke={2} />
                  <span>{kindText}</span>
                </div>
              )}
              {entry.text ? (
                <MessageText
                  text={entry.text}
                  resolveMention={resolveMention}
                  onImageClick={handlers.viewImage}
                />
              ) : (
                // A kind from a newer server, with no text to fall back on.
                isUnknownMessage(entry) && (
                  <div className="chat-message-unsupported">{UNKNOWN_MESSAGE_TEXT}</div>
                )
              )}
            </>
          )}
          {grouped && edited && (
            <span className="chat-message-edited chat-message-edited-inline">(edited)</span>
          )}
          {visibleAttachments.length > 0 && (
            <div className="chat-message-attachments">
              {visibleAttachments.map((a) => (
                <div
                  key={a.id}
                  className="chat-attachment"
                  onContextMenu={
                    hasMenu || a.publicUrl || canManageFiles
                      ? (e) => openMessageMenu(e, a)
                      : undefined
                  }
                >
                  {a.kind === 'image' ? (
                    <img
                      src={a.url}
                      alt={a.description || a.name}
                      data-tooltip={a.description || undefined}
                      className="chat-attachment-image"
                      onClick={() =>
                        handlers.viewImage({
                          url: a.url,
                          name: a.name,
                          key: `${entry.id}:${a.id}`
                        })
                      }
                    />
                  ) : a.kind === 'video' ? (
                    <video
                      src={a.url}
                      controls
                      data-tooltip={a.description || undefined}
                      aria-label={a.description || undefined}
                    />
                  ) : a.kind === 'audio' && canPlayAudio(a.contentType) ? (
                    <AudioAttachment attachment={a} onDownload={handlers.download} />
                  ) : (
                    <>
                      <FileAttachment
                        attachment={a}
                        onPreview={handlers.viewFile}
                        onDownload={handlers.download}
                      />
                      {previewKind(a.name, a.contentType) != null && (
                        <TextAttachmentPreview
                          attachment={a}
                          onOpenViewer={() => handlers.viewFile(a)}
                        />
                      )}
                    </>
                  )}
                </div>
              ))}
            </div>
          )}
          {(entry.embeds || []).map((embed, idx) => (
            <MessageEmbed
              key={idx}
              embed={embed}
              onImageClick={(image) => handlers.viewImage({ ...image, key: `${entry.id}:e${idx}` })}
              onWatchTogether={onWatchTogether}
            />
          ))}
          {/* Rendered even when empty (hidden via :empty) so chips can
              play their exit animation as the last one is removed. */}
          <div className="chat-reactions">
            <AnimatePresence initial={false}>
              {(entry.reactions || []).map((r) => (
                <motion.button
                  key={r.emoji}
                  type="button"
                  className={`chat-reaction${r.me ? ' mine' : ''}`}
                  data-tooltip={reactionTitle(r, selfId, resolveMention)}
                  // Enough reactors for the names the title shows, us included.
                  onMouseEnter={() =>
                    handlers.loadReactors(entry.id, r.emoji, MAX_REACTION_NAMES + 1)
                  }
                  onFocus={() => handlers.loadReactors(entry.id, r.emoji, MAX_REACTION_NAMES + 1)}
                  onClick={() => handlers.react(entry.id, r.emoji)}
                  layout={msgAnim}
                  // Only re-measure when this message's own reactions
                  // change — otherwise unrelated re-renders (typing
                  // indicator, new messages) replay the slide and the
                  // chips drift apart from their message.
                  layoutDependency={entry.reactions}
                  {...(msgAnim
                    ? {
                        initial: { opacity: 0, scale: 0.4 },
                        animate: { opacity: 1, scale: 1 },
                        exit: { opacity: 0, scale: 0.4 },
                        transition: { duration: 0.15, ease: 'easeOut' }
                      }
                    : { initial: false })}
                >
                  {r.emoji}
                  {/* Keyed by count so a change remounts the number and
                      it ticks in from above. */}
                  <motion.span
                    key={msgAnim ? r.count : 'count'}
                    className="chat-reaction-count"
                    {...(msgAnim
                      ? {
                          initial: { y: -7, opacity: 0 },
                          animate: { y: 0, opacity: 1 },
                          transition: { duration: 0.15, ease: 'easeOut' }
                        }
                      : {})}
                  >
                    {r.count}
                  </motion.span>
                </motion.button>
              ))}
            </AnimatePresence>
          </div>
        </div>
      </div>
    </div>
  )
})
/* eslint-enable react/prop-types */

function ChatPanel({
  feed,
  clients,
  selfId,
  onSend,
  onEditMessage,
  onDeleteMessage,
  onSetFilePublic,
  onDeleteFile,
  onCopyLink,
  onReactMessage,
  onLoadReactors,
  onTyping,
  onError,
  typingUsers = [],
  disabled,
  canModerate = false,
  channelKey,
  // Which part of the channel's history the feed holds (lib/messageWindow).
  // eslint-disable-next-line react/prop-types -- The renderer does not use runtime PropTypes.
  window: feedWindow = DEFAULT_WINDOW,
  // { type: 'channel' | 'dm', name, icon } for the beginning-of-history marker.
  // eslint-disable-next-line react/prop-types -- The renderer does not use runtime PropTypes.
  channelInfo,
  onLoadOlder,
  // The page after the newest message held, in a window short of the present.
  // eslint-disable-next-line react/prop-types -- The renderer does not use runtime PropTypes.
  onLoadNewer,
  // Retry a failed load: 'latest', 'older' or 'newer'.
  // eslint-disable-next-line react/prop-types -- The renderer does not use runtime PropTypes.
  onRetry,
  // The pill in a window short of the present: its newest page replaces it.
  // eslint-disable-next-line react/prop-types -- The renderer does not use runtime PropTypes.
  onJumpToPresent,
  // { messageId, mode, nonce, replaced }: where to land once a jump's rows are
  // shown; each nonce is landed on once.
  // eslint-disable-next-line react/prop-types -- The renderer does not use runtime PropTypes.
  landing = null,
  // Called with `landing.nonce` once the panel has landed on it.
  // eslint-disable-next-line react/prop-types -- The renderer does not use runtime PropTypes.
  onLanded,
  // { afterId, seen }: the read cursor this chat was opened with, which the
  // "New" divider goes after, and whether that divider has been in view
  // (lib/unreadMarker); null when there is none.
  // eslint-disable-next-line react/prop-types -- The renderer does not use runtime PropTypes.
  unreadMarker = null,
  // Called with `afterId` once the marker's divider has been in view, or the
  // marker turns out to have none to show.
  // eslint-disable-next-line react/prop-types -- The renderer does not use runtime PropTypes.
  onUnreadSeen,
  // Called with true or false when the list comes to or leaves the bottom of
  // a window that reaches the present; false again on unmount.
  // eslint-disable-next-line react/prop-types -- The renderer does not use runtime PropTypes.
  onAtBottom,
  // The unread bar's jump when the first unread message is not held: fetch
  // the messages around the cursor (`afterId`) and land there.
  // eslint-disable-next-line react/prop-types -- The renderer does not use runtime PropTypes.
  onJumpToUnread,
  // The unread bar's "Mark as read": the divider and the bar go.
  // eslint-disable-next-line react/prop-types -- The renderer does not use runtime PropTypes.
  onDismissUnread,
  // Who our own pokes went to: the other participants of this DM.
  pokeTargetName,
  // A DM's call button beside the composer ({ state, title, disabled,
  // onClick }); null in a channel.
  callAction,
  // Activities: what can be started, this channel's open rooms, the room ids
  // this client has a tab for, and 'ok', 'unsupported' or 'forbidden' (see
  // ComposerPlusMenu).
  activityCatalog = [],
  channelRooms = [],
  roomTabs,
  activityAccess = 'ok',
  onStartActivity,
  onJoinRoom,
  // Watch together on a YouTube embed (MessageEmbed).
  onWatchTogether,
  // Polls: 'ok', 'forbidden' (no CREATE_POLLS here) or 'unsupported' (the
  // server has none), and the poll actions of a poll message:
  // onPoll(messageId, action, payload) for 'vote', 'unvote', 'add', 'remove',
  // 'close' and 'voters', a promise of the poll (or a page of voter ids).
  // eslint-disable-next-line react/prop-types -- The renderer does not use runtime PropTypes.
  pollAccess = 'unsupported',
  // eslint-disable-next-line react/prop-types -- The renderer does not use runtime PropTypes.
  onPoll
}) {
  // The server has Watch Together, rooms protocol 1 is there, and the channel
  // has a Watch Together room (one this client is in, or one to join) or the viewer may start one.
  const watchTogetherShown =
    !!onWatchTogether &&
    activityAccess !== 'unsupported' &&
    activityCatalog.some((a) => a.id === WATCH_TOGETHER) &&
    (activityAccess === 'ok' || channelRooms.some((r) => r.activity_id === WATCH_TOGETHER))
  const [attachments, setAttachments] = useState([])
  // The pending attachment whose options dialog is open, or null. The dialog
  // only shows while that file is still pending.
  const [editingAttachmentId, setEditingAttachmentId] = useState(null)
  const editingAttachment = attachments.find((a) => a.id === editingAttachmentId) ?? null
  // The poll waiting to go with this channel's next message (a draft from the
  // poll dialog). It is kept per channel in lib/polls/pending rather than in
  // this panel, which a tab switch remounts, so it is still there on coming
  // back, as the text draft is. A message carries a poll or files, never both.
  const pendingPoll = useSyncExternalStore(subscribePendingPolls, () => getPendingPoll(channelKey))
  // The poll dialog: 'new', 'edit' (the pending poll) or null.
  const [pollDialog, setPollDialog] = useState(null)
  // The poll is on its way: the composer keeps it and the text until the
  // server takes them, so a refused send loses nothing. Kept with the poll, so
  // a panel remounted meanwhile cannot send it a second time.
  const sendingPoll = useSyncExternalStore(subscribePendingPolls, () =>
    isPendingPollSending(pendingPoll)
  )
  const limitsOfPolls = pollLimits(getServerLimits())
  // Feed entry this message will reply to, or null. Declared before the
  // channel-swap block below, which clears it during render.
  const [replyTo, setReplyTo] = useState(null)
  // Ctrl+F search over the loaded feed: the query while the bar is open, else
  // null. `matchIndex` picks which hit the list is scrolled to.
  // ponytail: searches loaded messages only — no server-side history search.
  const [search, setSearch] = useState(null)
  const [matchIndex, setMatchIndex] = useState(0)
  const searchRef = useRef(null)

  // The composer's @mention popup state (see ComposerEditor), or null.
  const [mention, setMention] = useState(null)

  // Swap the composer over to the new channel's draft when channelKey changes
  // without a remount (in-render state adjustment, per React docs). The editor
  // itself remounts per channel (its key) and loads that draft.
  const [draftKey, setDraftKey] = useState(channelKey)
  // The channel whose draft's reply target has yet to be looked up in its feed.
  const [replyCheckKey, setReplyCheckKey] = useState(channelKey)
  // The image open in the viewer: { url, name }, plus `key` when it is part of
  // the feed's set (lib/gallery) and can be stepped through.
  const [viewerImage, setViewerImage] = useState(null)
  if (draftKey !== channelKey) {
    setDraftKey(channelKey)
    setMention(null)
    // Its set was the old channel's images.
    setViewerImage(null)
    // The target is a row of the old channel; the new channel's own comes
    // back from its draft below.
    setReplyTo(null)
    setReplyCheckKey(channelKey)
    setSearch(null)
    // A poll dialog saves to the channel shown; the new one has its own poll.
    setPollDialog(null)
  }

  // A draft's reply target is restored once per channel open, when the first
  // page is in: from the loaded rows if it is among them, else it is dropped
  // from the draft and the text stays.
  if (replyCheckKey != null && replyCheckKey === channelKey && firstPageLoaded(feedWindow)) {
    setReplyCheckKey(null)
    const replyToId = getDraft(channelKey)?.replyToId
    const target = replyToId == null ? null : feedMessage(feed, replyToId)
    if (target) setReplyTo(target)
    else if (replyToId != null) setDraftReply(channelKey, null)
  }

  // The reply target, kept in the draft so it outlives a channel switch.
  const chooseReply = (entry) => {
    setReplyTo(entry)
    setDraftReply(channelKey, entry?.id ?? null)
  }

  // The composer's wire text, mirrored for the draft, the typing notice and
  // the list re-pin; the editor owns the document and is never fed it back.
  // Kept out of state: a render of the whole feed per keystroke cost 25 ms
  // with 500 rows, and nothing is drawn from it.
  const textRef = useRef(null)
  const updateText = (wire) => {
    if (wire !== textRef.current) {
      textRef.current = wire
      followComposer()
    }
    setDraftText(channelKey, wire)
    if (wire) onTyping?.()
  }
  // Compact display drops the avatar and shows a name/time header on every
  // message (no grouping), for a tighter single-line-per-message list.
  const compact = useSettings().appearanceSettings.messageDisplay === 'compact'
  const overlayAnim = useAnimationCategory('overlays')
  // New rows slide in (tagged 'entering' by the presence hook) when the
  // Messages animation category is on; the actual keyframes live in
  // styles/animations.css behind data-anim-messages.
  const msgAnim = useAnimationCategory('messages')
  const feedPresence = useAnimatedPresence(feed, (e) => e.id, {
    enabled: msgAnim,
    enterDuration: 260,
    maxEntering: MAX_SLIDING_ROWS
  })
  const [showEmoji, setShowEmoji] = useState(false)
  const [dragging, setDragging] = useState(false)
  const galleryOpen = viewerImage?.key != null
  // Built only while the viewer shows a feed image. The feed prop is a new
  // array on every parent render, so a rebuilt list that shows the same images
  // is dropped and the viewer keeps the one it has.
  const freshViewerItems = useMemo(
    () => (galleryOpen ? viewerSet(feed, clients) : null),
    [galleryOpen, feed, clients]
  )
  const [viewerItems, setViewerItems] = useState(null)
  if (!sameItems(freshViewerItems, viewerItems)) setViewerItems(freshViewerItems)
  // Text attachment open in the file viewer (a feed attachment entry), or null.
  const [viewerFile, setViewerFile] = useState(null)
  // Id of the message currently being edited inline (only one at a time).
  const [editingId, setEditingId] = useState(null)
  // What's pending a confirmation (drives the in-app dialog), or null:
  // { kind: 'message', id }, { kind: 'file', messageId, fileId, name },
  // { kind: 'removeOption', messageId, answerId, text, count } (a poll option
  // someone added, `count` its votes) or { kind: 'closePoll', messageId }.
  const [pendingDelete, setPendingDelete] = useState(null)
  // The confirmation's text, which describes the dialog; unique per panel, as
  // two panels can each have one open.
  const confirmBodyId = useId()
  // Right-click menu on a message: { id, x, y } while open, else null.
  // Opened from an attachment it also carries `attachment` (the feed attachment
  // plus `canManage`), which adds the per-file actions.
  const [msgMenu, setMsgMenu] = useState(null)
  // Emoji picker for reactions (from the hover bar's "+"): { id, x, y } or null.
  const [reactPicker, setReactPicker] = useState(null)
  const reactPickerRef = useRef(null)
  // Jump-to-bottom pill: shown when scrolled away from the bottom; switches to
  // "New messages" when something arrived below the viewport in the meantime.
  const [scrolledUp, setScrolledUp] = useState(false)
  const [newBelow, setNewBelow] = useState(false)
  const lastMsgIdRef = useRef(null)
  const msgMenuRef = useRef(null)
  const fileInputRef = useRef(null)
  const msgMenuStyle = useMenuPosition(msgMenuRef, msgMenu)
  const emojiRef = useRef(null)
  const listRef = useRef(null)
  const composerRef = useRef(null)
  const attachmentStripRef = useRef(null)
  const dragCounterRef = useRef(0)
  // The list's scroll state (see scrollListTo and the helpers after it).
  const scrollRef = useRef({
    channelKey,
    follow: true,
    anchor: null,
    writtenTop: 0,
    window: feedWindow,
    onLoadOlder,
    onLoadNewer,
    rowsBehind: false,
    unread: { key: null, startsAboveRows: false, marker: null },
    noteUnread: null,
    // What was last reported up: at the bottom of the present, and the marker
    // whose divider was reported seen.
    atBottom: false,
    seenReported: null,
    // Back to the present asked for (the pill, a send) and not there yet.
    returning: false,
    returningStarted: false,
    // The window the rendered rows last belonged to ({ epoch, atLatest }), so
    // rows that were paged or swapped in are not taken for live arrivals.
    rowsWindow: null,
    // The last landing request handled.
    landedNonce: null
  })
  const rowsBehind = rowsTrail(feedPresence, feed)

  // The "New" divider goes above the first unread message held. While the
  // unread part may begin above the rows held, none is drawn: the row it
  // would sit on is not known yet.
  const unreadAfterId = unreadMarker?.afterId ?? null
  const unreadKey = unreadAfterId == null ? null : `${channelKey}:${unreadAfterId}`
  // Both scan the channel's rows, so they run only when what they read changes.
  const unreadStartsAboveRows = useMemo(
    () => unreadStartsAbove(feed, channelKey, unreadAfterId, feedWindow),
    [feed, channelKey, unreadAfterId, feedWindow]
  )
  const unreadDividerId = useMemo(
    () => (unreadStartsAboveRows ? null : firstUnreadId(feed, channelKey, unreadAfterId, selfId)),
    [unreadStartsAboveRows, feed, channelKey, unreadAfterId, selfId]
  )
  // The unread bar shows while the first unread message is above the view
  // (`unreadAboveKey`: the marker that was measured so, so a new marker or
  // channel starts without it), until the marker's divider has been in view
  // once. That is kept on the marker, so a panel mounted later for the same
  // marker does not show the bar again.
  const [unreadAboveKey, setUnreadAboveKey] = useState(null)
  const unreadBarShown = unreadKey != null && unreadAboveKey === unreadKey && !unreadMarker?.seen
  // Where the list is, for the unread bar and for Main, which acknowledges a
  // chat as read only at the bottom of the present with the divider seen.
  // Reported only when it changes.
  const noteUnread = () => {
    const el = listRef.current
    const s = scrollRef.current
    // Measured on the rows that belong to the window's flags, once no newest
    // page or jump is on its way to replace them.
    if (!el || s.rowsBehind) return
    const settled = windowSettled(s.window)
    const atBottom =
      settled &&
      s.window.atLatest &&
      el.scrollHeight - el.scrollTop - el.clientHeight < FOLLOW_SLACK_PX
    if (atBottom !== s.atBottom) {
      s.atBottom = atBottom
      s.onAtBottom?.(atBottom)
    }
    if (s.unread.key == null || !settled) return
    const place = unreadPlace(el, s.unread.startsAboveRows)
    setUnreadAboveKey(place === 'above' ? s.unread.key : null)
    // A window that reaches the present with no divider in it holds nothing
    // unread from anyone else: there is no divider to see.
    const nothingToSee = place == null && s.window.atLatest && !unreadDividerIn(el)
    const { marker } = s.unread
    if ((place === 'reached' || nothingToSee) && !marker.seen && s.seenReported !== marker) {
      s.seenReported = marker
      s.onUnreadSeen?.(marker.afterId)
    }
  }

  // Before the layout effects below, which read them.
  useLayoutEffect(() => {
    scrollRef.current.window = feedWindow
    scrollRef.current.onLoadOlder = onLoadOlder
    scrollRef.current.onLoadNewer = onLoadNewer
    scrollRef.current.onLanded = onLanded
    scrollRef.current.rowsBehind = rowsBehind
    scrollRef.current.unread = {
      key: unreadKey,
      startsAboveRows: unreadStartsAboveRows,
      marker: unreadMarker
    }
    scrollRef.current.noteUnread = noteUnread
    scrollRef.current.onAtBottom = onAtBottom
    scrollRef.current.onUnreadSeen = onUnreadSeen
  })

  // "At the bottom" was reported for this panel's tab and channel: taken back
  // when the panel goes or is handed another, which then reports afresh.
  useLayoutEffect(() => {
    const s = scrollRef.current
    return () => {
      if (s.atBottom) onAtBottom?.(false)
      s.atBottom = false
    }
  }, [onAtBottom])

  // After every rendered feed change, decide where to leave the scroll position.
  // `feedPresence` intentionally trails `feed` by one layout commit, so using
  // the source feed here can measure the old DOM before newly loaded history
  // has mounted (leaving the initial chat view stuck at scrollTop 0).
  //  - switched channels      → snap to the bottom (newest) unless landing
  //  - unhandled landing      → place the target row and anchor to it
  //  - following the newest   → stay on it as history and new messages land
  //  - anything else          → the row being read stays where it is, whatever
  //    was added or removed above or below it (pages, the top marker, deletes)
  useLayoutEffect(() => {
    const el = listRef.current
    if (!el) return
    const s = scrollRef.current
    const lastId = feedPresence[feedPresence.length - 1]?.item.id
    const switched = s.channelKey !== channelKey
    if (switched) {
      s.channelKey = channelKey
      s.follow = true
      s.returning = false
      s.returningStarted = false
      s.rowsWindow = null
      setScrolledUp(false)
      setNewBelow(false)
    }
    if (feedWindow.loading === 'latest') {
      s.returningStarted = true
    } else if (
      (feedWindow.error === 'latest' && !feedWindow.loading) ||
      (s.returning && s.returningStarted && !feedWindow.atLatest)
    ) {
      s.returning = false
      s.returningStarted = false
    }
    const canLand =
      landing != null &&
      landing.nonce !== s.landedNonce &&
      !rowsBehind &&
      feedWindow.loading !== 'jump'
    const swappedToLatest =
      !rowsBehind &&
      feedWindow.atLatest &&
      s.rowsWindow != null &&
      s.rowsWindow.epoch !== feedWindow.epoch
    if (canLand && land(el, s, landing, msgAnim)) {
      s.landedNonce = landing.nonce
      s.onLanded?.(landing.nonce)
      setScrolledUp(el.scrollHeight - el.scrollTop - el.clientHeight > PILL_SLACK_PX)
      setNewBelow(false)
    } else if (switched || swappedToLatest) {
      s.follow = true
      s.returning = false
      s.returningStarted = false
      pinBottom(el, s)
      setScrolledUp(false)
      setNewBelow(false)
    } else {
      const pinned = holdPosition(el, s)
      if (pinned) {
        setScrolledUp(false)
        setNewBelow(false)
      } else if (!rowsBehind) {
        const distance = el.scrollHeight - el.scrollTop - el.clientHeight
        if (
          feedWindow.atLatest &&
          s.rowsWindow &&
          !s.rowsWindow.atLatest &&
          distance < FOLLOW_SLACK_PX
        ) {
          s.follow = true
          setScrolledUp(false)
          setNewBelow(false)
        } else {
          setScrolledUp(distance > PILL_SLACK_PX)
        }
      }
    }
    if (!rowsBehind) {
      // A new bottom message landed while we're scrolled up reading history:
      // a live one, into the same window, which reached the present before.
      const prev = s.rowsWindow
      const live = prev?.epoch === feedWindow.epoch && prev.atLatest && feedWindow.atLatest
      if (live && !s.follow && lastId != null && lastId !== lastMsgIdRef.current) {
        setNewBelow(true)
      }
      s.rowsWindow = { epoch: feedWindow.epoch, atLatest: feedWindow.atLatest }
      lastMsgIdRef.current = lastId
    }
  }, [
    feedPresence,
    channelKey,
    feedWindow.atStart,
    feedWindow.atLatest,
    feedWindow.loading,
    feedWindow.error,
    feedWindow.epoch,
    landing,
    rowsBehind,
    msgAnim,
    // The divider coming, going or moving changes a row's height.
    unreadDividerId
  ])

  // A window swapped for another part of the history fades in.
  const switchAnim = useAnimationCategory('channelSwitch')
  const swapRef = useRef({ channelKey, epoch: feedWindow.epoch })
  useLayoutEffect(() => {
    const prev = swapRef.current
    swapRef.current = { channelKey, epoch: feedWindow.epoch }
    if (prev.channelKey !== channelKey || prev.epoch === feedWindow.epoch || !switchAnim) return
    listRef.current?.animate([{ opacity: 0 }, { opacity: 1 }], { duration: 160, easing: 'ease' })
  }, [channelKey, feedWindow.epoch, switchAnim])

  // A divider that comes to a chat already shown is drawn in; one that was
  // there when the panel took the chat just stands.
  const dividerRef = useRef({ channelKey, id: unreadDividerId })
  useLayoutEffect(() => {
    const prev = dividerRef.current
    dividerRef.current = { channelKey, id: unreadDividerId }
    if (prev.channelKey !== channelKey || prev.id || !unreadDividerId || !msgAnim) return
    revealUnreadDivider(listRef.current)
  }, [channelKey, unreadDividerId, msgAnim])

  // Whether the unread bar is due, once the list above has been placed.
  useLayoutEffect(() => {
    scrollRef.current.noteUnread?.()
  }, [
    feedPresence,
    channelKey,
    unreadKey,
    unreadMarker,
    unreadStartsAboveRows,
    unreadDividerId,
    feedWindow,
    landing,
    onAtBottom
  ])

  // A window shorter than the scrollport, or a page that left the view near an
  // end, asks for the next page without waiting for a scroll.
  useEffect(() => {
    if (listRef.current) loadEdge(listRef.current, scrollRef.current)
  }, [feedPresence, feedWindow])

  // Images, videos, embeds, and late font layout can make an already-rendered
  // row taller after the feed layout effect above has placed the list. The
  // scrollport itself can also shrink as the composer/outer flex layout
  // settles. Following, the bottom moved out from under us, so follow it down;
  // otherwise keep the row being read where it is.
  useLayoutEffect(() => {
    const el = listRef.current
    if (!el || typeof ResizeObserver === 'undefined') return
    const s = scrollRef.current
    const observer = new ResizeObserver(() => {
      holdPosition(el, s)
      loadEdge(el, s)
      s.noteUnread?.()
    })
    observer.observe(el)
    const parts = el.querySelectorAll(':scope > [data-anim-status], :scope > [role="status"]')
    for (const part of parts) observer.observe(part)
    return () => observer.disconnect()
  }, [feedPresence, channelKey])

  const handleScroll = () => {
    const el = listRef.current
    if (!el) return
    const s = scrollRef.current
    // A scroll event reports the position as of the frame it's dispatched in,
    // which is a frame or more after the scroll that queued it — and scroll
    // events are dispatched before that frame's resize callbacks. So the event
    // for our own pin can arrive after images finished loading and grew the
    // feed, describing a viewport that sits miles above a bottom nothing moved
    // away from. Reading that as "the user scrolled up" is what stops the view
    // following and strands a freshly opened chat mid-conversation. The pinned
    // position tells the two apart: a real scroll always changes scrollTop.
    // The same goes for the anchor: taken from our own write's event, it would
    // record a row that content above has already pushed down.
    const echo = el.scrollTop === s.writtenTop
    const canFollow = feedWindow.atLatest
    if (echo && s.follow && canFollow) {
      pinBottom(el, s)
      return
    }
    if (!echo) captureAnchor(el, s)
    const distance = el.scrollHeight - el.scrollTop - el.clientHeight
    s.follow = canFollow && distance < FOLLOW_SLACK_PX
    setScrolledUp(distance > PILL_SLACK_PX)
    if (s.follow) setNewBelow(false)
    loadEdge(el, s)
    noteUnread()
  }

  // The composer sizes itself to its text, squeezing the list. While
  // following, keep the newest message in view: pinBottom's scrollHeight read
  // forces the layout that includes the composer's new height. Run from the
  // change handler, after the editor has drawn the change, and here at mount
  // and when a channel switch loads a draft that differs from the text before.
  const followComposer = () => {
    const list = listRef.current
    if (!list || !scrollRef.current.follow) return
    pinBottom(list, scrollRef.current)
    setScrolledUp(false)
    setNewBelow(false)
  }
  useLayoutEffect(() => {
    const draft = getDraft(channelKey)?.text || ''
    if (draft === textRef.current) return
    textRef.current = draft
    followComposer()
  }, [channelKey])

  // Close the emoji picker on outside click
  useEffect(() => {
    if (!showEmoji) return
    const close = (e) => {
      if (emojiRef.current && !emojiRef.current.contains(e.target)) setShowEmoji(false)
    }
    document.addEventListener('mousedown', close)
    return () => document.removeEventListener('mousedown', close)
  }, [showEmoji])

  // Close the message context menu on outside click.
  useEffect(() => {
    if (!msgMenu) return
    const close = (e) => {
      if (msgMenuRef.current && !msgMenuRef.current.contains(e.target)) setMsgMenu(null)
    }
    document.addEventListener('mousedown', close)
    return () => document.removeEventListener('mousedown', close)
  }, [msgMenu])

  // Close the reaction emoji picker on outside click.
  useEffect(() => {
    if (!reactPicker) return
    const close = (e) => {
      if (reactPickerRef.current && !reactPickerRef.current.contains(e.target)) setReactPicker(null)
    }
    document.addEventListener('mousedown', close)
    return () => document.removeEventListener('mousedown', close)
  }, [reactPicker])

  // Release object URLs for any attachments still pending on unmount. The
  // cleanup reads a ref because a closure would only see the mount-time list.
  const attachmentsRef = useRef(attachments)
  useEffect(() => {
    attachmentsRef.current = attachments
  }, [attachments])
  useEffect(() => () => attachmentsRef.current.forEach((a) => URL.revokeObjectURL(a.url)), [])

  // Escape closes the delete-confirmation dialog while it's open.
  useEffect(() => {
    if (pendingDelete == null) return
    const onKey = (e) => {
      if (e.key === 'Escape') setPendingDelete(null)
    }
    document.addEventListener('keydown', onKey)
    return () => document.removeEventListener('keydown', onKey)
  }, [pendingDelete])

  // Ctrl+F opens the search bar (or reselects the query when it's already up),
  // replacing the browser's own find — its highlights would cover the whole
  // window, not just the message list.
  useEffect(() => {
    const onKey = (e) => {
      if (e.key !== 'f' || !(e.ctrlKey || e.metaKey) || e.altKey || e.shiftKey) return
      e.preventDefault()
      setSearch((s) => s ?? '')
      searchRef.current?.select() // no-op on first open; autoFocus handles that
    }
    window.addEventListener('keydown', onKey)
    return () => window.removeEventListener('keydown', onKey)
  }, [])

  const matches = useMemo(() => {
    const q = search?.trim().toLowerCase()
    if (!q) return []
    return feed
      .filter(
        (e) =>
          e.type === 'message' &&
          (e.text?.toLowerCase().includes(q) || e.poll?.question.toLowerCase().includes(q))
      )
      .map((e) => e.id)
  }, [feed, search])

  // Messages arriving (or ageing out) can shrink the list under a held index.
  const currentIndex = matches.length ? matchIndex % matches.length : 0
  const currentMatch = matches[currentIndex]

  const stepMatch = (delta) => {
    if (matches.length) setMatchIndex((i) => (i + delta + matches.length) % matches.length)
  }

  const closeSearch = () => {
    setSearch(null)
    setMatchIndex(0)
    composerRef.current?.focus()
  }

  // Queue files on the composer (picker, paste, or drop). Anything over the
  // server's upload limits is turned away here with a toast, before any bytes
  // are sent. Every way in comes through here, so a waiting poll, which a
  // message cannot carry files with, turns them all away.
  const addFiles = (files) => {
    if (!files.length) return
    // The poll dialog counts too: a poll saved from it would join the files.
    if (pendingPoll || pollDialog) {
      onError?.(
        pendingPoll
          ? "A poll can't be sent with files. Remove the poll to attach."
          : 'Finish or cancel the poll before attaching files.'
      )
      return
    }
    const { accepted, rejected } = fitAttachments(attachments, files)
    if (rejected.length === 1) {
      onError?.(`Couldn't attach file: ${rejected[0].reason}`)
    } else if (rejected.length > 1) {
      onError?.(`${rejected.length} files weren't attached. ${rejected[0].reason}`)
    }
    if (!accepted.length) return
    setAttachments((prev) => [
      ...prev,
      ...accepted.map((file) => ({
        id: crypto.randomUUID(),
        file,
        name: file.name,
        kind: attachmentKind(file),
        url: URL.createObjectURL(file),
        public: false,
        description: ''
      }))
    ])
  }

  const handleFiles = (e) => {
    addFiles(Array.from(e.target.files || []))
    e.target.value = ''
  }

  // Save a message attachment through the main process's save dialog.
  const downloadAttachment = async (a) => {
    const result = await window.electron.ipcRenderer
      .invoke('download-file', { url: a.url, filename: a.name })
      .catch((err) => ({ ok: false, error: err.message }))
    if (!result?.ok && !result?.canceled) {
      onError?.(`Failed to download ${a.name}: ${result?.error || 'unknown error'}`)
    }
  }

  const removeAttachment = (id) => {
    if (id === editingAttachmentId) setEditingAttachmentId(null)
    setAttachments((prev) => {
      const target = prev.find((a) => a.id === id)
      if (target) URL.revokeObjectURL(target.url)
      return prev.filter((a) => a.id !== id)
    })
  }

  // A pending attachment's name, description or visibility, from its dialog.
  const updateAttachment = (id, patch) => {
    setAttachments((prev) => prev.map((a) => (a.id === id ? { ...a, ...patch } : a)))
  }

  // The strip's order is the order the files are sent in.
  const reorderAttachments = (nextList) => {
    setAttachments(nextList)
  }

  // Focus goes back to the pencil of the tile the dialog was opened for, or to
  // the message box when that tile is gone.
  const closeAttachmentEditor = () => {
    const id = editingAttachmentId
    setEditingAttachmentId(null)
    if (!attachmentStripRef.current?.focusEdit(id)) composerRef.current?.focus()
  }

  const insertEmoji = (emoji) => {
    composerRef.current?.focus()
    composerRef.current?.insertText(emoji)
  }

  // The waiting poll's duration as its card says it ("24 h").
  const pollDurationLabel = pendingPoll
    ? ((limitsOfPolls &&
        durationChoices(limitsOfPolls).find((c) => c.ms === pendingPoll.durationMs)?.label) ??
      durationWords(pendingPoll.durationMs))
    : ''

  // The poll dialog closes back to the message box, where the poll now waits.
  const closePollDialog = () => {
    setPollDialog(null)
    composerRef.current?.focus()
  }

  const removePoll = () => {
    clearPendingPoll(channelKey)
    composerRef.current?.focus()
  }

  // Images pasted into the composer become attachments.
  const handlePasteFiles = (blobs) => {
    addFiles(
      blobs.map((blob) => {
        const ext = blob.type.split('/')[1] || 'png'
        return new File([blob], `pasted-image-${Date.now()}.${ext}`, { type: blob.type })
      })
    )
  }

  // Pasted text too long for one message is attached as a file instead.
  const handlePasteLongText = (text) => {
    if (pendingPoll) {
      onError?.("That text is too long for one message, and a poll can't carry it as a file.")
      return
    }
    addFiles([new File([text], 'message.txt', { type: 'text/plain' })])
  }

  // The channel shown now, for a poll send that finishes after a switch.
  const channelKeyRef = useRef(channelKey)
  useLayoutEffect(() => {
    channelKeyRef.current = channelKey
  }, [channelKey])

  // A poll and the text with it. The composer holds both until the server has
  // taken them: a refused send (toasted by Main) leaves them as they were to
  // fix and send again, kept by their stores even if a tab switch has
  // unmounted this panel meanwhile. Once sent, each is cleared only if it is
  // still what was sent, so anything typed or chosen meanwhile stays.
  const sendPoll = async (wire, poll) => {
    const sentKey = channelKey
    const reply = replyTo
    setPendingPollSending(poll, true)
    let sent = false
    try {
      sent = await onSend?.(wire, [], reply?.id, draftToWire(poll))
    } finally {
      setPendingPollSending(poll, false)
    }
    if (!sent) return
    // Through the store, so a panel remounted on the channel meanwhile sees it
    // go too; a poll saved in its place stays.
    forgetPendingPoll(poll)
    const editor = composerRef.current
    if (channelKeyRef.current === sentKey && editor) {
      if (editor.getWire().trim() === wire) {
        editor.clear()
        clearDraft(sentKey)
      }
      if (reply && getDraft(sentKey)?.replyToId === reply.id) setDraftReply(sentKey, null)
      setReplyTo((current) => (reply && current?.id === reply.id ? null : current))
    } else if ((getDraft(sentKey)?.text ?? '').trim() === wire) {
      clearDraft(sentKey)
    }
  }

  // Enter in the composer. It never makes a new line, so the key is always taken.
  const handleSend = () => {
    const editor = composerRef.current
    if (disabled || !editor) return true
    if (editor.isBlank() && !attachments.length && !pendingPoll) return true
    // One poll send at a time; Enter again would send it twice.
    if (sendingPoll) return true
    const wire = editor.getWire().trim()
    // The server would reject it, and the box is cleared before that answer
    // comes back, so the text would be lost.
    const tooLong = messageTooLong(wire, messageCharLimit())
    if (tooLong) {
      onError?.(tooLong)
      return true
    }
    // From a window short of the present, Main goes back to it first; the view
    // follows once it is there, so the message is seen landing.
    if (!feedWindow.atLatest) {
      scrollRef.current.returning = true
      scrollRef.current.returningStarted = false
    }
    if (pendingPoll) {
      setShowEmoji(false)
      sendPoll(wire, pendingPoll)
      return true
    }
    onSend?.(wire, attachments, replyTo?.id)
    editor.clear()
    clearDraft(channelKey)
    setAttachments([])
    setEditingAttachmentId(null)
    setReplyTo(null)
    setShowEmoji(false)
    return true
  }

  // Escape drops the pending reply (an open mention popup takes Escape first).
  const dropReply = () => {
    if (!replyTo) return false
    chooseReply(null)
    return true
  }

  // Up-arrow in an empty composer jumps straight to editing your own most
  // recent message (matching Discord/Slack). Only fires when the last message
  // in the feed is ours, so we never steal caret navigation from a draft.
  const editLastMessage = () => {
    if (attachments.length || pendingPoll || disabled) return false
    const last = [...feed].reverse().find((entry) => entry.type === 'message')
    if (!last || selfId == null || last.authorId !== selfId || last.kind !== 'default') return false
    setEditingId(last.id)
    return true
  }

  const handleDragEnter = (e) => {
    e.preventDefault()
    if (disabled) return
    dragCounterRef.current++
    if (e.dataTransfer.types.includes('Files')) setDragging(true)
  }

  const handleDragLeave = (e) => {
    e.preventDefault()
    dragCounterRef.current--
    if (dragCounterRef.current === 0) setDragging(false)
  }

  const handleDragOver = (e) => {
    e.preventDefault()
  }

  const handleDrop = (e) => {
    e.preventDefault()
    dragCounterRef.current = 0
    setDragging(false)
    if (disabled) return
    const files = Array.from(e.dataTransfer.files)
    if (!files.length) return
    addFiles(files)
  }

  // The roster by id, the first entry winning as a search from the front would.
  const clientById = useMemo(() => {
    const byId = new Map()
    for (const c of clients || []) if (!byId.has(c.id)) byId.set(c.id, c)
    return byId
  }, [clients])

  // The message author's roster entry, or undefined if they've since left — in
  // which case their name/avatar stay inert (no summary link, no menu).
  const resolveClient = (entry) => clientById.get(entry.authorId)

  const resolveName = (entry) => resolveClient(entry)?.name || entry.author || 'Unknown'

  // The roster as last seen with different names: a mute, a move or a status
  // change replaces `clients` without renaming anyone.
  const [namedClients, setNamedClients] = useState(clients)
  if (namedClients !== clients && !sameNames(namedClients, clients)) setNamedClients(clients)

  // Stable while no name changes, so the memoized MessageText and the rows
  // only redraw when a name they show can. Snowflake ids compare as strings —
  // the token regex captures a string while roster ids may be numbers.
  const resolveMention = useMemo(
    () => (id) => namedClients?.find((c) => String(c.id) === id)?.name,
    [namedClients]
  )

  const lookupClient = useMemo(() => clientLookup(clients), [clients])

  // The sentence a call, activity or poll message or a poke reads as, from the
  // viewer's side. A reply's copy of a poll never carries the poll: its
  // question comes from the feed when the poll is loaded.
  const kindLabel = (entry) => {
    if (isPollMessage(entry)) return pollLabel(entry.poll ?? feedMessage(feed, entry.id)?.poll)
    if (isCallMessage(entry)) return callMessageLabel(entry, resolveName(entry))
    if (isActivityMessage(entry)) {
      const isOwn = selfId != null && entry.authorId === selfId
      return activityMessageLabel(entry, resolveName(entry), { isOwn })
    }
    if (entry.kind !== 'poke') return null
    if (selfId != null && entry.authorId === selfId) {
      return pokeTargetName ? `You poked ${pokeTargetName}` : 'You poked'
    }
    return `${resolveName(entry)} poked you`
  }

  // Start replying to a message; the composer takes focus so typing can carry on
  // from wherever the user was reading.
  const startReply = (entry) => {
    chooseReply(entry)
    composerRef.current?.focus()
  }

  // Jump to a reply's target. Only works for messages already loaded into the
  // feed — nothing is fetched on demand, so a reply to something far up a long
  // history just doesn't move.
  // ponytail: no fetch-and-scroll; add it if replies to old messages get common.
  const jumpToMessage = (id) => {
    const el = listRef.current?.querySelector(`[data-mid="${CSS.escape(String(id))}"]`)
    if (!el) return
    el.scrollIntoView({ behavior: 'smooth', block: 'center' })
    // Restart the flash if the same message is jumped to twice in a row.
    el.classList.remove('chat-message-flash')
    void el.offsetWidth
    el.classList.add('chat-message-flash')
  }

  // The unread bar's jump: the divider lands 30 % down the view, so the unread
  // messages fill what is below it. The view stops following the newest
  // message, or a live one arriving mid-scroll would pull it back down.
  const jumpToUnread = () => {
    const el = listRef.current
    if (unreadStartsAboveRows) {
      // Not held: the messages around the cursor replace the window.
      if (feedWindow.loading !== 'jump') onJumpToUnread?.(unreadAfterId)
      composerRef.current?.focus()
      return
    }
    if (!el || !unreadDividerIn(el)) return
    land(
      el,
      scrollRef.current,
      { messageId: unreadAfterId, mode: 'unread', replaced: false },
      msgAnim
    )
    setScrolledUp(el.scrollHeight - el.scrollTop - el.clientHeight > PILL_SLACK_PX)
    noteUnread()
    composerRef.current?.focus()
  }

  // The pill: back to the newest message. In a window short of the present its
  // newest page is loaded first, reading "Loading…" until it is in.
  const returning = !feedWindow.atLatest && feedWindow.loading === 'latest'
  const pillNew = newBelow || feedWindow.missedLive
  const jumpToLatest = () => {
    const el = listRef.current
    if (!el) return
    if (!returning) {
      if (feedWindow.atLatest) {
        el.scrollTo({ top: el.scrollHeight, behavior: msgAnim ? 'smooth' : 'auto' })
      } else {
        scrollRef.current.returning = true
        scrollRef.current.returningStarted = false
        onJumpToPresent?.()
      }
      setNewBelow(false)
    }
    composerRef.current?.focus()
  }

  const dismissUnread = () => {
    onDismissUnread?.()
    composerRef.current?.focus()
  }

  // Bring the active search hit into view as the query or selection changes.
  useEffect(() => {
    if (currentMatch != null) jumpToMessage(currentMatch)
  }, [currentMatch])

  // One shared context menu for the whole feed (only one can be open at a time),
  // opened by right-clicking any message's author name or avatar. Same menu the
  // sidebar roster shows, minus the voice-only volume control.
  const clientActions = useClientActions()
  const { menu: authorMenu, openMenu: openAuthorMenu } = useClientMenu(clientActions)

  // Nothing to show yet: the first page is on its way, or it failed.
  const firstLoad =
    !feedPresence.length &&
    (feedWindow.loading === 'latest' ||
      feedWindow.loading === 'jump' ||
      feedWindow.error === 'latest')

  const confirmDelete = () => {
    const target = pendingDelete
    setPendingDelete(null)
    if (target == null) return
    if (target.kind === 'file') {
      onDeleteFile?.(target.messageId, target.fileId)
      return
    }
    // A refusal is toasted where the request is made.
    if (target.kind === 'removeOption') {
      onPoll?.(target.messageId, 'remove', { answerId: target.answerId })?.catch(() => {})
      return
    }
    if (target.kind === 'closePoll') {
      onPoll?.(target.messageId, 'close')?.catch(() => {})
      return
    }
    if (editingId === target.id) setEditingId(null)
    onDeleteMessage?.(target.id)
  }

  // What the rows call, kept to one identity for the panel's life.
  const rowHandlers = useLatestHandlers({
    openMenu: setMsgMenu,
    pickReaction: setReactPicker,
    react: (id, emoji) => onReactMessage?.(id, emoji),
    loadReactors: (id, emoji, limit) => onLoadReactors?.(id, emoji, limit),
    reply: startReply,
    jumpTo: jumpToMessage,
    // The server would reject it, so the editor stays open with the text
    // rather than closing on a failed edit.
    saveEdit: (id, content) => {
      const tooLong = messageTooLong(content, messageCharLimit())
      if (tooLong) {
        onError?.(tooLong)
        return
      }
      onEditMessage?.(id, content)
      setEditingId(null)
    },
    cancelEdit: () => setEditingId(null),
    viewImage: setViewerImage,
    viewFile: setViewerFile,
    download: downloadAttachment,
    authorMenu: (e, authorId) =>
      openAuthorMenu(e, clientById.get(authorId), {
        isSelf: authorId === selfId,
        rosterMode: true
      }),
    showAuthor: (authorId) => clientActions.onShowClientSummary?.(authorId),
    joinRoom: (roomId) => onJoinRoom(roomId),
    watchTogether: (videoId, title) => onWatchTogether(videoId, title),
    poll: (messageId, action, payload) =>
      onPoll ? onPoll(messageId, action, payload) : Promise.reject(new Error('Polls are off')),
    // Removing an added option asks first, in the delete confirmation's dialog.
    confirmPoll: setPendingDelete
  })
  const joinRoom = onJoinRoom ? rowHandlers.joinRoom : undefined
  const utcOffset = new Date().getTimezoneOffset()
  const watchTogether = watchTogetherShown ? rowHandlers.watchTogether : undefined

  return (
    <div
      className="chat-panel"
      onDragEnter={handleDragEnter}
      onDragLeave={handleDragLeave}
      onDragOver={handleDragOver}
      onDrop={handleDrop}
    >
      {authorMenu}
      {dragging && (
        <div className="chat-drop-overlay">
          <div className="chat-drop-overlay-inner">
            {pendingPoll ? "A poll can't be sent with files" : 'Drop files to attach'}
          </div>
        </div>
      )}
      {search !== null && (
        <div className="chat-search-bar">
          <IconSearch size={14} className="chat-search-icon" />
          <input
            ref={searchRef}
            className="chat-search-input"
            autoFocus
            placeholder="Search messages"
            value={search}
            onChange={(e) => {
              setSearch(e.target.value)
              setMatchIndex(0)
            }}
            onKeyDown={(e) => {
              if (e.key === 'Escape') {
                e.preventDefault()
                closeSearch()
              } else if (e.key === 'Enter') {
                e.preventDefault()
                stepMatch(e.shiftKey ? -1 : 1)
              }
            }}
          />
          <span className="chat-search-count">
            {search.trim() ? `${matches.length ? currentIndex + 1 : 0}/${matches.length}` : ''}
          </span>
          <button
            type="button"
            className="chat-search-btn"
            data-tooltip="Previous match (Shift+Enter)"
            aria-label="Previous match (Shift+Enter)"
            disabled={!matches.length}
            onClick={() => stepMatch(-1)}
          >
            <IconChevronUp size={14} />
          </button>
          <button
            type="button"
            className="chat-search-btn"
            data-tooltip="Next match (Enter)"
            aria-label="Next match (Enter)"
            disabled={!matches.length}
            onClick={() => stepMatch(1)}
          >
            <IconChevronDown size={14} />
          </button>
          <button
            type="button"
            className="chat-search-btn"
            data-tooltip="Close search (Esc)"
            aria-label="Close search (Esc)"
            onClick={closeSearch}
          >
            <IconX size={14} />
          </button>
        </div>
      )}
      <div
        className={`chat-messages${compact ? ' compact' : ''}`}
        ref={listRef}
        onScroll={handleScroll}
      >
        {/* No height of its own, so the bar coming and going never moves the list. */}
        <div className="chat-unread-bar-slot">
          <AnimatePresence>
            {unreadBarShown && (
              <motion.div key="unread-bar" {...unreadBarMotion(overlayAnim)}>
                <div className="chat-unread-bar">
                  <button
                    type="button"
                    className="chat-unread-bar-jump"
                    onClick={jumpToUnread}
                    aria-busy={feedWindow.loading === 'jump'}
                  >
                    <IconArrowUp size={14} stroke={2.5} aria-hidden="true" />
                    New messages above
                  </button>
                  <button type="button" className="chat-unread-bar-dismiss" onClick={dismissUnread}>
                    Mark as read
                  </button>
                </div>
              </motion.div>
            )}
          </AnimatePresence>
        </div>
        {firstLoad ? (
          <ChatFeedFirstLoad history={feedWindow} onRetry={onRetry} />
        ) : (
          <ChatFeedEdge
            side="older"
            history={feedWindow}
            channelInfo={channelInfo}
            empty={!feedPresence.length}
            onRetry={onRetry}
          />
        )}
        {feedPresence.map(({ item: entry, status }, i) => {
          const prev = feedPresence[i - 1]?.item
          const dayLabel =
            entry.ts &&
            (!prev ||
              !prev.ts ||
              new Date(prev.ts).toDateString() !== new Date(entry.ts).toDateString())
              ? formatDateLabel(entry.ts)
              : null

          if (entry.type === 'system') {
            return <MessageRow key={entry.id} entry={entry} status={status} dayLabel={dayLabel} />
          }
          // Group consecutive messages from the same author (within a short
          // window, and not split by a system notice, day divider or the "New"
          // divider): only the first shows the avatar + author + time; the
          // rest are bare lines.
          // A reply always starts its own group: its preview line needs the
          // header above it to make sense.
          // Call and activity messages are real messages (reactions, replies)
          // drawn without an author header, so they neither join nor start a group.
          const callEntry = isCallMessage(entry) || isActivityMessage(entry)
          const grouped =
            !compact &&
            dayLabel == null &&
            entry.id !== unreadDividerId &&
            !entry.replyTo &&
            !callEntry &&
            prev &&
            prev.type === 'message' &&
            !isCallMessage(prev) &&
            !isActivityMessage(prev) &&
            prev.authorId === entry.authorId &&
            entry.ts - prev.ts < GROUP_WINDOW_MS
          const author = resolveClient(entry)
          const replied = entry.replyTo?.message
          const activity = entry.kind === 'activity'
          return (
            <MessageRow
              key={entry.id}
              entry={entry}
              status={status}
              dayLabel={dayLabel}
              grouped={grouped}
              unreadDivider={entry.id === unreadDividerId}
              searchMatch={entry.id === currentMatch}
              isEditing={editingId === entry.id}
              authorKnown={!!author}
              authorName={resolveName(entry)}
              authorAvatar={author?.avatar}
              replyAuthorName={replied ? resolveName(replied) : undefined}
              replyText={
                replied ? previewText(replied, resolveMention, kindLabel(replied)) : undefined
              }
              kindText={callEntry || entry.kind === 'poke' ? kindLabel(entry) : undefined}
              room={activity ? findRoom(channelRooms, entry.activity?.room_id) : undefined}
              hasTab={activity ? !!roomTabs?.has(entry.activity?.room_id) : undefined}
              lookup={activity || isPollMessage(entry) ? lookupClient : undefined}
              editClients={editingId === entry.id ? clients : undefined}
              resolveMention={resolveMention}
              selfId={selfId}
              disabled={disabled}
              canModerate={canModerate}
              msgAnim={msgAnim}
              activityAccess={activityAccess}
              onJoinRoom={joinRoom}
              onWatchTogether={watchTogether}
              handlers={rowHandlers}
              utcOffset={utcOffset}
            />
          )
        })}
        {!feedWindow.atLatest && (
          <ChatFeedEdge side="newer" history={feedWindow} onRetry={onRetry} />
        )}
        <AnimatePresence>
          {(scrolledUp || !feedWindow.atLatest) && !firstLoad && (
            <motion.button
              key="jump-pill"
              type="button"
              className={`chat-jump-pill${pillNew ? ' has-new' : ''}`}
              aria-busy={returning}
              onClick={jumpToLatest}
              {...pillMotion(overlayAnim, returning)}
            >
              <IconArrowDown size={14} stroke={2.5} aria-hidden="true" />
              {returning ? 'Loading…' : pillNew ? 'New messages' : 'Jump to latest'}
            </motion.button>
          )}
        </AnimatePresence>
      </div>

      {replyTo && (
        <div className="chat-replying-bar">
          <IconArrowBackUp size={14} className="chat-reply-icon" />
          <span className="chat-replying-text">
            Replying to <strong>{resolveName(replyTo)}</strong>
          </span>
          <button
            type="button"
            className="chat-replying-cancel"
            data-tooltip="Cancel reply (Esc)"
            aria-label="Cancel reply (Esc)"
            onClick={() => chooseReply(null)}
          >
            <IconX size={14} />
          </button>
        </div>
      )}

      <AnimatePresence>
        {typingUsers.length > 0 && (
          <motion.div
            className="chat-typing-indicator"
            {...(overlayAnim
              ? {
                  initial: { opacity: 0, y: 4 },
                  animate: { opacity: 1, y: 0 },
                  exit: { opacity: 0, y: 4 },
                  transition: { duration: 0.15, ease: 'easeOut' }
                }
              : { initial: false })}
          >
            <span className="chat-typing-dots" aria-hidden="true">
              <span />
              <span />
              <span />
            </span>
            <span className="chat-typing-text">{formatTyping(typingUsers)}</span>
          </motion.div>
        )}
      </AnimatePresence>

      <div className="chat-composer">
        <div className="chat-input-bar">
          <ComposerPoll
            draft={pendingPoll}
            durationLabel={pollDurationLabel}
            sending={sendingPoll}
            onEdit={() => setPollDialog('edit')}
            onRemove={removePoll}
          />
          <ComposerAttachments
            ref={attachmentStripRef}
            attachments={attachments}
            onEdit={setEditingAttachmentId}
            onRemove={removeAttachment}
            onReorder={reorderAttachments}
            onFocusEditor={() => composerRef.current?.focus()}
          />
          <div className="chat-input-row">
            <input
              ref={fileInputRef}
              type="file"
              multiple
              style={{ display: 'none' }}
              onChange={handleFiles}
              disabled={disabled}
            />
            <ComposerPlusMenu
              disabled={disabled}
              onAttach={() => fileInputRef.current?.click()}
              catalog={activityCatalog}
              rooms={channelRooms}
              roomTabs={roomTabs}
              access={activityAccess}
              nameOf={resolveMention}
              onStartActivity={onStartActivity}
              onJoinRoom={onJoinRoom}
              pollAccess={limitsOfPolls ? pollAccess : 'unsupported'}
              pollPending={!!pendingPoll}
              filesPending={attachments.length > 0}
              onPoll={() => {
                // The poll on its way can no longer change.
                if (!sendingPoll) setPollDialog(pendingPoll ? 'edit' : 'new')
              }}
            />
            <ComposerEditor
              // A channel switch remounts it on that channel's draft.
              key={channelKey}
              ref={composerRef}
              initialWire={getDraft(channelKey)?.text || ''}
              placeholder={disabled ? 'Join a channel to chat' : 'Message...'}
              disabled={disabled}
              roster={clients}
              onChange={updateText}
              onEnter={handleSend}
              onArrowUpEmpty={editLastMessage}
              onEscape={dropReply}
              onPasteFiles={handlePasteFiles}
              onPasteLongText={handlePasteLongText}
              onMentionState={setMention}
            />
            <AnimatePresence>
              {mention && (
                <motion.div className="chat-mention-pop" {...menuPop(overlayAnim)}>
                  <MentionList
                    matches={mention.matches}
                    index={mention.index}
                    onPick={mention.pick}
                    onHover={mention.setIndex}
                  />
                </motion.div>
              )}
            </AnimatePresence>
            <div className="chat-emoji-wrapper" ref={emojiRef}>
              <button
                type="button"
                className="chat-icon-btn"
                aria-label="Emoji"
                onClick={() => setShowEmoji((prev) => !prev)}
                disabled={disabled}
              >
                <IconMoodSmile size={20} />
              </button>
              <AnimatePresence>
                {showEmoji && (
                  <motion.div className="chat-emoji-pop" {...menuPop(overlayAnim)}>
                    <EmojiPicker onSelect={insertEmoji} />
                  </motion.div>
                )}
              </AnimatePresence>
            </div>
          </div>
        </div>
        {callAction && (
          <button
            type="button"
            className={`chat-call-btn ${callAction.state}`}
            aria-label={callAction.title}
            disabled={callAction.disabled}
            onClick={callAction.onClick}
          >
            {callAction.state === 'leave' ? (
              <IconPhoneOff size={20} stroke={2} />
            ) : (
              <IconPhoneCall size={20} stroke={2} />
            )}
          </button>
        )}
      </div>

      {msgMenu && (
        <div
          className="client-context-menu chat-message-menu"
          ref={msgMenuRef}
          style={msgMenuStyle}
        >
          {msgMenu.entry && (
            <button
              type="button"
              className="client-context-menu-item"
              onClick={() => {
                startReply(msgMenu.entry)
                setMsgMenu(null)
              }}
            >
              <IconArrowBackUp size={16} />
              Reply
            </button>
          )}
          {msgMenu.entry && (msgMenu.text || msgMenu.imageUrl) && (
            <div className="client-context-menu-divider" aria-hidden="true" />
          )}
          {msgMenu.text && (
            <button
              type="button"
              className="client-context-menu-item"
              onClick={() => {
                navigator.clipboard.writeText(msgMenu.text)
                setMsgMenu(null)
              }}
            >
              <IconCopy size={16} />
              Copy Message
            </button>
          )}
          {msgMenu.imageUrl && (
            <button
              type="button"
              className="client-context-menu-item"
              onClick={() => {
                copyImageToClipboard(msgMenu.imageUrl)
                setMsgMenu(null)
              }}
            >
              <IconPhoto size={16} />
              Copy Image
            </button>
          )}
          {(msgMenu.canEdit || msgMenu.canDelete || msgMenu.closePoll) && (
            <>
              {(msgMenu.entry || msgMenu.text || msgMenu.imageUrl) && (
                <div className="client-context-menu-divider" aria-hidden="true" />
              )}
              {msgMenu.closePoll && (
                <button
                  type="button"
                  className="client-context-menu-item"
                  onClick={() => {
                    setPendingDelete({ kind: 'closePoll', messageId: msgMenu.id })
                    setMsgMenu(null)
                  }}
                >
                  <IconClockStop size={16} />
                  Close Poll
                </button>
              )}
              {msgMenu.canEdit && (
                <button
                  type="button"
                  className="client-context-menu-item"
                  onClick={() => {
                    setEditingId(msgMenu.id)
                    setMsgMenu(null)
                  }}
                >
                  <IconPencil size={16} />
                  Edit Message
                </button>
              )}
              {msgMenu.canDelete && (
                <button
                  type="button"
                  className="client-context-menu-item danger"
                  onClick={() => {
                    setPendingDelete({ kind: 'message', id: msgMenu.id })
                    setMsgMenu(null)
                  }}
                >
                  <IconTrash size={16} />
                  Delete Message
                </button>
              )}
            </>
          )}
          {msgMenu.attachment && (msgMenu.attachment.publicUrl || msgMenu.attachment.canManage) && (
            <>
              {(msgMenu.entry ||
                msgMenu.text ||
                msgMenu.imageUrl ||
                msgMenu.canEdit ||
                msgMenu.canDelete) && (
                <div className="client-context-menu-divider" aria-hidden="true" />
              )}
              {msgMenu.attachment.publicUrl && (
                <button
                  type="button"
                  className="client-context-menu-item"
                  onClick={() => {
                    onCopyLink?.(msgMenu.attachment.publicUrl)
                    setMsgMenu(null)
                  }}
                >
                  <IconLink size={16} />
                  Copy Link
                </button>
              )}
              {msgMenu.attachment.canManage && (
                <>
                  <button
                    type="button"
                    className="client-context-menu-item"
                    onClick={() => {
                      onSetFilePublic?.(
                        msgMenu.id,
                        msgMenu.attachment.id,
                        !msgMenu.attachment.publicUrl
                      )
                      setMsgMenu(null)
                    }}
                  >
                    {msgMenu.attachment.publicUrl ? (
                      <IconLock size={16} />
                    ) : (
                      <IconWorld size={16} />
                    )}
                    {msgMenu.attachment.publicUrl ? 'Make Private' : 'Make Public'}
                  </button>
                  <button
                    type="button"
                    className="client-context-menu-item danger"
                    onClick={() => {
                      setPendingDelete({
                        kind: 'file',
                        messageId: msgMenu.id,
                        fileId: msgMenu.attachment.id,
                        name: msgMenu.attachment.name
                      })
                      setMsgMenu(null)
                    }}
                  >
                    <IconTrash size={16} />
                    Delete File
                  </button>
                </>
              )}
            </>
          )}
        </div>
      )}

      <AnimatePresence>
        {reactPicker && (
          <motion.div
            className="chat-react-pop"
            ref={reactPickerRef}
            style={{
              // Keep the 320x360 picker on screen. The picker hangs to the left
              // of the button it opens from; vertically it flips above when
              // there's no room below, and clamps to the edge when it fits
              // neither way - a reaction on one of the first messages in the
              // channel would otherwise run off the top of the window.
              left: Math.max(8, Math.min(reactPicker.x - 320, window.innerWidth - 328)),
              top: fitMenuAxis(reactPicker.y, 360, reactPicker.y, window.innerHeight)
            }}
            {...menuPop(overlayAnim)}
          >
            <EmojiPicker
              onSelect={(emoji) => {
                onReactMessage?.(reactPicker.id, emoji)
                setReactPicker(null)
              }}
            />
          </motion.div>
        )}
      </AnimatePresence>

      <AnimatePresence>
        {viewerImage && (
          <ImageViewer
            src={viewerImage.url}
            name={viewerImage.name}
            items={viewerItems ?? undefined}
            startKey={viewerImage.key}
            onClose={() => setViewerImage(null)}
          />
        )}
      </AnimatePresence>

      <AnimatePresence>
        {viewerFile && (
          <FileViewer
            key={viewerFile.url}
            src={viewerFile.url}
            name={viewerFile.name}
            size={viewerFile.size}
            kind={previewKind(viewerFile.name, viewerFile.contentType)}
            onClose={() => setViewerFile(null)}
            onDownload={() => downloadAttachment(viewerFile)}
          />
        )}
      </AnimatePresence>

      <AnimatePresence>
        {editingAttachment && (
          <AttachmentEditModal
            key={editingAttachment.id}
            attachment={editingAttachment}
            onSave={updateAttachment}
            onClose={closeAttachmentEditor}
          />
        )}
      </AnimatePresence>

      <AnimatePresence>
        {pollDialog && limitsOfPolls && (
          <PollCreateModal
            key="poll-dialog"
            initial={pollDialog === 'edit' ? pendingPoll : null}
            limits={limitsOfPolls}
            onSave={(poll) => setPendingPoll(channelKey, poll)}
            onClose={closePollDialog}
          />
        )}
      </AnimatePresence>

      <AnimatePresence>
        {pendingDelete != null && (
          <motion.div
            className="chat-confirm-overlay"
            onClick={() => setPendingDelete(null)}
            role="presentation"
            {...scrimFade(overlayAnim)}
          >
            <motion.div
              className="chat-confirm-modal"
              role="dialog"
              aria-modal="true"
              aria-label={
                pendingDelete.kind === 'file'
                  ? 'Delete file'
                  : pendingDelete.kind === 'removeOption'
                    ? 'Remove option'
                    : pendingDelete.kind === 'closePoll'
                      ? 'Close poll'
                      : 'Delete message'
              }
              aria-describedby={confirmBodyId}
              onClick={(e) => e.stopPropagation()}
              {...overlayPop(overlayAnim)}
            >
              <div className="chat-confirm-body" id={confirmBodyId}>
                {pendingDelete.kind === 'file' ? (
                  `Are you sure you want to delete ${pendingDelete.name}? This cannot be undone.`
                ) : pendingDelete.kind === 'removeOption' ? (
                  <>
                    {removeOptionPrompt(pendingDelete.count).before}{' '}
                    <strong className="chat-confirm-subject">“{pendingDelete.text}”</strong>
                    {removeOptionPrompt(pendingDelete.count).after}
                  </>
                ) : pendingDelete.kind === 'closePoll' ? (
                  CLOSE_POLL_PROMPT
                ) : (
                  'Are you sure you want to delete this message? This cannot be undone.'
                )}
              </div>
              <div className="chat-confirm-footer">
                <button
                  type="button"
                  className="chat-confirm-btn secondary"
                  onClick={() => setPendingDelete(null)}
                >
                  Cancel
                </button>
                <button
                  type="button"
                  className="chat-confirm-btn danger"
                  onClick={confirmDelete}
                  autoFocus
                >
                  {pendingDelete.kind === 'removeOption'
                    ? 'Remove'
                    : pendingDelete.kind === 'closePoll'
                      ? 'Close Poll'
                      : 'Delete'}
                </button>
              </div>
            </motion.div>
          </motion.div>
        )}
      </AnimatePresence>
    </div>
  )
}

export default ChatPanel
