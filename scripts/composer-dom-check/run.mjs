// Composer DOM checks: what node tests cannot show (sizing, scroll, IME
// composition, clipboard, drag and drop, focus). The real ComposerEditor and
// ChatPanel with the app's CSS, driven through real input
// (Chrome DevTools Protocol key, mouse, drag and IME events, the system clipboard)
// in the dev shell's Electron under Xvfb. No backend, no account, no sound.
//
// From the client root:
//
//   nix shell nixpkgs#xvfb-run -c xvfb-run -a -s "-screen 0 1600x1000x24" \
//     nix develop -c node scripts/composer-dom-check/run.mjs [check-name-filter]
//
// Prints one line per check and exits non-zero when any fails.
import { spawn } from 'node:child_process'
import { dirname, join } from 'node:path'
import { fileURLToPath } from 'node:url'

import react from '@vitejs/plugin-react'
import { build } from 'vite'

const here = dirname(fileURLToPath(import.meta.url))
const dist = join(here, 'dist')

// xvfb-run points XAUTHORITY at its own temp file; anything else would open
// the window on the desktop.
if (!process.env.DISPLAY || !/xvfb-run/.test(process.env.XAUTHORITY || '')) {
  console.error('Run under xvfb-run (see the comment at the top of this file).')
  process.exit(2)
}
const electron = process.env.ELECTRON_EXEC_PATH
if (!electron) {
  console.error('ELECTRON_EXEC_PATH is not set: run inside `nix develop`.')
  process.exit(2)
}

await build({
  root: join(here, 'page'),
  base: './',
  configFile: false,
  logLevel: 'warn',
  plugins: [react()],
  build: { outDir: dist, emptyOutDir: true, minify: false, target: 'esnext' }
})

// Without these Electron ignores Xvfb and opens on the Wayland desktop.
const env = { ...process.env, DC_DIST: dist, DC_FILTER: process.argv[2] || '' }
for (const k of ['WAYLAND_DISPLAY', 'NIXOS_OZONE_WL', 'XDG_SESSION_TYPE']) delete env[k]

const child = spawn(
  electron,
  [join(here, 'main.mjs'), '--no-sandbox', '--ozone-platform=x11', '--mute-audio'],
  { env, stdio: 'inherit' }
)
child.on('exit', (code, signal) => process.exit(signal ? 1 : (code ?? 1)))
