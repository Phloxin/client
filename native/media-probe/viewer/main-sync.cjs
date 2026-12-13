// Electron main for the sync viewer: one window with the page built at SYNC_PAGE, no app code.
// Sound goes nowhere: sync.mjs starts this with Chromium's fake audio output.
const { app, BrowserWindow } = require('electron')

app.whenReady().then(() => {
  const win = new BrowserWindow({
    width: 1280,
    height: 720,
    useContentSize: true,
    show: true,
    webPreferences: { backgroundThrottling: false, autoplayPolicy: 'no-user-gesture-required' }
  })
  win.loadFile(process.env.SYNC_PAGE)
})

app.on('window-all-closed', () => app.quit())
