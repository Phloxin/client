// The sync rig's driver. Starts `media-probe sync` (the node and the sidecar sending the pattern
// and the tone on one transport) and a bare Electron viewer (sync.html), relays the signalling,
// drains the viewer's records through the run, and writes the records and what they say
// (sync-analysis.mjs) to <out>/<name>/.
//
//   node sync.mjs --name <run> [--seconds 45] [--rest-from 20] [--segment-seconds <s>]
//                 [--group shared|separate|cname] [--audio-target <ms>|unset] [--video-target <ms>]
//                 [--playout webaudio|element] [--ptime 10|20] [--tone-delay <ms>]
//                 [--link clean|tight] [--codec H264|H264High|AV1] [--set-codec-at <s>:<codec>]
//                 [--codec-order new-first|old-first]
//                 [--pattern <w>x<h>@<fps>] [--plain] [--out <dir>] [--reanalyse]
//
// The defaults are the app's: one stream id for both, the sound's target 40 ms, none on the
// picture, the app's WebAudio arrangement, 20 ms packets, a clean link, H264, E2EE.
//
// Needs Xvfb's DISPLAY, the client's dev shell (Electron through ELECTRON_OVERRIDE_DIST_PATH),
// a built probe (PROBE_BIN) and sidecar (PYLON_MEDIA_HOST, else beside the probe). Run it cut off
// from the desktop's sound: Chromium is started with its fake audio output and no audio input,
// and the run records whether any process of the viewer opened a sound device.
import { execFileSync, spawn } from 'node:child_process'
import { createWriteStream, existsSync, readdirSync, readFileSync, readlinkSync, statSync } from 'node:fs'
import { mkdir, mkdtemp, rm, writeFile } from 'node:fs/promises'
import { createRequire } from 'node:module'
import { tmpdir } from 'node:os'
import { createInterface } from 'node:readline'
import { dirname, join, resolve } from 'node:path'
import { analyse } from './sync-analysis.mjs'

const VIEWER = import.meta.dirname
const CLIENT = resolve(VIEWER, '../../..')
const { _electron: electron } = createRequire(join(CLIENT, 'e2e/package.json'))('playwright')
const { build } = await import('vite')

// ─── Options ─────────────────────────────────────────────────────

const DEFAULTS = {
  name: null,
  seconds: 45,
  'rest-from': 20,
  'segment-seconds': null,
  group: 'shared',
  'audio-target': '40',
  'video-target': null,
  playout: 'webaudio',
  ptime: '20',
  'tone-delay': '0',
  link: 'clean',
  codec: 'H264',
  'set-codec-at': null,
  'codec-order': 'new-first',
  pattern: '1280x720@60',
  plain: false,
  reanalyse: false,
  'real-audio-output': false,
  out: null
}

function parseArgs(argv) {
  const o = { ...DEFAULTS }
  for (let i = 0; i < argv.length; i++) {
    const key = argv[i].replace(/^--/, '')
    if (!(key in DEFAULTS)) throw new Error(`unknown option ${argv[i]}`)
    if (key === 'plain' || key === 'reanalyse' || key === 'real-audio-output') o[key] = true
    else o[key] = argv[++i]
  }
  if (!o.name) throw new Error('--name is required')
  if (!['shared', 'separate', 'cname'].includes(o.group)) throw new Error(`--group ${o.group}`)
  if (!['webaudio', 'element'].includes(o.playout)) throw new Error(`--playout ${o.playout}`)
  o.seconds = Number(o.seconds)
  o['rest-from'] = Number(o['rest-from'])
  o['segment-seconds'] = o['segment-seconds'] == null ? null : Number(o['segment-seconds'])
  o.audioTarget = o['audio-target'] === 'unset' ? null : Number(o['audio-target'])
  o.videoTarget = o['video-target'] == null ? null : Number(o['video-target'])
  if (o['set-codec-at']) {
    const [at, codec] = o['set-codec-at'].split(':')
    o.setCodec = { at: Number(at), codec }
  }
  return o
}

const options = parseArgs(process.argv.slice(2))
const OUT = resolve(options.out ?? process.env.SYNC_OUT ?? join(tmpdir(), 'media-probe-sync'))
const PROBE_BIN = process.env.PROBE_BIN ?? join(process.env.CARGO_TARGET_DIR ?? '/tmp/media-probe-target', 'release/media-probe')
const SIDECAR = process.env.PYLON_MEDIA_HOST ?? join(dirname(PROBE_BIN), 'pylon-media-host')
if (!options.reanalyse) {
  if (!existsSync(PROBE_BIN)) throw new Error(`no probe binary at ${PROBE_BIN}, build it or set PROBE_BIN`)
  if (!existsSync(SIDECAR)) throw new Error(`no sidecar at ${SIDECAR}, set PYLON_MEDIA_HOST`)
  if (process.platform === 'linux' && !process.env.DISPLAY) throw new Error('no DISPLAY, run under xvfb-run')
  if (options['real-audio-output'] && process.platform === 'linux') throw new Error('--real-audio-output is refused on Linux: the desktop\'s sound is not for tests')
}

