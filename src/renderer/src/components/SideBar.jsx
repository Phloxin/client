import { useState, useRef, useEffect, useCallback, useMemo } from 'react'
import { motion, AnimatePresence } from 'motion/react'
import { overlayPop, scrimFade } from '../lib/motionPresets'
import VoiceChannel from './VoiceChannel'
import ChannelDeleteDialog from './ChannelDeleteDialog'
import ClientIndicator from './ClientIndicator'
import ServerMenu from './ServerMenu'
import VoiceConnectionBar from './VoiceConnectionBar'
import { subscribeLiveStreams } from '../lib/soup'
import { useAnimationCategory, useSettings } from '../context/SettingsContext'
import { useVoiceSession } from '../context/VoiceSessionContext'
import { dmDisplayName } from '../lib/dm'
import { useAnimatedPresence, useBlockShift } from '../lib/animation'
import { keyboardEventToAccelerator, normalizeAccelerator } from '../../../shared/keybinds'
import SegmentedTabs from './SegmentedTabs'
import './SideBar.css'
import {
  IconSettings,
  IconHeadphones,
  IconHeadphonesOff,
  IconMicrophone,
  IconMicrophoneOff,
  IconScreenShare,
  IconScreenShareOff,
  IconVideo,
  IconVideoOff,
  IconX,
  IconFilter,
  IconSearch,
  IconCheck,
  IconUsersGroup
} from '@tabler/icons-react'
import { RoleIcon } from '../lib/roleIcon'

const MIN_WIDTH = 180
const MAX_WIDTH = 550
const DEFAULT_WIDTH = 240
const EMPTY_SET = new Set()

