import { useState, useRef, useEffect, useLayoutEffect, useCallback } from 'react'
import {
  IconVolume,
  IconVolume2,
  IconVolume4,
  IconVolumeOff,
  IconHandFinger,
  IconPhotoUp,
  IconPhotoX,
  IconUserShield,
  IconUserX,
  IconDoorExit,
  IconBan,
  IconKey,
  IconMoodSilence,
  IconCheck,
  IconUserCheck,
  IconUsersGroup,
  IconPlus,
  IconPencil,
  IconMessage2,
  IconMessageCircleFilled,
  IconPhoneCall,
  IconX,
  IconActivity
} from '@tabler/icons-react'
import { STATUSES, STATUS_MESSAGE_MAX, statusOf, statusLabel } from '../lib/presence'
import { fileToAvatarDataUrl } from '../lib/avatarFile'
import { RoleIcon } from '../lib/roleIcon'
import { useMenuPosition } from '../lib/menuPosition'
import { useWheelSlider } from '../lib/useWheelSlider'
import { useClientActions } from '../context/ClientActionsContext'

// The right-click menu for a client, shared by every place a client is shown:
// the sidebar roster, a voice channel's participant list, and a chat message's
// author. Styles live in VoiceChannel.css (loaded app-wide via the sidebar).

// Which actions this menu can offer for `client`. Computed up front so callers
// can skip opening a menu that would be empty.
function capabilities(client, o) {
  const { isSelf, rosterMode, isBanned } = o
  // Volume + poke for others, avatar for ourselves. (rosterMode entries aren't
  // voice participants, so no volume there.)
  const canVolume = !isSelf && !rosterMode && !!o.volume
  const canPoke = !isSelf && !!o.onPoke
  const canOpenDm = !isSelf && !!o.onOpenDm
  const canCall = !isSelf && !!o.onCall
  const canSetAvatar = isSelf && !!o.onSetAvatar
  const canSetNickname = isSelf && !!o.onSetNickname
  const canSetPresence = isSelf && !!o.onSetPresence
  // Stream Debug is a self-only diagnostics view (our own outbound/inbound
  // stats), so it's gated the same way as avatar/nickname — offered in both
  // channel view and rosterMode since it's not a voice-participant action.
  const canStreamDebug = isSelf && !!o.onOpenStreamDebug
  // Moderation on another user, permission-gated by our own role permissions
  // (the server enforces them too). Kick only boots a live session, so it's
  // channel-view only; ban + roles also work from the Users roster.
  const canKick = !isSelf && !rosterMode && o.canKickMembers
  // Kick from channel just clears their channel (PATCH channel_id: null) — a much
  // lighter action than a server kick, so it's not gated on canKickMembers; the
  // server enforces MOVE_MEMBERS (incl. per-channel overwrites). Channel-view only
  // and only when they're actually in a channel.
  const canKickFromChannel =
    !isSelf && !rosterMode && !!o.onKickFromChannel && client.channel_id != null
  const canBan = !isSelf && o.canBanMembers
  const canUnban = !isSelf && o.canBanMembers && isBanned
  // Gag = server-wide mute (PATCH /client { server_mute }), gated on MUTE_MEMBERS.
  // Works from channel view and the roster, like ban.
  const canGag = !isSelf && !!o.onGag && o.canMuteMembers
  // The server also refuses anyone who outranks us, such as an admin resetting the owner.
  const canIssueResetCode = !isSelf && !!o.isAdmin && !!o.onIssueResetCode
  const canAssignRole = !isSelf
  // Groups are cosmetic, so unlike roles they're also assignable to ourselves —
  // our own menu shows the picker below Set Avatar instead of under moderation.
  const canAssignGroup = !!o.onToggleVanity
  const canModerate =
    canAssignRole ||
    (!isSelf && canAssignGroup) ||
    canKick ||
    canKickFromChannel ||
    canGag ||
    canBan ||
    canIssueResetCode
  // A banned user's menu collapses to just Unban; otherwise it offers the normal
  // set. Don't open at all when nothing would be actionable.
  const canOpen = isBanned
    ? canUnban
    : canVolume ||
      canPoke ||
      canOpenDm ||
      canCall ||
      canSetAvatar ||
      canSetNickname ||
      canSetPresence ||
      canStreamDebug ||
      canAssignGroup ||
      canModerate
  return {
    canVolume,
    canPoke,
    canOpenDm,
    canCall,
    canSetAvatar,
    canSetNickname,
    canSetPresence,
    canStreamDebug,
    canKick,
    canKickFromChannel,
    canBan,
    canUnban,
    canGag,
    canIssueResetCode,
    canAssignGroup,
    canModerate,
    canOpen
  }
}

