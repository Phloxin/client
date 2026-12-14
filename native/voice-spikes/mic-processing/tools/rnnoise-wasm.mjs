// Runs the Electron client's RNNoise build (the @sapphi-red/web-noise-suppressor
// 0.3.5 worklet, which bundles @shiguredo/rnnoise-wasm 2022.2.0) over WAV files,
// framed exactly as the worklet frames it: 128-sample render quanta into a
// 1920-sample ring, one 480-sample RNNoise frame per 3.75 quanta, output read
// 640 samples behind. Samples are scaled by 0x7fff in and out, as the worklet does.
//
// node tools/rnnoise-wasm.mjs <client checkout> <input dir> <output dir> [--direct]
// --direct: call RNNoise on consecutive 480-sample frames with no worklet framing
// (for comparing the network against nnnoiseless sample by sample).
import fs from 'node:fs'
import path from 'node:path'
import { pathToFileURL } from 'node:url'
import { createRequire } from 'node:module'

// The emscripten glue only runs where it sees CommonJS require (it thinks it is in node otherwise not).
globalThis.require = createRequire(import.meta.url)

const [clientDir, inDir, outDir, mode] = process.argv.slice(2)
const pkg = path.join(clientDir, 'node_modules/@sapphi-red/web-noise-suppressor')
const map = JSON.parse(fs.readFileSync(path.join(pkg, 'dist/rnnoise/workletProcessor.js.map'), 'utf8'))
const idx = map.sources.findIndex((s) => s.includes('@shiguredo/rnnoise-wasm/dist/rnnoise.mjs'))
const genDir = path.join(path.dirname(path.dirname(path.resolve(outDir))), '.gen')
fs.mkdirSync(genDir, { recursive: true })
const modPath = path.join(genDir, 'shiguredo-rnnoise.mjs')
fs.writeFileSync(modPath, map.sourcesContent[idx])
globalThis.__dirname = genDir
globalThis.__filename = modPath
const { Rnnoise } = await import(pathToFileURL(modPath).href)
const wasm = fs.readFileSync(path.join(pkg, 'dist/rnnoise.wasm'))
const rnnoise = await Rnnoise.loadBinary(wasm)

function readWav(file) {
  const b = fs.readFileSync(file)
  let p = 12
  let fmt = null
  while (p < b.length) {
    const id = b.toString('ascii', p, p + 4)
    const len = b.readUInt32LE(p + 4)
    if (id === 'fmt ') fmt = { tag: b.readUInt16LE(p + 8), ch: b.readUInt16LE(p + 10), rate: b.readUInt32LE(p + 12), bits: b.readUInt16LE(p + 22) }
    if (id === 'data') {
      if (fmt.ch !== 1 || fmt.rate !== 48000) throw new Error(`${file}: need 48 kHz mono`)
      const n = len / (fmt.bits / 8)
      const x = new Float32Array(n)
      for (let i = 0; i < n; i++) x[i] = fmt.bits === 32 ? b.readFloatLE(p + 8 + 4 * i) : b.readInt16LE(p + 8 + 2 * i) / 32768
      return x
    }
    p += 8 + len + (len & 1)
  }
  throw new Error(`${file}: no data chunk`)
}

function writeWav(file, x) {
  const b = Buffer.alloc(44 + 4 * x.length)
  b.write('RIFF', 0)
  b.writeUInt32LE(36 + 4 * x.length, 4)
  b.write('WAVEfmt ', 8)
  b.writeUInt32LE(16, 16)
  b.writeUInt16LE(3, 20)
  b.writeUInt16LE(1, 22)
  b.writeUInt32LE(48000, 24)
  b.writeUInt32LE(48000 * 4, 28)
  b.writeUInt16LE(4, 32)
  b.writeUInt16LE(32, 34)
  b.write('data', 36)
  b.writeUInt32LE(4 * x.length, 40)
  for (let i = 0; i < x.length; i++) b.writeFloatLE(x[i], 44 + 4 * i)
  fs.writeFileSync(file, b)
}

// processor.ts from web-noise-suppressor 0.3.5, unchanged apart from the types.
function createSingleProcessor(module) {
  const denoiseState = module.createDenoiseState()
  const processFrame = (frame) => {
    for (let i = 0; i < frame.length; i++) frame[i] *= 0x7fff
    denoiseState.processFrame(frame)
    for (let i = 0; i < frame.length; i++) frame[i] /= 0x7fff
  }
  const bufferSize = 128
  const frameSize = 480
  const delay = (Math.floor(frameSize / bufferSize) + 1) * bufferSize + bufferSize
  const totalBufferSize = 1920
  const totalBuffer = new Float32Array(totalBufferSize)
  let input = 0
  let pos = totalBufferSize - frameSize * 2
  return {
    process(inputBuffer, outputBuffer) {
      totalBuffer.set(inputBuffer, input)
      input = (input + bufferSize) % totalBufferSize
      if (input === 128 || input === 512 || input === 1024 || input === 1536) {
        pos = (pos + frameSize) % totalBufferSize
        processFrame(totalBuffer.subarray(pos, pos + frameSize))
      }
      const start = (input + (totalBufferSize - delay)) % totalBufferSize
      outputBuffer.set(totalBuffer.subarray(start, start + bufferSize))
    },
    destroy: () => denoiseState.destroy()
  }
}

fs.mkdirSync(outDir, { recursive: true })
for (const name of fs.readdirSync(inDir).filter((f) => f.endsWith('.wav'))) {
  const x = readWav(path.join(inDir, name))
  const y = new Float32Array(x.length)
  if (mode === '--direct') {
    const st = rnnoise.createDenoiseState()
    const f = new Float32Array(480)
    for (let p = 0; p + 480 <= x.length; p += 480) {
      for (let i = 0; i < 480; i++) f[i] = x[p + i] * 32768
      st.processFrame(f)
      for (let i = 0; i < 480; i++) y[p + i] = f[i] / 32768
    }
    st.destroy()
  } else {
    const proc = createSingleProcessor(rnnoise)
    const out = new Float32Array(128)
    for (let p = 0; p + 128 <= x.length; p += 128) {
      proc.process(x.subarray(p, p + 128), out)
      y.set(out, p)
    }
    proc.destroy()
  }
  writeWav(path.join(outDir, name), y)
  console.log(`${name}: ${x.length} samples`)
}
