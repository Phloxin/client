// Whether the session is a desktop environment rather than a bare window manager.
// Tiling window managers (sway, Hyprland, niri, i3, dwm, …) have no use for minimize
// and maximize, so the custom title bar hides those buttons there.
//
// An allowlist of known desktop environments: anything unrecognised counts as a
// window manager, since the list of window managers is open-ended. Windows and macOS
// are always desktop environments.
//
// PYLON_WINDOW_BUTTONS overrides detection on Linux: 'show' keeps minimize +
// maximize, 'hide' leaves close only; anything else (or unset) detects.
//
// Kept free of Electron so it can be unit tested.

const DESKTOP_ENVIRONMENTS = [
  'gnome',
  'kde',
  'plasma',
  'x-cinnamon',
  'cinnamon',
  'xfce',
  'mate',
  'lxqt',
  'lxde',
  'budgie',
  'pantheon',
  'unity',
  'ubuntu',
  'deepin',
  'cosmic',
  'enlightenment'
]

export function isDesktopEnvironment(env, platform) {
  if (platform !== 'linux') return true
  let tokens = String(env?.XDG_CURRENT_DESKTOP ?? '')
    .split(':')
    .map((token) => token.trim().toLowerCase())
    .filter(Boolean)
  if (tokens.length === 0) {
    const session = String(env?.DESKTOP_SESSION ?? '')
      .trim()
      .toLowerCase()
    tokens = session ? [session] : []
  }
  return tokens.some((token) => DESKTOP_ENVIRONMENTS.some((name) => token.startsWith(name)))
}

// Whether the title bar shows minimize + maximize. Close always shows.
export function showMinMaxButtons(env, platform) {
  if (platform !== 'linux') return true
  const override = String(env?.PYLON_WINDOW_BUTTONS ?? '')
    .trim()
    .toLowerCase()
  if (override === 'show') return true
  if (override === 'hide') return false
  return isDesktopEnvironment(env, platform)
}