// A picker that flies out to the right of its parent item instead of pushing the
// rest of the menu down. Measured once at mount and flipped to the left / bottom-
// aligned when the window edge is closer than the panel is wide/tall.
export function Submenu({ children }) {
  const ref = useRef(null)
  const [place, setPlace] = useState('')
  useLayoutEffect(() => {
    const r = ref.current?.getBoundingClientRect()
    if (!r) return
    setPlace(
      `${r.right > window.innerWidth - 8 ? ' flip' : ''}${r.bottom > window.innerHeight - 8 ? ' up' : ''}`
    )
  }, [])
  return (
    <div ref={ref} className={`client-role-list${place}`}>
      {children}
    </div>
  )
}

function ClientContextMenu({ client, pos, onClose, opts, caps }) {
  // Poke composer state, scoped to the open menu.
  const [pokeOpen, setPokeOpen] = useState(false)
  const [pokeText, setPokeText] = useState('')
  // Display-name editor, seeded with the name we're currently showing under.
  const [nickOpen, setNickOpen] = useState(false)
  const [nickText, setNickText] = useState(client.name ?? '')
  // Status-message editor, seeded with the message currently set.
  const [msgOpen, setMsgOpen] = useState(false)
  const [msgText, setMsgText] = useState(opts.presence?.status_message ?? '')
  // Kick/ban composer: which action is being composed ('kick' | 'ban' | null),
  // its optional reason, and the ban duration in seconds (0 = permanent).
  const [modAction, setModAction] = useState(null)
  const [modReason, setModReason] = useState('')
  // Which picker flyout is open ('role' | 'group' | null) — only one at a time so
  // two panels can't overlap in the same spot.
  const [submenu, setSubmenu] = useState(null)
  const [banDuration, setBanDuration] = useState(0)
  // True when the duration select is in "Custom…" mode (banDuration comes from a
  // free-form seconds input rather than a preset).
  const [customDuration, setCustomDuration] = useState(false)
  const menuRef = useRef(null)
  const avatarInputRef = useRef(null)
  const menuStyle = useMenuPosition(menuRef, pos)

  const { isBanned, roles = [], vanity = [], volume } = opts
  const volumeWheelRef = useWheelSlider(volume?.onChange)
  const myStatus = statusOf(opts.presence)

  // Close on outside click or Escape. Escape is marked handled so the app-level
  // Escape (Main.jsx) doesn't also close a view underneath.
  useEffect(() => {
    const close = (e) => {
      if (menuRef.current && !menuRef.current.contains(e.target)) onClose()
    }
    const onKey = (e) => {
      if (e.key === 'Escape' && !e.defaultPrevented) {
        e.preventDefault()
        onClose()
      }
    }
    document.addEventListener('mousedown', close)
    document.addEventListener('keydown', onKey)
    return () => {
      document.removeEventListener('mousedown', close)
      document.removeEventListener('keydown', onKey)
    }
  }, [onClose])

  const submitPoke = () => {
    opts.onPoke?.(client.id, pokeText)
    onClose()
  }

  const submitNickname = () => {
    const name = nickText.trim()
    if (!name) return
    opts.onSetNickname?.(name)
    onClose()
  }

  // Blank is rejected by the server, so treat an emptied box as "clear it" (null)
  // rather than sending something we know will bounce.
  const submitStatusMessage = () => {
    opts.onSetPresence?.({ status_message: msgText.trim() || null })
    onClose()
  }

  const submitMod = () => {
    const reason = modReason.trim()
    if (modAction === 'ban') opts.onBan?.(client.id, { durationSeconds: banDuration, reason })
    else if (modAction === 'kick') opts.onKick?.(client.id, reason)
    onClose()
  }

  // Hand an avatar image up to be saved (downscale/re-encode lives in avatarFile).
  const handleAvatarFile = (e) => {
    const file = e.target.files?.[0]
    e.target.value = ''
    if (!file) return
    onClose()
    fileToAvatarDataUrl(file, opts.onSetAvatar)
  }

  // 'owner' isn't hand-assigned, so it isn't an option in the role picker.
  // (@everyone never reaches `roles`: Main keeps it apart.)
  const assignableRoles = roles.filter((r) => !(r.name?.toLowerCase() ?? '').includes('owner'))

  const gagged = !!client.server_mute

  // Server-group picker, rendered in our own menu (below Set Avatar) and in the
  // moderation section of someone else's menu.
  const groupPicker = (
    <div className="client-submenu">
      <button
        type="button"
        className="client-context-menu-item"
        onClick={() => setSubmenu((v) => (v === 'group' ? null : 'group'))}
      >
        <IconUsersGroup size={16} />
        Assign Server Groups
      </button>
      {submenu === 'group' && (
        <Submenu>
          <button
            type="button"
            className="client-context-menu-item"
            onClick={() => {
              onClose()
              opts.onOpenRolesGroups?.()
            }}
          >
            <IconPlus size={16} />
            Create Group
          </button>
          {vanity.map((g) => {
            const has = (client.vanity_ids || []).includes(g.id)
            return (
              <button
                key={g.id}
                type="button"
                className="client-context-menu-item"
                onClick={() => opts.onToggleVanity?.(client.id, g.id, !has)}
              >
                <IconCheck size={16} style={{ visibility: has ? 'visible' : 'hidden' }} />
                {g.avatar ? (
                  <img src={g.avatar} alt="" className="client-group-icon" />
                ) : (
                  <IconUsersGroup size={16} />
                )}
                {g.name}
              </button>
            )
          })}
        </Submenu>
      )}
    </div>
  )

  const VolumeIcon =
    !volume || volume.muted || volume.value === 0
      ? IconVolumeOff
      : volume.value < 50
        ? IconVolume4
        : volume.value <= 99
          ? IconVolume2
          : IconVolume

  return (
    <div
      className="client-context-menu"
      ref={menuRef}
      style={menuStyle}
      onClick={(e) => e.stopPropagation()}
      onDoubleClick={(e) => e.stopPropagation()}
    >
      <div className="client-context-menu-header">{client.name}</div>
      {isBanned ? (
        caps.canUnban && (
          <button
            type="button"
            className="client-context-menu-item"
            onClick={() => {
              opts.onUnban?.(client.id)
              onClose()
            }}
          >
            <IconUserCheck size={16} />
            Unban User
          </button>
        )
      ) : (
        <>
          {caps.canSetPresence && (
            <>
              {STATUSES.map((s) => (
                <button
                  key={s}
                  type="button"
                  className="client-context-menu-item"
                  onClick={() => {
                    opts.onSetPresence?.({ status: s })
                    onClose()
                  }}
                >
                  <span className={`presence-dot presence-${s}`} />
                  {statusLabel(s, true)}
                  {myStatus === s && (
                    <IconCheck size={16} className="client-context-menu-trailing" />
                  )}
                </button>
              ))}
              {msgOpen ? (
                <div className="client-poke-row">
                  <input
                    className="client-poke-input"
                    value={msgText}
                    autoFocus
                    maxLength={STATUS_MESSAGE_MAX * 2}
                    placeholder="Status message"
                    onChange={(e) => setMsgText(e.target.value)}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter') {
                        e.preventDefault()
                        submitStatusMessage()
                      } else if (e.key === 'Escape') {
                        e.preventDefault()
                        setMsgOpen(false)
                      }
                    }}
                  />
                  <button
                    type="button"
                    className="client-poke-send"
                    onClick={submitStatusMessage}
                    title="Save status message"
                  >
                    <IconCheck size={16} />
                  </button>
                </div>
              ) : (
                <button
                  type="button"
                  className="client-context-menu-item"
                  onClick={() => setMsgOpen(true)}
                >
                  <IconMessage2 size={16} />
                  {opts.presence?.status_message ? 'Edit status message' : 'Set status message'}
                </button>
              )}
              {opts.presence?.status_message && (
                <button
                  type="button"
                  className="client-context-menu-item danger"
                  onClick={() => {
                    // null is the explicit "clear it" value; omitting would preserve.
                    opts.onSetPresence?.({ status_message: null })
                    onClose()
                  }}
                >
                  <IconX size={16} />
                  Clear status message
                </button>
              )}
              <div className="client-context-menu-divider" aria-hidden="true" />
            </>
          )}
          {caps.canSetNickname &&
            (nickOpen ? (
              <div className="client-poke-row">
                <input
                  className="client-poke-input"
                  value={nickText}
                  autoFocus
                  placeholder="Display name"
                  onChange={(e) => setNickText(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter') {
                      e.preventDefault()
                      submitNickname()
                    } else if (e.key === 'Escape') {
                      e.preventDefault()
                      setNickOpen(false)
                    }
                  }}
                />
                <button
                  type="button"
                  className="client-poke-send"
                  onClick={submitNickname}
                  title="Save display name"
                >
                  <IconCheck size={16} />
                </button>
              </div>
            ) : (
              <button
                type="button"
                className="client-context-menu-item"
                onClick={() => setNickOpen(true)}
              >
                <IconPencil size={16} />
                Set display name
              </button>
            ))}
          {caps.canSetAvatar && (
            <>
              <input
                ref={avatarInputRef}
                type="file"
                accept="image/*"
                style={{ display: 'none' }}
                onChange={handleAvatarFile}
              />
              <button
                type="button"
                className="client-context-menu-item"
                onClick={() => avatarInputRef.current?.click()}
              >
                <IconPhotoUp size={16} />
                Set avatar
              </button>
              {client.avatar && (
                <button
                  type="button"
                  className="client-context-menu-item danger"
                  onClick={() => {
                    onClose()
                    opts.onSetAvatar(null)
                  }}
                >
                  <IconPhotoX size={16} />
                  Remove avatar
                </button>
              )}
            </>
          )}
          {opts.isSelf && caps.canAssignGroup && groupPicker}
          {caps.canStreamDebug && (
            <button
              type="button"
              className="client-context-menu-item"
              onClick={() => {
                opts.onOpenStreamDebug?.()
                onClose()
              }}
            >
              <IconActivity size={16} />
                Connection Info
            </button>
          )}
          {caps.canVolume && (
            <div className="client-context-menu-row">
              <button
                type="button"
                className="client-volume-btn"
                onClick={volume.onToggleMute}
                title={volume.muted ? 'Unmute for me' : 'Mute for me'}
              >
                <VolumeIcon size={16} />
              </button>
              <div className="client-volume-slider-wrap">
                <span className="client-volume-center-tick" aria-hidden="true" />
                <input
                  ref={volumeWheelRef}
                  type="range"
                  className="client-volume-slider"
                  min={0}
                  max={200}
                  value={volume.muted ? 0 : volume.value}
                  onChange={volume.onChange}
                  onDoubleClick={volume.onReset}
                  title="Volume — 100% is normal, drag right to boost (double-click to reset)"
                />
              </div>
              <span className="client-volume-value">{volume.muted ? 0 : volume.value}%</span>
            </div>
          )}
          {caps.canOpenDm && (
            <button
              type="button"
              className="client-context-menu-item"
              onClick={() => {
                opts.onOpenDm?.(client.id)
                onClose()
              }}
            >
              <IconMessageCircleFilled size={16} />
              Direct Message
            </button>
          )}
          {caps.canCall && (
            <button
              type="button"
              className="client-context-menu-item"
              onClick={() => {
                opts.onCall?.(client.id)
                onClose()
              }}
            >
              <IconPhoneCall size={16} />
              Call
            </button>
          )}
          {caps.canPoke &&
            (pokeOpen ? (
              <div className="client-poke-row">
                <input
                  className="client-poke-input"
                  value={pokeText}
                  autoFocus
                  placeholder="Add a message (optional)"
                  onChange={(e) => setPokeText(e.target.value)}
                  onKeyDown={(e) => {
                    if (e.key === 'Enter') {
                      e.preventDefault()
                      submitPoke()
                    } else if (e.key === 'Escape') {
                      e.preventDefault()
                      setPokeOpen(false)
                    }
                  }}
                />
                <button
                  type="button"
                  className="client-poke-send"
                  onClick={submitPoke}
                  title="Send poke"
                >
                  <IconHandFinger size={16} />
                </button>
              </div>
            ) : (
              <button
                type="button"
                className="client-context-menu-item"
                onClick={() => setPokeOpen(true)}
              >
                <IconHandFinger size={16} />
                Poke
              </button>
            ))}
          {caps.canModerate && (
            <>
              <div className="client-context-menu-divider" aria-hidden="true" />
              {modAction ? (
                <div className="client-mod-composer">
                  <input
                    className="client-poke-input"
                    value={modReason}
                    autoFocus
                    placeholder={`${modAction === 'ban' ? 'Ban' : 'Kick'} reason (optional)`}
                    onChange={(e) => setModReason(e.target.value)}
                    onKeyDown={(e) => {
                      if (e.key === 'Enter') {
                        e.preventDefault()
                        submitMod()
                      } else if (e.key === 'Escape') {
                        e.preventDefault()
                        setModAction(null)
                      }
                    }}
                  />
                  {modAction === 'ban' && (
                    <>
                      <select
                        className="client-mod-duration"
                        value={customDuration ? 'custom' : banDuration}
                        onChange={(e) => {
                          if (e.target.value === 'custom') {
                            setCustomDuration(true)
                          } else {
                            setCustomDuration(false)
                            setBanDuration(Number(e.target.value))
                          }
                        }}
                      >
                        <option value={0}>Permanent</option>
                        <option value={3600}>1 hour</option>
                        <option value={86400}>1 day</option>
                        <option value={604800}>1 week</option>
                        <option value={2592000}>30 days</option>
                        <option value="custom">Custom…</option>
                      </select>
                      {customDuration && (
                        <input
                          type="number"
                          min={0}
                          className="client-mod-duration"
                          value={banDuration}
                          placeholder="Seconds"
                          onChange={(e) => setBanDuration(Math.max(0, Number(e.target.value) || 0))}
                        />
                      )}
                    </>
                  )}
                  <button
                    type="button"
                    className="client-context-menu-item danger"
                    onClick={submitMod}
                  >
                    {modAction === 'ban' ? <IconBan size={16} /> : <IconUserX size={16} />}
                    Confirm {modAction === 'ban' ? 'Ban' : 'Kick'}
                  </button>
                </div>
              ) : (
                <>
                  <div className="client-submenu">
                    <button
                      type="button"
                      className="client-context-menu-item"
                      onClick={() => setSubmenu((v) => (v === 'role' ? null : 'role'))}
                    >
                      <IconUserShield size={16} />
                      Assign Role
                    </button>
                    {submenu === 'role' && (
                      <Submenu>
                        {assignableRoles.length === 0 ? (
                          <div className="client-role-empty">No roles</div>
                        ) : (
                          assignableRoles.map((role) => {
                            const has = (client.role_ids || []).includes(role.id)
                            return (
                              <button
                                key={role.id}
                                type="button"
                                className="client-context-menu-item"
                                onClick={() =>
                                  has
                                    ? opts.onRemoveRole?.(client.id, role.id)
                                    : opts.onAssignRole?.(client.id, role.id)
                                }
                              >
                                <IconCheck
                                  size={16}
                                  style={{ visibility: has ? 'visible' : 'hidden' }}
                                />
                                <RoleIcon role={role} size={16} />
                                {role.name}
                              </button>
                            )
                          })
                        )}
                      </Submenu>
                    )}
                  </div>
                  {caps.canAssignGroup && groupPicker}
                  {caps.canKickFromChannel && (
                    <button
                      type="button"
                      className="client-context-menu-item danger"
                      onClick={() => {
                        opts.onKickFromChannel?.(client.id)
                        onClose()
                      }}
                    >
                      <IconDoorExit size={16} />
                      Kick From Channel
                    </button>
                  )}
                  {caps.canGag && (
                    <button
                      type="button"
                      className="client-context-menu-item danger"
                      onClick={() => {
                        opts.onGag?.(client.id, !gagged)
                        onClose()
                      }}
                    >
                      <IconMoodSilence size={16} />
                      {gagged ? 'Ungag' : 'Gag'}
                    </button>
                  )}
                  {caps.canKick && (
                    <button
                      type="button"
                      className="client-context-menu-item danger"
                      onClick={() => setModAction('kick')}
                    >
                      <IconUserX size={16} />
                      Kick From Server
                    </button>
                  )}
                  {caps.canBan && (
                    <button
                      type="button"
                      className="client-context-menu-item danger"
                      onClick={() => setModAction('ban')}
                    >
                      <IconBan size={16} />
                      Ban User
                    </button>
                  )}
                  {caps.canIssueResetCode && (
                    <button
                      type="button"
                      className="client-context-menu-item"
                      onClick={() => {
                        opts.onIssueResetCode?.(client.id)
                        onClose()
                      }}
                    >
                      <IconKey size={16} />
                      Issue password reset code…
                    </button>
                  )}
                </>
              )}
            </>
          )}
        </>
      )}
    </div>
  )
}

