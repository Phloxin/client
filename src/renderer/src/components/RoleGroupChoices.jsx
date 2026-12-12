/* eslint-disable react/prop-types -- The renderer does not use runtime PropTypes. */
import { IconCheck, IconPlus, IconUsersGroup } from '@tabler/icons-react'
import { RoleIcon } from '../lib/roleIcon'

// The rows of a role or server-group picker, shared by the client menu's
// flyouts and the profile page. They carry the client menu's item styles
// (VoiceChannel.css) and go inside a panel of the caller's own.

// The roles a client can be given, each ticked while they hold it; a press
// gives or takes that one.
export function RoleChoices({ client, roles, onAssignRole, onRemoveRole }) {
  if (roles.length === 0) return <div className="client-role-empty">No roles</div>
  return roles.map((role) => {
    const has = (client.role_ids || []).includes(role.id)
    return (
      <button
        key={role.id}
        type="button"
        className="client-context-menu-item"
        onClick={() =>
          has ? onRemoveRole?.(client.id, role.id) : onAssignRole?.(client.id, role.id)
        }
      >
        <IconCheck size={16} style={{ visibility: has ? 'visible' : 'hidden' }} />
        <RoleIcon role={role} size={16} />
        {role.name}
      </button>
    )
  })
}

// The same for server groups, under the way in to creating a new one.
export function GroupChoices({ client, vanity, onToggleVanity, onCreateGroup }) {
  return (
    <>
      <button type="button" className="client-context-menu-item" onClick={onCreateGroup}>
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
            onClick={() => onToggleVanity?.(client.id, g.id, !has)}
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
    </>
  )
}