function Sidebar({
  channels,
  clients,
  self,
  onOpenSettings,
  servers,
  connectedServer,
  serverName,
  onConnect,
  onRecovered,
  onDisconnect,
  onAddServer,
  onEditServer,
  onRemoveServer,
  onNotify,
  onViewServerTraffic,
  onViewServerSummary,
  onOpenBanList,
  canManageServer,
  onOpenServerAdmin,
  joinRequest,
  onJoinConsumed,
  onCreateChannel,
  onDeleteChannel,
  canEditChannels,
  onReorderChannel,
  onJoinChannel,
  onMoveClient,
  onPreviewChannel,
  onShowChannelSummary,
  onOpenFiles,
  onOpenDm,
  onPoke,
  onKick,
  onKickFromChannel,
  onGag,
  onBan,
  onUnban,
  onSetAvatar,
  onShowClientSummary,
  roles,
  onAssignRole,
  onRemoveRole,
  vanity,
  onToggleVanity,
  onOpenRolesGroups,
  bannedUsers = [],
  canKickMembers,
  canBanMembers,
  canMuteMembers,
  previewingChannelIds,
  unreadChannelIds,
  // Voice self-state lives in Main so the stream view's theatre mode can share
  // it; the sidebar drives the toggles and Main mirrors the state into soup/tray.
  micMuted,
  deafened,
  onToggleMic,
  onToggleDeafen,
  // Main's latest voice media state ({ channelId, state }) for the dock's
  // connection indicator, plus the Connection Info tab toggle its status strip
  // drives (see VoiceConnectionBar).
  voiceMediaState,
  onToggleConnectionInfo
}) {
  const { keybindSettings, appearanceSettings } = useSettings()
  const voice = useVoiceSession()
  const [width, setWidth] = useState(() => {
    const saved = localStorage.getItem('sidebar-width')
    return saved ? parseInt(saved) : DEFAULT_WIDTH
  })

  // Who is screen streaming in each channel (channel id -> owner ids). The
  // backend announces streams in every channel we can see, in voice or not.
  const [liveStreams, setLiveStreams] = useState(() => new Map())
  useEffect(() => subscribeLiveStreams(setLiveStreams), [])

  // Clients with a video tile in the session's channel (only while joined;
  // webcams included). Their streaming icon can be clicked through to the tile.
  const tileIds = useMemo(
    () => new Set(voice.videoStreams.filter((s) => s.kind === 'video').map((s) => s.clientId)),
    [voice.videoStreams]
  )

  // A DM call is named after the DM's other participants.
  const sessionChannel = channels.find((c) => c.id === voice.channelId)
  const sessionChannelName =
    sessionChannel?.type === 'dm'
      ? dmDisplayName(sessionChannel, self?.id, (id) => clients.find((c) => c.id === id)?.name)
      : (sessionChannel?.name ?? 'Voice')

  // Which list the sidebar body shows: the channel tree or a flat roster of every
  // connected client. Toggled by the segmented control in the section header.
  const [pickedView, setPickedView] = useState('channels')
  // Disconnecting hides the tabs, so fall back to channels rather than stranding
  // the user on a roster they can no longer switch away from.
  const sidebarView = connectedServer ? pickedView : 'channels'

  // Create-channel modal (opened from the section "+" or a channel's right-click
  // "Add Channel"). user_limit of 0 means unlimited.
  const [showCreateChannel, setShowCreateChannel] = useState(false)
  const [channelName, setChannelName] = useState('')
  const [channelLimit, setChannelLimit] = useState(0)
  const [channelError, setChannelError] = useState(null)
  // Id of the channel the create was launched from (via its right-click
  // "Add Channel"); the new channel is inserted just below it. null = append.
  const [createAfterId, setCreateAfterId] = useState(null)

  const openCreateChannel = (afterId = null) => {
    setChannelName('')
    setChannelLimit(0)
    setChannelError(null)
    setCreateAfterId(afterId)
    setShowCreateChannel(true)
  }

  const submitCreateChannel = () => {
    const name = channelName.trim()
    if (!name) {
      setChannelError('Channel name is required.')
      return
    }
    // Insert just below the launching channel; leaving `after` unset appends
    // (also the fallback if that channel is gone).
    const anchored = sortedChannels.some((c) => c.id === createAfterId)
    onCreateChannel?.({
      name,
      user_limit: Math.max(0, Number(channelLimit) || 0),
      after: anchored ? createAfterId : undefined
    })
    setShowCreateChannel(false)
  }

  const handleCreateChannelKeyDown = (e) => {
    if (e.key === 'Enter') submitCreateChannel()
    else if (e.key === 'Escape') setShowCreateChannel(false)
  }

  const channelAnimEnabled = useAnimationCategory('channelList')
  const overlayAnim = useAnimationCategory('overlays')

  // Memoized so the reference is stable for the presence hook's effect. DMs are
  // channels of type 'dm' — they're opened by double-clicking a user, not listed
  // here, so keep them out of the channel tree.
  const sortedChannels = useMemo(
    () =>
      channels.filter((c) => c.type !== 'dm').sort((a, b) => (a.position ?? 0) - (b.position ?? 0)),
    [channels]
  )

  // The channel a "Delete Channel" is waiting on confirmation for. Read from the
  // live list so the dialog follows a rename; a channel deleted or hidden from
  // us meanwhile closes it, and it stays closed if the channel comes back.
  const [pendingDeleteId, setPendingDeleteId] = useState(null)
  const pendingDelete =
    pendingDeleteId == null ? null : sortedChannels.find((c) => c.id === pendingDeleteId)
  if (pendingDeleteId != null && !pendingDelete) setPendingDeleteId(null)
  const closeDeleteDialog = useCallback(() => setPendingDeleteId(null), [])
  const confirmDeleteChannel = (id) => {
    setPendingDeleteId(null)
    onDeleteChannel?.(id)
  }

  // Channels pop in on connect / add; removals are instant (the hook has no exit
  // phase) since the bulk exit on disconnect looked bad.
  const channelPresence = useAnimatedPresence(sortedChannels, (ch) => ch.id, {
    enabled: channelAnimEnabled
  })
  const channelOrderKey = channelPresence.map((c) => c.key).join(',')

  // A reordered channel keeps its key, so useAnimatedPresence won't re-tag it
  // 'entering' — detect the move ourselves by diffing the render order against
  // the previous one, purely from the channel state the server broadcast. The
  // animation is therefore identical whether we dragged the channel or a remote
  // client did: the moved row replays the pop-in at its new slot, and useBlockShift
  // (which skips 'entering' rows) slides only the displaced siblings. Detection
  // happens during render (render-phase setState) so the tag lands in the same
  // commit as the new order — the pop never plays at the old position.
  const [movedChannelId, setMovedChannelId] = useState(null)
  const prevOrderRef = useRef(null)
  const orderKeys = channelPresence.map((c) => c.key)
  if (prevOrderRef.current == null) {
    prevOrderRef.current = orderKeys
  } else if (prevOrderRef.current.join(',') !== channelOrderKey) {
    const prev = prevOrderRef.current
    prevOrderRef.current = orderKeys
    // Same set of keys in a different order = a reorder (adds/removes are
    // handled by the presence hook). The moved channel is the one whose removal
    // makes both sequences identical. An adjacent swap is ambiguous (either row
    // qualifies) — the first match pops, the other slides; both look clean.
    const sameSet = prev.length === orderKeys.length && prev.every((k) => orderKeys.includes(k))
    if (channelAnimEnabled && sameSet) {
      const moved = orderKeys.find((x) => {
        const a = prev.filter((k) => k !== x)
        const b = orderKeys.filter((k) => k !== x)
        return a.every((k, i) => k === b[i])
      })
      if (moved != null) setMovedChannelId(moved)
    }
  }
  // Demote once the pop has played (mirrors useAnimatedPresence's enter window).
  useEffect(() => {
    if (movedChannelId == null) return
    const t = setTimeout(() => setMovedChannelId(null), 320)
    return () => clearTimeout(t)
  }, [movedChannelId])

  // Drag-to-reorder channels. dropTarget marks which gap the dragged channel
  // would land in ({ id, edge: 'before' | 'after' }); the drop sends the channel
  // above that gap to the server, which reindexes the rest and broadcasts the updates.
  const [dragId, setDragId] = useState(null)
  const [dropTarget, setDropTarget] = useState(null)

  const handleChannelDragStart = (id) => (e) => {
    setDragId(id)
    e.dataTransfer.effectAllowed = 'move'
    e.dataTransfer.setData('text/plain', String(id)) // Firefox needs data to start a drag
  }

  // The 0-based index in this client's list the dragged channel would land at
  // for a hover over `targetId`'s `edge`. Returns null when the drop wouldn't
  // move it: the two gaps touching the dragged channel resolve to its current
  // slot, so no indicator is shown there.
  const dropPositionFor = (targetId, edge) => {
    if (dragId == null) return null
    const dragIndex = sortedChannels.findIndex((c) => c.id === dragId)
    const targetIndex = sortedChannels.findIndex((c) => c.id === targetId)
    if (dragIndex === -1 || targetIndex === -1) return null
    let position = edge === 'before' ? targetIndex : targetIndex + 1
    // Dropping below the dragged channel's own row: that row vacates, so every slot
    // past it shifts up one.
    if (dragIndex < position) position -= 1
    return position === dragIndex ? null : position
  }

  const handleChannelDragOver = (id) => (e) => {
    if (dragId == null) return
    e.preventDefault()
    e.dataTransfer.dropEffect = 'move'
    const rect = e.currentTarget.getBoundingClientRect()
    const edge = e.clientY < rect.top + rect.height / 2 ? 'before' : 'after'
    // Suppress the indicator on no-op gaps (adjacent to the dragged channel).
    const next = dropPositionFor(id, edge) == null ? null : { id, edge }
    setDropTarget((prev) => (prev?.id === next?.id && prev?.edge === next?.edge ? prev : next))
  }
  const handleChannelDrop = (e) => {
    e.preventDefault()
    if (dragId == null || dropTarget == null) return
    const position = dropPositionFor(dropTarget.id, dropTarget.edge)
    if (position == null) return
    // Send the channel it should land directly below (null = top), not the
    // index: the server resolves that anchor against the full list, so channels
    // this client can't see, or moves it hasn't heard about yet, can't shift
    // where the drop lands.
    const others = sortedChannels.filter((c) => c.id !== dragId)
    onReorderChannel?.(dragId, position === 0 ? null : others[position - 1].id)
  }
  const handleChannelDragEnd = () => {
    setDragId(null)
    setDropTarget(null)
  }

  // Keep both global and focused-window shortcuts on one action path. A working
  // Wayland portal can report the same focused keystroke just after the DOM
  // event, so suppress that cross-backend duplicate instead of toggling twice.
  const lastKeybindTrigger = useRef({ action: null, source: null, time: 0 })
  const runKeybindAction = useCallback(
    (action, source) => {
      const now = performance.now()
      const previous = lastKeybindTrigger.current
      if (previous.action === action && previous.source !== source && now - previous.time < 500) {
        return
      }
      lastKeybindTrigger.current = { action, source, time: now }

      if (action === 'toggleMicMute') onToggleMic?.()
      else if (action === 'toggleSoundMute') onToggleDeafen?.()
    },
    [onToggleMic, onToggleDeafen]
  )

  // The main process owns the OS-wide keyboard hook and tells us which action
  // fired (see main/keybinds.js).
  useEffect(() => {
    const off = window.electron?.ipcRenderer?.on('keybinds:trigger', (_e, action) => {
      runKeybindAction(action, 'global')
    })
    return () => off?.()
  }, [runKeybindAction])

  // Also activate saved shortcuts from ordinary DOM keyboard events while the
  // app is focused. Wayland always permits these events, so controls remain
  // usable even when the compositor/portal cannot provide a global shortcut.
  useEffect(() => {
    const onKeyDown = (event) => {
      if (event.repeat || event.defaultPrevented) return

      const target = event.target
      if (
        target instanceof HTMLElement &&
        (target.isContentEditable || ['INPUT', 'TEXTAREA', 'SELECT'].includes(target.tagName))
      ) {
        return
      }

      const accelerator = keyboardEventToAccelerator(event)
      if (!accelerator) return
      const action = Object.entries(keybindSettings).find(
        ([, bound]) => bound && normalizeAccelerator(bound) === accelerator
      )?.[0]
      if (!action) return

      event.preventDefault()
      runKeybindAction(action, 'focused')
    }

    window.addEventListener('keydown', onKeyDown)
    return () => window.removeEventListener('keydown', onKeyDown)
  }, [keybindSettings, runKeybindAction])

  const isDragging = useRef(false)
  const sidebarRef = useRef(null)

  // Slide displaced channels to their new positions as one synchronized block
  // when the order changes (a move's shifted siblings, or the rows below an
  // insertion). The moved/added row itself is skipped ('entering' pops instead),
  // so rows never slide through one another.
  useBlockShift(sidebarRef, channelOrderKey, {
    selector: '.channel-item[data-flip-key]',
    enabled: channelAnimEnabled
  })

  const onMouseDown = useCallback((e) => {
    isDragging.current = true
    document.body.style.cursor = 'col-resize'
    document.body.style.userSelect = 'none'
    e.preventDefault()
  }, [])

  useEffect(() => {
    const onMouseMove = (e) => {
      if (!isDragging.current || !sidebarRef.current) return
      const rect = sidebarRef.current.getBoundingClientRect()
      const draggedWidth =
        appearanceSettings.clientPanelPosition === 'right'
          ? rect.right - e.clientX
          : e.clientX - rect.left
      const newWidth = Math.min(MAX_WIDTH, Math.max(MIN_WIDTH, draggedWidth))
      sidebarRef.current.style.width = `${newWidth}px`
    }

    const onMouseUp = () => {
      if (!isDragging.current) return
      isDragging.current = false
      document.body.style.cursor = ''
      document.body.style.userSelect = ''

      if (sidebarRef.current) {
        const newWidth = parseInt(sidebarRef.current.style.width)
        setWidth(newWidth)
        localStorage.setItem('sidebar-width', newWidth)
      }
    }

    document.addEventListener('mousemove', onMouseMove)
    document.addEventListener('mouseup', onMouseUp)
    return () => {
      document.removeEventListener('mousemove', onMouseMove)
      document.removeEventListener('mouseup', onMouseUp)
    }
  }, [appearanceSettings.clientPanelPosition])

  // Roster filter. Ids are prefixed ('r<id>' role, 'g<id>' group) so one Set covers
  // both lists. Empty = no filter; otherwise a client shows if it matches ANY pick.
  const [filterOpen, setFilterOpen] = useState(false)
  const [filterIds, setFilterIds] = useState(() => new Set())
  const [search, setSearch] = useState('')
  const filterRef = useRef(null)

  const toggleFilter = (key) =>
    setFilterIds((prev) => {
      const next = new Set(prev)
      if (!next.delete(key)) next.add(key)
      return next
    })

  // Close the filter popover on outside click, and whenever we leave the Users view.
  useEffect(() => {
    if (!filterOpen) return
    const close = (e) => {
      if (filterRef.current && !filterRef.current.contains(e.target)) setFilterOpen(false)
    }
    document.addEventListener('mousedown', close)
    return () => document.removeEventListener('mousedown', close)
  }, [filterOpen])

  // Roster entry passes when it matches the role/group picks AND the search text.
  const query = search.trim().toLowerCase()
  const matchesFilter = (c) =>
    (filterIds.size === 0 ||
      (c.role_ids || []).some((id) => filterIds.has(`r${id}`)) ||
      (c.vanity_ids || []).some((id) => filterIds.has(`g${id}`))) &&
    (query === '' || (c.name || '').toLowerCase().includes(query))

  return (
    <aside className="sidebar" ref={sidebarRef} style={{ width }}>
      <div className={`server-header${connectedServer ? '' : ' disconnected'}`}>
        <ServerMenu
          servers={servers}
          connectedServer={connectedServer}
          serverName={serverName}
          onConnect={onConnect}
          onRecovered={onRecovered}
          onDisconnect={onDisconnect}
          onAddServer={onAddServer}
          onEditServer={onEditServer}
          onRemoveServer={onRemoveServer}
          onNotify={onNotify}
          onViewServerTraffic={onViewServerTraffic}
          onViewServerSummary={onViewServerSummary}
          canBanMembers={canBanMembers}
          onOpenBanList={onOpenBanList}
          canManageServer={canManageServer}
          onOpenServerAdmin={onOpenServerAdmin}
          joinRequest={joinRequest}
          onJoinConsumed={onJoinConsumed}
        />
      </div>

      {/* Nothing to switch between while disconnected — no channels, no roster. */}
      {connectedServer && (
        <div className="channel-section-label">
          <SegmentedTabs
            className="sidebar-view-tabs"
            ariaLabel="Sidebar view"
            active={sidebarView}
            onChange={(v) => {
              setFilterOpen(false)
              setSearch('')
              setPickedView(v)
            }}
            tabs={[
              { id: 'channels', label: 'Channels' },
              { id: 'users', label: 'Users' }
            ]}
          />
          {/* Roster search and its filter button share the row below the tabs, so
              the tabs have the header's full width to themselves. Adding a
              channel is in a channel's right-click menu. */}
          {sidebarView === 'users' && (
            <div className="sidebar-search-row">
              <div className="sidebar-search">
                <IconSearch size={15} stroke={2} />
                <input
                  type="search"
                  value={search}
                  placeholder="Search users"
                  onChange={(e) => setSearch(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === 'Escape' && search) {
                      // Clear before the app-level Escape closes something underneath.
                      e.preventDefault()
                      e.stopPropagation()
                      setSearch('')
                    }
                  }}
                />
                {search && (
                  <button
                    type="button"
                    className="sidebar-search-clear"
                    aria-label="Clear search"
                    onClick={() => setSearch('')}
                  >
                    <IconX size={14} stroke={2.2} />
                  </button>
                )}
              </div>
              <button
                type="button"
                className={`channel-add-btn${filterIds.size > 0 ? ' active' : ''}`}
                data-tooltip={filterIds.size > 0 ? `Filtering by ${filterIds.size}` : 'Filter users'}
                aria-label={filterIds.size > 0 ? `Filtering by ${filterIds.size}` : 'Filter users'}
                // Keep the outside-click handler from closing on mousedown only for
                // onClick to immediately toggle it back open.
                onMouseDown={(e) => e.stopPropagation()}
                onClick={() => setFilterOpen((v) => !v)}
              >
                <IconFilter size={16} stroke={2.2} />
              </button>
            </div>
          )}
          {filterOpen && sidebarView === 'users' && (
            <div className="client-context-menu user-filter-menu" ref={filterRef}>
              <div className="client-context-menu-header">Filter by</div>
              <div className="user-filter-scroll">
                {roles.length === 0 && vanity.length === 0 && (
                  <div className="client-role-empty">No roles or groups</div>
                )}
                {roles.length > 0 && <div className="user-filter-section">Roles</div>}
                {roles.map((r) => (
                  <button
                    key={`r${r.id}`}
                    type="button"
                    className="client-context-menu-item"
                    onClick={() => toggleFilter(`r${r.id}`)}
                  >
                    <IconCheck
                      size={16}
                      style={{ visibility: filterIds.has(`r${r.id}`) ? 'visible' : 'hidden' }}
                    />
                    <RoleIcon role={r} size={16} />
                    {r.name}
                  </button>
                ))}
                {vanity.length > 0 && <div className="user-filter-section">Groups</div>}
                {vanity.map((g) => (
                  <button
                    key={`g${g.id}`}
                    type="button"
                    className="client-context-menu-item"
                    onClick={() => toggleFilter(`g${g.id}`)}
                  >
                    <IconCheck
                      size={16}
                      style={{ visibility: filterIds.has(`g${g.id}`) ? 'visible' : 'hidden' }}
                    />
                    {g.avatar ? (
                      <img src={g.avatar} alt="" className="client-group-icon" />
                    ) : (
                      <IconUsersGroup size={16} />
                    )}
                    {g.name}
                  </button>
                ))}
                {filterIds.size > 0 && (
                  <button
                    type="button"
                    className="client-context-menu-item danger"
                    onClick={() => setFilterIds(new Set())}
                  >
                    <IconX size={16} />
                    Clear filters
                  </button>
                )}
              </div>
            </div>
          )}
        </div>
      )}

      {/* Keep the channel list mounted across view switches. Unmounting it would
          reset each row's local state (collapsed user lists, presence
          animations). display:contents keeps the channels as direct flex
          children of the sidebar when shown; .hidden collapses them. */}
      <div className={`sidebar-channel-list${sidebarView === 'channels' ? '' : ' hidden'}`}>
        {channelPresence.map(({ key, item: ch, status }) => (
          <VoiceChannel
            key={key}
            animStatus={movedChannelId === ch.id ? 'entering' : status}
            channel={ch}
            draggable
            onDragStart={handleChannelDragStart(ch.id)}
            onDragOver={handleChannelDragOver(ch.id)}
            onDrop={handleChannelDrop}
            onDragEnd={handleChannelDragEnd}
            dragging={dragId === ch.id}
            dropEdge={dropTarget?.id === ch.id && dragId !== ch.id ? dropTarget.edge : null}
            clients={clients
              .filter((c) => c.channel_id === ch.id)
              .sort((a, b) => (a.name || '').localeCompare(b.name || ''))}
            self={self}
            liveStreamers={liveStreams.get(ch.id)}
            micMuted={micMuted}
            deafened={deafened}
            joined={voice.joined && voice.channelId === ch.id}
            error={voice.errorChannelId === ch.id ? voice.error : null}
            speaking={voice.channelId === ch.id ? voice.speaking : null}
            tileClientIds={voice.channelId === ch.id ? tileIds : EMPTY_SET}
            onJoin={onJoinChannel}
            onDeleteChannel={setPendingDeleteId}
            canEditChannels={canEditChannels}
            onRequestCreateChannel={openCreateChannel}
            onShowChannelSummary={onShowChannelSummary}
            onOpenFiles={onOpenFiles}
            onMoveClient={onMoveClient}
            onPreviewChannel={onPreviewChannel}
            onOpenDm={onOpenDm}
            onPoke={onPoke}
            onKick={onKick}
            onKickFromChannel={onKickFromChannel}
            onGag={onGag}
            onBan={onBan}
            onUnban={onUnban}
            onSetAvatar={onSetAvatar}
            onShowClientSummary={onShowClientSummary}
            roles={roles}
            onAssignRole={onAssignRole}
            onRemoveRole={onRemoveRole}
            vanity={vanity}
            onToggleVanity={onToggleVanity}
            onOpenRolesGroups={onOpenRolesGroups}
            canKickMembers={canKickMembers}
            canBanMembers={canBanMembers}
            canMuteMembers={canMuteMembers}
            previewing={!!previewingChannelIds?.has(ch.id)}
            unread={!!unreadChannelIds?.has(ch.id)}
          />
        ))}
      </div>

      {sidebarView === 'users' && (
        <div className="sidebar-user-list">
          {(() => {
            // Connected clients plus any banned users not currently connected.
            // Banned entries carry isBanned so their menu collapses to Unban.
            const connectedIds = new Set(clients.map((c) => c.id))
            const entries = [
              ...clients.map((c) => ({ client: c, banned: false })),
              ...bannedUsers
                .filter((u) => !connectedIds.has(u.id))
                .map((u) => ({ client: u, banned: true }))
            ]
              .filter(({ client: c }) => matchesFilter(c))
              .sort((a, b) => (a.client.name || '').localeCompare(b.client.name || ''))
            if (entries.length === 0 && (filterIds.size > 0 || query)) {
              return <div className="sidebar-user-empty">No matching users</div>
            }
            return entries.map(({ client: c, banned }) => (
              <ClientIndicator
                key={c.id}
                client={c}
                isSelf={c.id === self?.id}
                rosterMode
                isBanned={banned}
                onOpenDm={onOpenDm}
                onPoke={onPoke}
                onKick={onKick}
                onGag={onGag}
                onBan={onBan}
                onUnban={onUnban}
                onSetAvatar={onSetAvatar}
                onShowClientSummary={onShowClientSummary}
                roles={roles}
                onAssignRole={onAssignRole}
                onRemoveRole={onRemoveRole}
                vanity={vanity}
                onToggleVanity={onToggleVanity}
                onOpenRolesGroups={onOpenRolesGroups}
                canKickMembers={canKickMembers}
                canBanMembers={canBanMembers}
                canMuteMembers={canMuteMembers}
              />
            ))
          })()}
          {clients.length === 0 && bannedUsers.length === 0 && (
            <div className="sidebar-user-empty">No users connected</div>
          )}
        </div>
      )}

      <div className="control-dock">
        {voice.joined && (
          <VoiceConnectionBar
            channelName={sessionChannelName}
            clients={clients}
            selfId={self?.id}
            mediaState={
              voiceMediaState?.channelId === voice.channelId ? voiceMediaState.state : undefined
            }
            onToggleConnectionInfo={onToggleConnectionInfo}
            onLeave={voice.leave}
          />
        )}
        <div className="dock-actions">
          <button
            className={`control-btn${micMuted ? ' active' : ''}`}
            aria-label={micMuted ? 'Unmute Microphone' : 'Mute Microphone'}
            onClick={onToggleMic}
          >
            {micMuted ? (
              <IconMicrophoneOff className="control-icon" size={18} />
            ) : (
              <IconMicrophone className="control-icon" size={18} />
            )}
          </button>
          <button
            className={`control-btn${deafened ? ' active' : ''}`}
            aria-label={deafened ? 'Unmute Sound' : 'Mute Sound'}
            onClick={onToggleDeafen}
          >
            {deafened ? (
              <IconHeadphonesOff className="control-icon" size={18} />
            ) : (
              <IconHeadphones className="control-icon" size={18} />
            )}
          </button>
          <button
            className={`control-btn${voice.shares.screen ? ' streaming' : ''}`}
            aria-label={voice.shares.screen ? 'Stop sharing screen' : 'Share screen'}
            disabled={!voice.joined}
            onClick={voice.toggleScreenShare}
          >
            {voice.shares.screen ? (
              <IconScreenShareOff className="control-icon" size={18} />
            ) : (
              <IconScreenShare className="control-icon" size={18} />
            )}
          </button>
          <button
            className={`control-btn${voice.shares.camera ? ' streaming' : ''}`}
            aria-label={voice.shares.camera ? 'Stop camera' : 'Start camera'}
            disabled={!voice.joined}
            onClick={voice.toggleCamera}
          >
            {voice.shares.camera ? (
              <IconVideoOff className="control-icon" size={18} />
            ) : (
              <IconVideo className="control-icon" size={18} />
            )}
          </button>
          <button
            className="control-btn"
            aria-label="Settings"
            onClick={onOpenSettings}
          >
            <IconSettings size={18} />
          </button>
        </div>
      </div>
      <div className="sidebar-resize-handle" onMouseDown={onMouseDown} />

      <AnimatePresence>
        {showCreateChannel && (
          <motion.div
            className="add-server-overlay"
            onClick={() => setShowCreateChannel(false)}
            {...scrimFade(overlayAnim)}
          >
            <motion.div
              className="add-server-modal"
              onClick={(e) => e.stopPropagation()}
              {...overlayPop(overlayAnim)}
            >
              <div className="add-server-header">
                <span className="add-server-title">Add Channel</span>
                <button className="add-server-close" onClick={() => setShowCreateChannel(false)}>
                  <IconX size={18} />
                </button>
              </div>

              <div className="add-server-body">
                <label className="add-server-field">
                  <span>Name</span>
                  <input
                    type="text"
                    value={channelName}
                    placeholder="New Channel"
                    onChange={(e) => setChannelName(e.target.value)}
                    onKeyDown={handleCreateChannelKeyDown}
                    autoFocus
                  />
                </label>
                <label className="add-server-field">
                  <span>User limit (0 = unlimited)</span>
                  <input
                    type="number"
                    min={0}
                    value={channelLimit}
                    onChange={(e) => setChannelLimit(e.target.value)}
                    onKeyDown={handleCreateChannelKeyDown}
                  />
                </label>
                {channelError && <div className="add-server-error">{channelError}</div>}
              </div>

              <div className="add-server-footer">
                <button
                  className="add-server-btn secondary"
                  onClick={() => setShowCreateChannel(false)}
                >
                  Cancel
                </button>
                <button className="add-server-btn primary" onClick={submitCreateChannel}>
                  Create
                </button>
              </div>
            </motion.div>
          </motion.div>
        )}
      </AnimatePresence>

      <AnimatePresence>
        {pendingDelete && (
          <ChannelDeleteDialog
            key={pendingDelete.id}
            channel={pendingDelete}
            clients={clients}
            selfId={self?.id}
            onCancel={closeDeleteDialog}
            onConfirm={confirmDeleteChannel}
          />
        )}
      </AnimatePresence>
    </aside>
  )
}

export default Sidebar
