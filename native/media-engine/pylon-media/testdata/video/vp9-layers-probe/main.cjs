// Probe: every frame a VP9 L3T3_KEY sender hands its encoded-frame transform, written out as JSON
// lines with the frame's bytes (base64). Chromium's fake camera, a loopback pair of peer
// connections, no sound. Runs under Xvfb only.
const { app, BrowserWindow } = require('electron');
const fs = require('fs');
const path = require('path');
const out = fs.createWriteStream(process.env.PROBE_OUT);
app.setPath('userData', process.env.PROBE_USER_DATA);
app.commandLine.appendSwitch('use-fake-device-for-media-stream', 'fps=30');
app.commandLine.appendSwitch('use-fake-ui-for-media-stream');
app.whenReady().then(() => {
  const win = new BrowserWindow({ show: false, width: 640, height: 400, webPreferences: { backgroundThrottling: false } });
  win.webContents.on('console-message', (event, level, message) => {
    const text = typeof message === 'string' ? message : event.message;
    out.write(text + '\n');
    if (text === 'DONE' || text.startsWith('FATAL')) {
      out.end(() => app.quit());
    }
  });
  win.loadFile(path.join(__dirname, 'page.html'));
  setTimeout(() => { out.write('FATAL timeout\n'); out.end(() => app.exit(3)); }, 20000);
});