const STATIC_ROOT = 'media-probe static root'
const VIEWER_ID = '1002'
const OWNER = '1001'
const STREAM_KEY = 'probe-stream'
// As the app makes it from a stream key (soup/index.js): the key's colons become dots.
const SHARED_STREAM_ID = `stream-${STREAM_KEY}`

const DESKTOP_ENV = ['WAYLAND_DISPLAY', 'NIXOS_OZONE_WL', 'XDG_SESSION_TYPE', 'XDG_BACKEND', 'GDK_BACKEND', 'QT_QPA_PLATFORM', 'SDL_VIDEODRIVER', 'CLUTTER_BACKEND', 'MOZ_ENABLE_WAYLAND', 'ELECTRON_OZONE_PLATFORM_HINT']
const sleep = (ms) => new Promise((r) => setTimeout(r, ms))
const stamp = () => new Date().toISOString()

function electronBinary() {
  const dist = process.env.ELECTRON_OVERRIDE_DIST_PATH
  if (dist) return join(dist, 'electron')
  return createRequire(join(CLIENT, 'package.json'))('electron')
}

function newestMtime(paths) {
  let newest = 0
  for (const path of paths) {
    const stat = statSync(path)
    newest = Math.max(newest, stat.isDirectory() ? newestMtime(readdirSync(path).map((n) => join(path, n))) : stat.mtimeMs)
  }
  return newest
}

// The page, built into the output directory (not the repository).
async function buildPage() {
  const outDir = join(OUT, 'page')
  const built = join(outDir, 'sync.html')
  const inputs = [join(VIEWER, 'sync.html'), join(VIEWER, 'sync.js'), join(CLIENT, 'src/renderer/src/lib/e2ee/worker.js'), join(CLIENT, 'src/renderer/src/lib/e2ee/pkg'), join(CLIENT, 'node_modules/mediasoup-client/package.json')]
  if (existsSync(built) && statSync(built).mtimeMs >= newestMtime(inputs)) return built
  console.log('building the sync page')
  await build({
    configFile: false,
    root: VIEWER,
    base: './',
    logLevel: 'warn',
    build: { outDir, emptyOutDir: true, target: 'esnext', minify: false, rollupOptions: { input: join(VIEWER, 'sync.html') } },
    worker: { format: 'es' }
  })
  return built
}

// ─── The probe ───────────────────────────────────────────────────

function startProbe(dir) {
  const args = ['sync', '--out', dir, '--codec', options.codec, '--ptime', options.ptime, '--tone-delay', options['tone-delay'], '--link', options.link, '--pattern', options.pattern]
  if (options.plain) args.push('--plain')
  const child = spawn(PROBE_BIN, args, { stdio: ['pipe', 'pipe', 'pipe'], env: { ...process.env, PYLON_MEDIA_HOST: SIDECAR } })
  const log = createWriteStream(join(dir, 'probe.log'))
  child.stderr.on('data', (d) => log.write(d))
  const exited = new Promise((r) => child.on('exit', (code, signal) => r({ code, signal })))
  const waiting = []
  const early = []
  createInterface({ input: child.stdout }).on('line', (line) => {
    let message
    try {
      message = JSON.parse(line)
    } catch {
      log.write(`[driver] not JSON on stdout: ${line}\n`)
      return
    }
    const key = Object.keys(message)[0]
    const at = waiting.findIndex((w) => w.key === key || key === 'error')
    if (at < 0) return early.push(message)
    const [waiter] = waiting.splice(at, 1)
    clearTimeout(waiter.timer)
    if (key === 'error') waiter.reject(new Error(`probe: ${message.error}`))
    else waiter.resolve(message[key])
  })
  function next(key, timeoutMs = 30_000) {
    const at = early.findIndex((m) => key in m || 'error' in m)
    if (at >= 0) {
      const [message] = early.splice(at, 1)
      if ('error' in message) return Promise.reject(new Error(`probe: ${message.error}`))
      return Promise.resolve(message[key])
    }
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        const i = waiting.findIndex((w) => w.timer === timer)
        if (i >= 0) waiting.splice(i, 1)
        reject(new Error(`no ${key} from the probe within ${timeoutMs} ms`))
      }, timeoutMs)
      waiting.push({ key, resolve, reject, timer })
    })
  }
  const ask = (message, key, timeoutMs) => {
    child.stdin.write(JSON.stringify(message) + '\n')
    return next(key, timeoutMs)
  }
  async function stop() {
    if (child.exitCode == null && child.signalCode == null) {
      try {
        child.stdin.write(JSON.stringify({ stop: true }) + '\n')
        child.stdin.end()
      } catch {
        // Already gone.
      }
      const result = await Promise.race([exited, sleep(20_000).then(() => null)])
      if (!result) child.kill('SIGKILL')
    }
    const result = await exited
    await new Promise((r) => log.end(r))
    return result
  }
  return { child, next, ask, stop }
}

