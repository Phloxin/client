// The mic graph's wiring, on fake nodes.
//   node --test src/renderer/src/lib/micGraph.test.mjs
import assert from 'node:assert/strict'
import test from 'node:test'

import { buildMicGraph } from './micGraph.js'
import { createVoiceInput } from './voiceAudio.js'
import { createLevelGateController } from './levelActivity.js'

function fakeNode(kind) {
  return {
    kind,
    connections: [],
    disconnects: 0,
    connect(target) {
      this.connections.push(target)
    },
    disconnect() {
      this.disconnects++
    }
  }
}

// Records every node it creates, so stop() can be checked against all of them.
function fakeContext() {
  const created = []
  const make = (kind) => {
    const node = fakeNode(kind)
    created.push(node)
    return node
  }
  return {
    created,
    currentTime: 0,
    createMediaStreamSource: () => make('source'),
    createGain() {
      const node = make('gain')
      node.gain = {
        value: 1,
        setValueAtTime(value) {
          this.value = value
        },
        cancelScheduledValues() {},
        linearRampToValueAtTime(value) {
          this.value = value
        }
      }
      return node
    }
  }
}

// The real voice input and gate controller; fake readers and a fake pool.
function fakeCollaborators({ level = 50, outputLevel = 40, acquire = null } = {}) {
  const readers = []
  const rnnoise = { nodes: [], releases: [] }
  return {
    readers,
    rnnoise,
    collaborators: {
      createVoiceInput,
      createLevelReader(audioContext) {
        const input = audioContext.createGain()
        input.kind = 'reader'
        const value = readers.length === 0 ? level : outputLevel
        const reader = {
          input,
          nodes: [input],
          reads: 0,
          read() {
            reader.reads++
            return value
          },
          raw: () => value + 1,
          wide: () => ({ level: value - 1, raw: value + 2 })
        }
        readers.push(reader)
        return reader
      },
      acquireRnnoise:
        acquire ??
        (async () => {
          const node = fakeNode('rnnoise')
          rnnoise.nodes.push(node)
          return node
        }),
      releaseRnnoise: (audioContext, node) => rnnoise.releases.push(node),
      createLevelGateController
    }
  }
}

const fakeStream = () => ({ getAudioTracks: () => [{ getSettings: () => ({ channelCount: 2 }) }] })

// The chain from the source through every node that is not an analysis input.
function chainFrom(source) {
  const chain = [source]
  for (;;) {
    const next = chain.at(-1).connections.filter((node) => node.kind !== 'reader')
    if (next.length === 0) return chain
    assert.equal(next.length, 1, `${chain.at(-1).kind} feeds one chain node`)
    chain.push(next[0])
  }
}

function quiet(t) {
  t.mock.method(console, 'log', () => {})
  t.mock.method(console, 'error', () => {})
}