// Owns the open/closed state for a client menu. Returns the menu element to drop
// into the trigger's markup, an `openMenu(event, client, extraOpts)` handler, and
// whether one is open. The client is supplied at open time so a list (a chat
// feed, a roster) needs only one menu for all its rows. `opts` are the shared
// action handlers; extraOpts carries the per-client bits (isSelf, volume, …).
// Keyed remount on open resets the poke/kick/ban composers.
export function useClientMenu(opts) {
  const [target, setTarget] = useState(null)
  const close = useCallback(() => setTarget(null), [])
  // The roster straight from the provider, not `opts` — callers build their own
  // opts object and none of them carry it. Used to re-read the open client every
  // render so role/group toggles show up in the picker without reopening.
  const { clients } = useClientActions()

  const openMenu = (e, client, extraOpts) => {
    if (!client) return
    if (!capabilities(client, { ...opts, ...extraOpts }).canOpen) return
    e.preventDefault()
    e.stopPropagation()
    setTarget({ client, extra: extraOpts, pos: { x: e.clientX, y: e.clientY } })
  }

  // Only the per-client extras are captured at open time; `opts` is re-read every
  // render so live values (the volume slider's position) stay current.
  const merged = target ? { ...opts, ...target.extra } : null
  const live = target
    ? (clients?.find((c) => c.id === target.client.id) ?? target.client)
    : null
  const menu = target ? (
    <ClientContextMenu
      key={`${target.client.id}:${target.pos.x},${target.pos.y}`}
      client={live}
      pos={target.pos}
      onClose={close}
      opts={merged}
      caps={capabilities(live, merged)}
    />
  ) : null

  return { menu, openMenu, open: target != null }
}