// ─── The viewer ──────────────────────────────────────────────────

function descendants(pid) {
  let out = []
  try {
    const children = execFileSync('pgrep', ['-P', String(pid)], { encoding: 'utf8' }).split('\n').filter(Boolean).map(Number)
    for (const child of children) out = out.concat(child, descendants(child))
  } catch {
    // pgrep exits 1 when there are none.
  }
  return out
}

// Sound devices and sound servers any process of the tree has open (Linux): /dev/snd, PipeWire
// and PulseAudio sockets.
function soundHandles(pids) {
  const found = []
  if (process.platform !== 'linux') return { checked: false, found }
  for (const pid of pids) {
    let fds = []
    try {
      fds = readdirSync(`/proc/${pid}/fd`)
    } catch {
      continue
    }
    for (const fd of fds) {
      let target = ''
      try {
        target = readlinkSync(`/proc/${pid}/fd/${fd}`)
      } catch {
        continue
      }
      if (target.startsWith('/dev/snd')) found.push({ pid, target })
    }
  }
  // Unix sockets connected to a sound server show only as inodes; the environment says where
  // they would go.
  const env = {}
  for (const pid of pids) {
    let vars = []
    try {
      vars = readFileSync(`/proc/${pid}/environ`, 'latin1').split('\0')
    } catch {
      continue
    }
    for (const v of vars) {
      const at = v.indexOf('=')
      const k = v.slice(0, at)
      if (['XDG_RUNTIME_DIR', 'PIPEWIRE_REMOTE', 'PIPEWIRE_RUNTIME_DIR', 'PULSE_SERVER', 'DBUS_SESSION_BUS_ADDRESS'].includes(k)) {
        env[k] ??= new Set()
        env[k].add(v.slice(at + 1))
      }
    }
  }
  for (const k of Object.keys(env)) env[k] = [...env[k]]
  return { checked: true, found, env, pids: pids.length }
}

async function startViewer(dir, page) {
  const userData = await mkdtemp(join(tmpdir(), 'media-probe-sync-'))
  const log = createWriteStream(join(dir, 'console.log'))
  const pageErrors = []
  const write = (source, text) => {
    for (const line of String(text).split('\n')) if (line.trim()) log.write(`${stamp()} [${source}] ${line}\n`)
  }
  const env = { ...process.env, SYNC_PAGE: page }
  for (const key of DESKTOP_ENV) delete env[key]
  const app = await electron.launch({
    executablePath: electronBinary(),
    args: [join(VIEWER, 'main-sync.cjs'), '--no-sandbox', `--user-data-dir=${userData}`, ...(options['real-audio-output'] ? [] : ['--disable-audio-output']), '--disable-audio-input', '--autoplay-policy=no-user-gesture-required', '--enable-logging=stderr', '--v=0'],
    env,
    timeout: 60_000
  })
  const pid = app.process().pid
  app.process().stdout.on('data', (d) => write('main', d))
  app.process().stderr.on('data', (d) => write('main', d))
  const pageHandle = await app.firstWindow({ timeout: 60_000 })
  pageHandle.on('console', (msg) => write(`console.${msg.type()}`, msg.text()))
  pageHandle.on('pageerror', (err) => {
    pageErrors.push(String(err?.stack ?? err))
    write('pageerror', err?.stack ?? err)
  })
  await pageHandle.waitForLoadState('load')
  await pageHandle.waitForFunction(() => window.sync != null, null, { timeout: 30_000 })
  async function close() {
    const tree = [pid, ...descendants(pid)]
    const closed = app.close().then(() => true, () => false)
    await Promise.race([closed, sleep(15_000)])
    for (const p of tree.reverse()) {
      try {
        process.kill(p, 'SIGKILL')
      } catch {
        // Exited with the app.
      }
    }
    await new Promise((r) => log.end(r))
    await rm(userData, { recursive: true, force: true })
  }
  return { app, page: pageHandle, pid, pageErrors, close }
}