for (const hifiVoice of [false, true]) {
  for (const useRnnoise of [false, true]) {
    for (const useVolumeGate of [false, true]) {
      const name = `hifi=${hifiVoice} rnnoise=${useRnnoise} gate=${useVolumeGate}`
      test(`mic graph wiring: ${name}`, async (t) => {
        quiet(t)
        const context = fakeContext()
        const { collaborators, readers, rnnoise } = fakeCollaborators()
        const graph = await buildMicGraph(
          collaborators,
          context,
          fakeStream(),
          { hifiVoice, useRnnoise, useVolumeGate },
          { threshold: 15 }
        )

        const wantsRnnoise = useRnnoise && !hifiVoice
        assert.deepEqual(graph.plan, {
          stereo: hifiVoice,
          rnnoise: wantsRnnoise,
          gate: useVolumeGate
        })
        assert.equal(graph.gated, useVolumeGate)
        assert.equal(graph.context, context)
        // The mono denoiser never runs on a stereo graph.
        assert.equal(rnnoise.nodes.length, wantsRnnoise ? 1 : 0)

        // source -> fold -> [rnnoise] -> [gate] = output
        const [source, fold, ...rest] = chainFrom(context.created[0])
        assert.equal(source.kind, 'source')
        assert.equal(fold.kind, 'gain')
        assert.equal(fold.channelCount, hifiVoice ? 2 : 1)
        assert.equal(fold.channelCountMode, 'explicit')
        const expected = [...(wantsRnnoise ? ['rnnoise'] : []), ...(useVolumeGate ? ['gain'] : [])]
        assert.deepEqual(
          rest.map((node) => node.kind),
          expected
        )
        if (wantsRnnoise) assert.equal(rest[0], rnnoise.nodes[0])
        const chain = [fold, ...rest]
        assert.equal(graph.output, chain.at(-1), 'the output is the last chain node')

        // The level reader hangs off the node before the gate.
        const preGate = useVolumeGate ? chain.at(-2) : chain.at(-1)
        assert.equal(readers.length, useVolumeGate ? 2 : 1, 'a second reader only with a gate')
        assert.ok(preGate.connections.includes(readers[0].input), 'level read before the gate')
        if (useVolumeGate) {
          assert.deepEqual(graph.output.connections, [readers[1].input], 'output read after it')
        }

        // update() reads each reader exactly once.
        const reading = graph.update(15)
        for (const reader of readers) assert.equal(reader.reads, 1)
        assert.equal(reading.level, 50)
        if (useVolumeGate) {
          assert.equal(reading.gateOpen, true, 'a level of 50 opens a gate at 15')
          assert.deepEqual(reading.output, { level: 40, raw: 41, wide: { level: 39, raw: 42 } })
        } else {
          assert.equal(reading.gateOpen, true, 'no gate is an open gate')
          assert.deepEqual(reading.output, { level: 50, raw: 51, wide: { level: 49, raw: 52 } })
        }
        assert.equal(graph.gateOpen(), true)

        // stop() detaches every node it made and hands RNNoise back once.
        graph.stop()
        graph.stop()
        for (const node of context.created) {
          assert.ok(node.disconnects > 0, `${node.kind} disconnected`)
        }
        assert.deepEqual(
          rnnoise.releases,
          rnnoise.nodes,
          'RNNoise released once, even on two stops'
        )
        // The pool detaches a released node; the graph never touches it again.
        for (const node of rnnoise.nodes) assert.equal(node.disconnects, 0)
      })
    }
  }
}

test('a gate under its threshold stays closed and gateOpen says so', async (t) => {
  quiet(t)
  const { collaborators } = fakeCollaborators({ level: 5 })
  const graph = await buildMicGraph(
    collaborators,
    fakeContext(),
    fakeStream(),
    { useVolumeGate: true },
    { threshold: 15 }
  )
  assert.equal(graph.update(15).gateOpen, false)
  assert.equal(graph.gateOpen(), false)
})

test('an RNNoise failure leaves the graph without it', async (t) => {
  quiet(t)
  const context = fakeContext()
  const { collaborators, rnnoise } = fakeCollaborators({
    acquire: async () => {
      throw new Error('worklet fault')
    }
  })
  const graph = await buildMicGraph(collaborators, context, fakeStream(), {
    useRnnoise: true,
    useVolumeGate: true
  })
  assert.deepEqual(
    chainFrom(context.created[0]).map((node) => node.kind),
    ['source', 'gain', 'gain']
  )
  assert.equal(graph.plan.rnnoise, true, 'the plan still asks for it')
  graph.stop()
  assert.deepEqual(rnnoise.releases, [])
})

test('a half-built graph is torn down before the error is rethrown', async (t) => {
  quiet(t)
  const context = fakeContext()
  const { collaborators, rnnoise } = fakeCollaborators()
  collaborators.createLevelReader = () => {
    throw new Error('analyser fault')
  }
  await assert.rejects(
    buildMicGraph(collaborators, context, fakeStream(), { useRnnoise: true }),
    /analyser fault/
  )
  for (const node of context.created) assert.ok(node.disconnects > 0, `${node.kind} disconnected`)
  assert.deepEqual(rnnoise.releases, rnnoise.nodes)
  assert.equal(rnnoise.nodes.length, 1)
})
