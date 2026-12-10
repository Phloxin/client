import { useEffect, useState } from 'react'
import './Popout.css'
import VideoGrid from '../components/VideoGrid'
import TitleBar from '../components/TitleBar'
import { resolveStreamFocus } from '../lib/streamView'
import { usePreviewWindow } from '../lib/useSelfPreviewWindow'

// The popped-out video window. It renders the same VideoGrid as the main app,
// but its data comes from the opener window's bridge (window.opener.__videoPopout)
// rather than from its own state. Because the popout is opened same-origin via
// window.open, it shares the opener's process and can read the live MediaStream
// objects directly — they never cross an IPC boundary. Everything the grid
// changes (focus, watching, per-stream audio, bandwidth roles) is routed back
// over the bridge to the opener, which owns the state and the media.
function Popout() {
  // Resolve the opener's bridge once; it lives for the window's lifetime.
  const [bridge] = useState(
    () => (typeof window !== 'undefined' ? window.opener?.__videoPopout : null) || null
  )

  const [data, setData] = useState(
    () =>
      bridge?.getData?.() || {
        streams: [],
        clients: [],
        selectedTileId: null,
        streamViewers: new Map(),
        streamAudio: {}
      }
  )

  // Closing this window does not unmount it, so the subscription also ends on
  // pagehide. Otherwise the opener keeps the closed window's listener, and with
  // it the window's whole heap and document, and calls into it on every
  // change: 1.6 MB and one detached document per pop-out opened and closed.
  useEffect(() => {
    if (!bridge) return
    const update = () => setData(bridge.getData())
    update()
    const unsubscribe = bridge.subscribe(update)
    window.addEventListener('pagehide', unsubscribe)
    return () => {
      window.removeEventListener('pagehide', unsubscribe)
      unsubscribe()
    }
  }, [bridge])

  // This window's focus and visibility go to the opener, which works out whether the sharer's
  // own screen tile is seen (a native share's preview pictures depend on it).
  const previewWindow = usePreviewWindow()
  useEffect(() => {
    bridge?.setPreviewWindow?.(previewWindow)
  }, [bridge, previewWindow])
  useEffect(() => {
    if (!bridge) return undefined
    const gone = () => bridge.setPreviewWindow?.(null)
    window.addEventListener('pagehide', gone)
    return () => {
      window.removeEventListener('pagehide', gone)
      gone()
    }
  }, [bridge])

  // Escape unfocuses the focused stream, as the main window's Escape cascade
  // does there. Bubble phase, so anything above it that claims the key (the
  // stream's right-click menu closing) wins; skipped while OS-fullscreen, where
  // Escape belongs to the browser, and when unfocusing would change nothing (a
  // sole stream or the only watched stream, always focused).
  useEffect(() => {
    if (!bridge) return
    const onKeyDown = (e) => {
      if (e.key !== 'Escape' || e.defaultPrevented || document.fullscreenElement) return
      const { canUnfocus } = resolveStreamFocus({
        streams: data.streams,
        selectedTileId: data.selectedTileId,
        watchedTileIds: data.watchedTileIds
      })
      if (!canUnfocus) return
      e.preventDefault()
      bridge.select(null)
    }
    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [bridge, data.streams, data.selectedTileId, data.watchedTileIds])

  if (!bridge) {
    return <div className="popout-empty">This window must be opened from the main app.</div>
  }

  return (
    <div className="popout-root">
      {/* Frameless window: bare min/max/close, no title or icon. */}
      <TitleBar controlsOnly />
      <VideoGrid
        streams={data.streams}
        clients={data.clients}
        selectedTileId={data.selectedTileId}
        onSelect={(tileId) => bridge.select(tileId)}
        streamAudio={data.streamAudio}
        onSetStreamAudio={(clientId, patch) => bridge.setStreamAudio(clientId, patch)}
        onSetStreamRoles={(payload) => bridge.setStreamRoles(payload)}
        watchedTileIds={data.watchedTileIds}
        onSetStreamWatched={(tileId, watched) => bridge.setStreamWatched(tileId, watched)}
        onStopSharing={bridge.shareControl?.stop}
        shareControl={bridge.shareControl}
        streamViewers={data.streamViewers}
        startDebugStats={bridge.startStreamDebugStats}
      />
    </div>
  )
}

export default Popout
