// The one place a mic graph is wired, for the live chain and the settings meter
// alike. No browser imports (collaborators come in as arguments), so node:test
// can check the wiring; soup/localAudio.js binds the real ones.
//
// Two reading points:
//   level  - after suppression, before the gate: what the gate decides on and
//            what the settings bar shows.
//   output - the last node before the encoder: what is sent. The ring, the
//            muted warning, auto-idle and Test Mic all read here.
//
// Extension-qualified so node:test can load this module directly.
import { micGraphPlan } from './micAudioProfile.js'

export async function buildMicGraph(
  {
    createVoiceInput,
    createLevelReader,
    acquireRnnoise,
    releaseRnnoise,
    createLevelGateController
  },
  audioContext,
  stream,
  micSettings,
  { threshold } = {}
) {
  const plan = micGraphPlan(micSettings)
  const { source, input } = createVoiceInput(audioContext, stream, { stereo: plan.stereo })
  // Every node this graph creates, so stop() can detach them from a context
  // that may live on (the live chain's is shared across publishes).
  const nodes = [source, input]
  let node = input
  let rnnoiseNode = null

  const stop = () => {
    for (const graphNode of nodes) {
      try {
        graphNode.disconnect()
      } catch {
        // A partially built or already-stopped graph is safe to ignore.
      }
    }
    // Never destroy() a pooled node: hand it back for the next graph in this
    // context (the pool detaches it). Cleared so a second stop() can't release
    // a node another graph has taken since.
    if (rnnoiseNode) releaseRnnoise(audioContext, rnnoiseNode)
    rnnoiseNode = null
  }

  try {
    if (plan.rnnoise) {
      let acquired = null
      try {
        acquired = await acquireRnnoise(audioContext)
        node.connect(acquired)
        rnnoiseNode = acquired
        node = acquired
        console.log('[Soup] RNNoise denoiser applied')
      } catch (err) {
        // A node acquired but not wired in goes back to the pool.
        if (acquired) releaseRnnoise(audioContext, acquired)
        // Carry on with the fold and whatever processing remains.
        console.error('[Soup] RNNoise init failed, skipping:', err)
      }
    }

    // Analysis is a sidechain so the speech-band filters never color outgoing
    // audio.
    const levelReader = createLevelReader(audioContext)
    nodes.push(...levelReader.nodes)
    node.connect(levelReader.input)

    let gateController = null
    let output = node
    let outputReader = levelReader
    if (plan.gate) {
      const gate = audioContext.createGain()
      nodes.push(gate)
      node.connect(gate)
      gateController = createLevelGateController(audioContext, gate, levelReader.read, {
        threshold
      })
      output = gate
      // The gate changes what is sent, so the output needs its own reading.
      outputReader = createLevelReader(audioContext)
      nodes.push(...outputReader.nodes)
      gate.connect(outputReader.input)
    }

    const outputReading = (level) => ({
      level,
      raw: outputReader.raw(),
      wide: outputReader.wide()
    })

    return {
      plan,
      context: audioContext,
      output,
      gated: plan.gate,
      // One step: read the level and move the gate. Returns the level the bar
      // shows and the gate decides on, and the reading at the output.
      update(nextThreshold) {
        if (!gateController) {
          const level = levelReader.read()
          return { level, gateOpen: true, output: outputReading(level) }
        }
        const { level, open } = gateController.update(nextThreshold)
        return { level, gateOpen: open, output: outputReading(outputReader.read()) }
      },
      gateOpen: () => gateController?.isOpen() ?? true,
      stop
    }
  } catch (err) {
    // Tear the half-built graph down like a finished one. Its source must be
    // detached before the pooled node goes back, or the next graph to take that
    // node would also hear this capture.
    stop()
    throw err
  }
}
