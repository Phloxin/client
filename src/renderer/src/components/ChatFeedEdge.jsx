/* eslint-disable react/prop-types -- The renderer does not use runtime PropTypes. */
import { useEffect, useState } from 'react'
import { IconDiamondsFilled, IconMessage2 } from '@tabler/icons-react'

// A first load that answers within this long never shows its loader at all.
const FIRST_LOAD_LOADER_DELAY_MS = 150

const EDGE_TEXT = {
  older: { loading: 'Loading older messages', failed: "Couldn't load older messages" },
  newer: { loading: 'Loading newer messages', failed: "Couldn't load newer messages" }
}

function LoadingDots() {
  return (
    <span className="chat-typing-dots" aria-hidden="true">
      <span />
      <span />
      <span />
    </span>
  )
}

// The top of a channel's history: who or what it is, and that nothing is older.
function BeginningMarker({ info, empty }) {
  const dm = info?.type === 'dm'
  const Fallback = dm ? IconMessage2 : IconDiamondsFilled
  const line = empty
    ? 'No messages yet. Say something to get it started.'
    : dm
      ? 'This is the beginning of your conversation.'
      : 'This is where the channel starts.'
  return (
    <>
      <span className="chat-feed-start-icon" aria-hidden="true">
        {info?.icon ? <img src={info.icon} alt="" /> : <Fallback size={26} />}
      </span>
      <div className="chat-feed-start-title">
        {dm ? info.name : `Beginning of ${info?.name ?? 'this channel'}`}
      </div>
      <div className="chat-feed-start-line">{line}</div>
      <div className="chat-feed-start-rule" />
    </>
  )
}

// One end of a chat's loaded history, 'older' at the top or 'newer' at the
// bottom: the channel's beginning, a page on its way, a page that failed (with
// Retry), or else an empty row of the loader's height, so a loader appearing
// moves nothing. One element throughout, so screen readers hear it change.
export default function ChatFeedEdge({ side, history, channelInfo, empty, onRetry }) {
  const atStart = side === 'older' && history.atStart
  let content = null
  if (atStart) {
    content = <BeginningMarker info={channelInfo} empty={empty} />
  } else if (history.loading === side) {
    content = (
      <>
        <LoadingDots />
        <span>{EDGE_TEXT[side].loading}</span>
      </>
    )
  } else if (history.error === side) {
    content = (
      <>
        <span className="chat-feed-edge-failed">{EDGE_TEXT[side].failed}</span>
        <button type="button" className="chat-feed-retry" onClick={() => onRetry?.(side)}>
          Retry
        </button>
      </>
    )
  }
  return (
    <div className={atStart ? 'chat-feed-start' : 'chat-feed-edge'} role="status">
      {content}
    </div>
  )
}

// Mounted when a first load starts, so every attempt waits before showing.
function DelayedLoader() {
  const [waited, setWaited] = useState(false)
  useEffect(() => {
    const timer = setTimeout(() => setWaited(true), FIRST_LOAD_LOADER_DELAY_MS)
    return () => clearTimeout(timer)
  }, [])
  if (!waited) return null
  return (
    <span className="chat-feed-first-load-row">
      <LoadingDots />
      <span>Loading messages</span>
    </span>
  )
}

// A chat with no rows yet: its first page on its way, or that page failed.
export function ChatFeedFirstLoad({ history, onRetry }) {
  const failed = history.error === 'latest' && !history.loading
  return (
    <div className="chat-feed-first-load" role="status">
      {failed ? (
        <>
          <span className="chat-feed-edge-failed">Couldn&apos;t load messages</span>
          <button type="button" className="chat-feed-retry-btn" onClick={() => onRetry?.('latest')}>
            Retry
          </button>
        </>
      ) : (
        <DelayedLoader />
      )}
    </div>
  )
}