// ─── Records ─────────────────────────────────────────────────────

function readCsv(path) {
  if (!existsSync(path)) return []
  const [head, ...lines] = readFileSync(path, 'utf8').trim().split('\n')
  const keys = head.split(',')
  return lines.filter(Boolean).map((line) => Object.fromEntries(line.split(',').map((v, i) => [keys[i], Number.isNaN(Number(v)) ? v : Number(v)])))
}

function csv(rows, keys) {
  const cell = (v) => (v == null ? '' : typeof v === 'number' ? String(Math.round(v * 1000) / 1000) : JSON.stringify(v))
  return [keys.join(','), ...rows.map((r) => keys.map((k) => cell(r[k])).join(','))].join('\n') + '\n'
}

// ─── One run ─────────────────────────────────────────────────────

async function run() {
  const dir = join(OUT, options.name)
  await rm(dir, { recursive: true, force: true })
  await mkdir(dir, { recursive: true })
  const page = await buildPage()
  const records = { frames: [], onsets: [], outputTimes: [], sources: [], stats: [], clock: [], events: [] }
  const result = { name: options.name, options, startedAt: stamp(), error: null }
  let probe = null
  let viewer = null
  const marks = []
  try {
    probe = startProbe(dir)
    const routing = await probe.next('routing', 60_000)
    result.routing = { ...routing, routerRtpCapabilities: undefined, transport: undefined }
    viewer = await startViewer(dir, page)
    const { page: p } = viewer
    await p.exposeFunction('syncConnect', async (dtlsParameters) => {
      await probe.ask({ connect: { dtlsParameters } }, 'connected')
      return true
    })
    const setup = await p.evaluate((arg) => window.sync.setup(arg), {
      routing,
      e2ee: { mode: 'static', root: STATIC_ROOT, selfId: VIEWER_ID },
      owner: OWNER,
      streamKey: STREAM_KEY,
      sharedStreamId: SHARED_STREAM_ID
    })
    result.handler = setup.handler
    const consumers = await probe.ask({ consume: { rtpCapabilities: setup.rtpCapabilities } }, 'consumers')
    const consumeOptions = { group: options.group, audioTarget: options.audioTarget, videoTarget: options.videoTarget, playout: options.playout }
    result.consumed = await p.evaluate(([c, o]) => window.sync.consume(c, o), [consumers, consumeOptions])
    const resumed = await probe.ask({ resume: true }, 'resumed')
    result.resumedUnixMs = resumed.unixMs
    const started = Date.now()
    const drain = async () => {
      const got = await p.evaluate(() => window.sync.drain())
      for (const [key, list] of Object.entries(got)) records[key].push(...list)
    }
    let codecDone = !options.setCodec
    let nextStats = started + 5000
    const probeStats = []
    while (Date.now() - started < options.seconds * 1000) {
      await sleep(Math.min(2000, started + options.seconds * 1000 - Date.now()))
      await drain()
      if (!codecDone && Date.now() - started >= options.setCodec.at * 1000) {
        codecDone = true
        const changed = await probe.ask({ set_codec: { codec: options.setCodec.codec, rtpCapabilities: setup.rtpCapabilities } }, 'codec_set', 15_000)
        const replaced = await p.evaluate(([c, o, order]) => window.sync.replaceVideo(c, o, order), [changed.consumer, consumeOptions, options['codec-order']])
        const resumedVideo = await probe.ask({ resume_video: true }, 'resumed_video')
        result.codecChange = { ...changed, consumer: undefined, replaced, resumedVideoUnixMs: resumedVideo.unixMs }
        marks.push({ name: `set_codec ${options.setCodec.codec}`, unixMs: changed.askedUnixMs, before: 2, after: 5, restAfter: 15 })
      }
      if (Date.now() >= nextStats) {
        nextStats += 5000
        probeStats.push(await probe.ask({ stats: true }, 'stats'))
        if (!result.sound) result.sound = soundHandles([viewer.pid, ...descendants(viewer.pid), probe.child.pid, ...descendants(probe.child.pid)])
      }
    }
    result.probeStats = probeStats.slice(-1)
    await p.evaluate(() => window.sync.stop())
    await drain()
  } catch (err) {
    result.error = String(err?.stack ?? err)
    console.error(`${options.name}: ${result.error}`)
  } finally {
    if (viewer) {
      result.pageErrors = viewer.pageErrors
      await viewer.close()
    }
    if (probe) result.probeExit = await probe.stop()
  }

  // The records as they came.
  result.marks = marks
  await writeFile(join(dir, 'records.json'), JSON.stringify(records))
  await writeFile(join(dir, 'result.json'), JSON.stringify(result, null, 2) + '\n')
  return conclude(dir, result, records)
}

