import { IconAlertTriangle } from '@tabler/icons-react'
import { channelDeleteText } from '../lib/channelEdit'
import ConfirmDialog from './ConfirmDialog'
import './ChannelDeleteDialog.css'

// Asks before a channel is deleted. Rendered inside AnimatePresence with the
// live channel and roster, so a rename or someone joining shows while it is open.
function ChannelDeleteDialog({ channel, clients, selfId, onCancel, onConfirm }) {
  const { title, body, presence } = channelDeleteText(channel, clients, selfId)

  return (
    <ConfirmDialog
      title={title}
      confirmLabel="Delete Channel"
      danger
      onCancel={onCancel}
      onConfirm={() => onConfirm(channel.id)}
    >
      <p>{body}</p>
      {presence && (
        <p className="channel-delete-presence">
          <IconAlertTriangle size={16} stroke={2} aria-hidden="true" />
          <span>{presence}</span>
        </p>
      )}
    </ConfirmDialog>
  )
}

export default ChannelDeleteDialog
