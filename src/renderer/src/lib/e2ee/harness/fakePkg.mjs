// A stand-in for the worker's WASM package (../pkg/pylon_e2ee.js), so receiveKeys.worker.test.mjs
// can drive worker.js through group changes without a delivery service. Its E2eeSession keeps
// what pylon-e2ee's Session keeps of epochs: each epoch entered (founding, a Welcome, a Commit)
// with the members of the group in it; at most four, the oldest one not sent under evicted;
// `retire` never drops the epoch sent under; a leave, a removal or another group's Welcome drops
// them all. What MLS would tell a real session, the test's group events carry as JSON:
//   CreateGroup.group_id  the group's name
//   Welcome.welcome       { group, members }
//   Commit.commit         { members } of the next epoch; without this client it removes it
// Keys are made up from the group, the epoch and the sender, the same way for every session.
import { createHash } from 'node:crypto'

const MAX_ROOTS = 4

// Every receive key handed out and every one freed, for the tests to compare.
export const counts = { exported: 0, freed: 0 }

const decoder = new TextDecoder()

export function fakeKey(group, epoch, sender) {
  return new Uint8Array(
    createHash('sha256').update(`${group}/${epoch}/${sender}`).digest().subarray(0, 16)
  )
}

export default async function init() {}

export function codecId() {
  return 0
}

export function senderKey() {
  return new Uint8Array(16)
}

export function supportedFormats() {
  return new Uint8Array([1])
}

export class FrameSource {
  free() {}
}

export class Receiver {
  setKey() {}
  removeKey() {}
  free() {}
}

export class Sender {
  setKey() {}
  clearKey() {}
  free() {}
}

export class E2eeSession {
  constructor(selfId) {
    this.self = selfId
    this.format = null
    this.group = null
    this.current = null
    this.roots = [] // { group, epoch, members }, oldest first
    this.sending = null
  }

  setParams(_ciphersuite, _externalSender, format) {
    this.format = format
  }

  keyPackage() {
    return new Uint8Array([1])
  }

  found(groupId) {
    this.forget()
    this.group = decoder.decode(groupId)
    this.current = 0
    this.enter([this.self])
    this.execute(0)
    return new Uint8Array([2])
  }

  join(epoch, welcome) {
    const { group, members } = JSON.parse(decoder.decode(welcome))
    if (group !== this.group) this.forget()
    this.group = group
    this.current = epoch
    this.enter(members)
  }

  proposals() {}

  commit() {
    return { commit: new Uint8Array([3]), welcome: undefined, free() {} }
  }

  applyCommit(epoch, commit) {
    if (this.group == null || epoch !== this.current) throw new Error('wrong-group')
    const { members } = JSON.parse(decoder.decode(commit))
    if (!members.includes(this.self)) {
      this.leave()
      return undefined
    }
    this.current = epoch + 1
    this.enter(members)
    return this.current
  }

  execute(epoch) {
    if (!this.roots.some((root) => root.epoch === epoch)) throw new Error('wrong-group')
    const replaced = this.sending
    this.sending = epoch
    return replaced != null && replaced !== epoch ? replaced : undefined
  }

  retire(epoch) {
    if (this.sending === epoch) return
    this.roots = this.roots.filter((root) => root.epoch !== epoch)
  }

  leave() {
    this.group = null
    this.current = null
    this.forget()
  }

  forget() {
    this.roots = []
    this.sending = null
  }

  enter(members) {
    this.roots = this.roots.filter((root) => root.epoch !== this.current)
    this.roots.push({
      group: this.group,
      epoch: this.current,
      members: [...new Set(members)].sort()
    })
    while (this.roots.length > MAX_ROOTS) {
      const at = this.roots.findIndex((root) => root.epoch !== this.sending)
      if (at < 0) break
      this.roots.splice(at, 1)
    }
  }

  get epoch() {
    return this.current ?? undefined
  }

  get sendingEpoch() {
    return this.sending ?? undefined
  }

  roster() {
    return this.roots.find((root) => root.epoch === this.current)?.members ?? []
  }

  callCode() {
    return '00000 00000 00000 00000 00000 00000'
  }

  sendingKey() {
    if (this.sending == null) return undefined
    return {
      format: this.format,
      epoch: this.sending & 0xff,
      key: fakeKey(this.group, this.sending, this.self),
      free() {}
    }
  }

  receiveKeys() {
    return this.roots.flatMap((root) =>
      root.members.map((sender) => {
        counts.exported++
        return {
          sender,
          format: this.format,
          epoch: root.epoch & 0xff,
          key: fakeKey(root.group, root.epoch, sender),
          free() {
            counts.freed++
          }
        }
      })
    )
  }

  free() {}
}
