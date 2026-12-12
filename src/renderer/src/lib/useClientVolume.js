import { useCallback, useSyncExternalStore } from 'react'
import { getClientAudioState, setClientAudioState, subscribeClientAudio } from './soup'
import { RESET_STATE, sliderValueOf, stateForSlider } from './clientVolume'

// The viewer's volume and mute for one person's mic, read from and written to
// playback's per-client store, so every control for the same person (the
// sidebar row's menu, the profile page) shows the same level and a change in
// one moves the others.
//
// Returns what a volume control takes: `value` in percent (0 to 200), `muted`,
// and the handlers for a range input's change, the mute toggle and the reset to
// 100%.
export function useClientVolume(clientId) {
  // Two primitive snapshots rather than the state object: the store hands out a
  // fresh default for a client it has nothing for, which would never compare
  // equal between reads.
  const value = useSyncExternalStore(subscribeClientAudio, () =>
    sliderValueOf(getClientAudioState(clientId))
  )
  const muted = useSyncExternalStore(
    subscribeClientAudio,
    () => getClientAudioState(clientId).muted
  )

  const onChange = useCallback(
    (e) => setClientAudioState(clientId, stateForSlider(Number(e.target.value))),
    [clientId]
  )
  const onToggleMute = useCallback(
    () => setClientAudioState(clientId, { muted: !getClientAudioState(clientId).muted }),
    [clientId]
  )
  const onReset = useCallback(() => setClientAudioState(clientId, RESET_STATE), [clientId])

  return { value, muted, onChange, onToggleMute, onReset }
}