// What the records of the run in `dir` say, into result.json and the CSV files.
async function conclude(dir, result, records) {
  const reports = readCsv(join(dir, 'sender-reports.csv'))
  const soundReports = reports.filter((r) => r.kind === 'audio').map((r) => ({ ntpUnixMs: r.ntp_unix_ms, rtpTs: r.rtp_ts }))
  if (!result.error && records.clock.length) {
    const analysis = analyse({
      epochUnixMs: result.routing.epochUnixMs,
      clock: records.clock,
      frames: records.frames,
      onsets: records.onsets,
      outputTimes: records.outputTimes,
      sources: records.sources,
      stats: records.stats,
      reports: soundReports,
      sampleRate: result.consumed?.context?.sampleRate ?? 48000,
      playout: result.options.playout,
      restFrom: options['rest-from'],
      segmentSeconds: options['segment-seconds'],
      marks: result.marks ?? []
    })
    const { seconds, chromiumSeries, windows, ...summary } = analysis
    result.summary = summary
    await writeFile(join(dir, 'seconds.csv'), csv(seconds, ['second', 't', 'captured', 'display', 'pulled', 'webaudio', 'heard', 'skew', 'skewPulled', 'skewWebaudio', 'skewElement', 'videoDelay', 'audioDelayPulled', 'audioDelayHeard', 'audioDelayWebaudio', 'audioDelayElement', 'webaudioAfterPull', 'presentedGap', 'luma', 'pulseLengthMs']))
    await writeFile(join(dir, 'chromium.csv'), csv(chromiumSeries, ['t', 'v', 'videoEstimateMs', 'audioEstimateMs']))
    const flat = windows.map((w) => ({
      t: w.t,
      playoutMs: w.playoutMs,
      videoDelayMs: w.video?.delayMs,
      videoTargetMs: w.video?.targetMs,
      videoMinimumMs: w.video?.minimumMs,
      framesDecoded: w.video?.framesDecoded,
      framesDropped: w.video?.framesDropped,
      videoLost: w.video?.packetsLost,
      audioDelayMs: w.audio?.delayMs,
      audioTargetMs: w.audio?.targetMs,
      audioMinimumMs: w.audio?.minimumMs,
      concealed: w.audio?.concealedSamples,
      concealedRate: w.audio?.concealedRate,
      audioLost: w.audio?.packetsLost,
      audioReceived: w.audio?.packetsReceived
    }))
    await writeFile(join(dir, 'windows.csv'), csv(flat, Object.keys(flat[0] ?? { t: 0 })))
  }
  await writeFile(join(dir, 'result.json'), JSON.stringify(result, null, 2) + '\n')
  return result
}

// --reanalyse: what an earlier run's records say, with this analysis and the --rest-from and
// --segment-seconds given now.
async function reanalyse() {
  const dir = join(OUT, options.name)
  const result = JSON.parse(readFileSync(join(dir, 'result.json'), 'utf8'))
  const records = JSON.parse(readFileSync(join(dir, 'records.json'), 'utf8'))
  return conclude(dir, result, records)
}

const result = options.reanalyse ? await reanalyse() : await run()
const s = result.summary
const o = result.options
console.log(`\n=== ${o.name} ${JSON.stringify({ group: o.group, audioTarget: o.audioTarget, videoTarget: o.videoTarget, playout: o.playout, ptime: o.ptime, toneDelay: o['tone-delay'], link: o.link, codec: o.codec })}`)
if (result.error) console.log(`ERROR ${result.error.split('\n')[0]}`)
if (s) {
  console.log(`rendered skew (sound minus picture): ${JSON.stringify(s.skew)}`)
  console.log(`Chromium's skew (picture minus sound estimatedPlayoutTimestamp): ${JSON.stringify(s.chromium)}`)
  console.log(`picture delay: ${JSON.stringify(s.videoDelay)}`)
  console.log(`sound delay heard: ${JSON.stringify(s.audioDelayHeard)}, pulled: ${JSON.stringify(s.audioDelayPulled)}`)
  console.log(`at rest: ${JSON.stringify(s.rest)}`)
  console.log(`clock: ${JSON.stringify(s.clock)}, sound devices: ${JSON.stringify(result.sound)}`)
}
console.log(`records in ${join(OUT, options.name)}`)
process.exit(result.error ? 1 : 0)
