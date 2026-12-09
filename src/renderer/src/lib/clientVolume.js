// The viewer's own volume for one person's mic, as its controls see it.
// Playback keeps a gain (1 = 100%) and a mute flag per client; a control works
// in whole percent, 0 to 200. Pure.

// The slider position for a stored state.
export const sliderValueOf = (state) => Math.round(state.volume * 100)

// The state a slider position stands for: dragging to 0 mutes, anywhere else
// unmutes.
export const stateForSlider = (value) => ({ volume: value / 100, muted: value === 0 })

// The 100% baseline, unmuted.
export const RESET_STATE = { volume: 1, muted: false }
