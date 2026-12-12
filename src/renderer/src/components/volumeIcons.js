import { IconVolume, IconVolume2, IconVolume4, IconVolumeOff } from '@tabler/icons-react'

// The speaker glyph for each volumeLevel() (lib/clientProfile), shared by the
// client menu's volume row and the profile page's.
export const VOLUME_ICONS = {
  off: IconVolumeOff,
  low: IconVolume4,
  mid: IconVolume2,
  full: IconVolume
}
