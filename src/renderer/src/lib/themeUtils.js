// Theme choice persists to localStorage and is broadcast to all Electron
// windows over IPC; each window applies it via the data-theme attribute,
// which selects a CSS custom-property block in styles/themes.css.

const THEME_KEY = 'app-theme'
const DEFAULT_THEME = 'studio'

// `swatch` mirrors the theme's [chrome, canvas, accent] colors for the picker
// preview tiles — keep in sync with styles/themes.css.
const AVAILABLE_THEMES = [
  {
    id: 'studio',
    name: 'Studio',
    description: 'Ink-blue console with an amber signal',
    swatch: ['#0f1317', '#171d23', '#f0a63c']
  },
  {
    id: 'daylight',
    name: 'Daylight',
    description: 'Cool paper light with deep amber',
    swatch: ['#e7eaee', '#fbfcfd', '#b26e0e']
  },
  {
    id: 'midnight',
    name: 'Midnight',
    description: 'OLED black with electric violet',
    swatch: ['#060609', '#0e0f16', '#a78bfa']
  },
  {
    id: 'aurora',
    name: 'Aurora',
    description: 'Arctic slate with glacial teal',
    swatch: ['#20252e', '#2a303c', '#7dd3e0']
  },
  {
    id: 'mocha',
    name: 'Mocha',
    description: 'Warm cozy dark with soft mauve',
    swatch: ['#16161f', '#1e1e2e', '#cba6f7']
  },
  {
    id: 'terra',
    name: 'Terra',
    description: 'Earthy analog warmth with burnt orange',
    swatch: ['#1c1916', '#262220', '#e8833a']
  },
  {
    id: 'frappe',
    name: 'Frappé',
    description: 'Catppuccin Frappé — muted dusk with mauve',
    swatch: ['#292c3c', '#303446', '#ca9ee6']
  },
  {
    id: 'dracula',
    name: 'Dracula',
    description: 'Classic Dracula dark with vivid purple',
    swatch: ['#21222c', '#282a36', '#bd93f9']
  },
  {
    id: 'rose-pine',
    name: 'Rosé Pine',
    description: 'Soho vibes — muted rose and iris',
    swatch: ['#191724', '#1f1d2e', '#c4a7e7']
  },
  {
    id: 'gruvbox',
    name: 'Gruvbox',
    description: 'Retro warm dark with golden yellow',
    swatch: ['#201b1a', '#2b2423', '#fabd2f']
  }
]

const THEMES_BY_ID = new Map(AVAILABLE_THEMES.map((theme) => [theme.id, theme]))

// Saved ids from the pre-redesign catalog map to their nearest new theme so an
// existing preference never dangles on an unknown id.
const LEGACY_THEME_MAP = new Map(
  Object.entries({
    'classic-dark': 'studio',
    'classic-light': 'daylight',
    'catppuccin-frappe': 'frappe',
    'catppuccin-mocha': 'mocha',
    nord: 'aurora',
    'tokyo-night': 'midnight',
    'one-dark-pro': 'studio'
  })
)

function resolveThemeId(themeId) {
  if (THEMES_BY_ID.has(themeId)) return themeId
  return LEGACY_THEME_MAP.get(themeId) ?? null
}

// Without persisting or broadcasting.
function applyTheme(themeId) {
  document.documentElement.setAttribute('data-theme', themeId)
  document.body.setAttribute('data-theme', themeId)

  window.dispatchEvent(new CustomEvent('theme-changed', { detail: { theme: themeId } }))
}

function notifyThemeChange(themeId) {
  try {
    if (window?.electron?.ipcRenderer?.send) {
      window.electron.ipcRenderer.send('theme-changed-ipc', themeId)
    }
  } catch (e) {
    console.warn('Could not broadcast theme change via IPC', e)
  }
}

// Apply, persist and broadcast. False for an id that is neither a theme nor a
// legacy one.
export function setTheme(themeId) {
  const resolved = resolveThemeId(themeId)
  if (!resolved) {
    console.warn(`Theme '${themeId}' not found.`)
    return false
  }

  applyTheme(resolved)

  try {
    localStorage.setItem(THEME_KEY, resolved)
  } catch (e) {
    console.warn('Could not save theme preference to localStorage', e)
  }

  notifyThemeChange(resolved)

  return true
}

export function getTheme() {
  return document.documentElement.getAttribute('data-theme') || DEFAULT_THEME
}

// On app start: the saved theme, else the default for nothing (or an unknown id)
// saved. A legacy id is migrated to its nearest new theme.
export function initializeTheme() {
  let theme = DEFAULT_THEME

  try {
    const stored = localStorage.getItem(THEME_KEY)
    const saved = resolveThemeId(stored)
    if (saved) {
      theme = saved
      if (stored !== saved) localStorage.setItem(THEME_KEY, saved)
    }
  } catch (e) {
    console.warn('Could not read theme from localStorage', e)
  }

  applyTheme(theme)
}

// Theme changes broadcast from other windows.
export function listenForThemeUpdates() {
  try {
    if (window?.electron?.ipcRenderer?.on) {
      window.electron.ipcRenderer.on('theme-changed-ipc', (_, themeId) => {
        const resolved = resolveThemeId(themeId)
        if (resolved && resolved !== getTheme()) {
          applyTheme(resolved)
        }
      })
    }
  } catch (e) {
    console.warn('Could not listen for theme updates via IPC', e)
  }
}

export function getAvailableThemes() {
  return AVAILABLE_THEMES
}

export function getThemeById(themeId) {
  return THEMES_BY_ID.get(themeId) ?? null
}
