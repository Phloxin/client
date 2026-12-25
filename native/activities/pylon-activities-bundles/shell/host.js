// The page's one way to the client's native side, and the only file that knows how that is bound.
// PROTOCOL.md has what goes through it.
//
//   post(json, bytes)  sends a message: its JSON as a string, and beside it a Uint8Array or
//                      undefined.
//   onMessage(fn)      sets the one listener, called as fn(json, bytes) the same way for each
//                      message from the native side.
//
// The client's web helper puts `pylonHost` into this page's window, and into no other frame's. It
// takes and gives whole ArrayBuffers.

export const host = {
  post(json, bytes) {
    const whole = bytes && bytes.byteLength === bytes.buffer.byteLength
    window.pylonHost.post(json, bytes && (whole ? bytes : bytes.slice()).buffer)
  },
  onMessage(fn) {
    window.pylonHost.onMessage = (json, buffer) => fn(json, buffer && new Uint8Array(buffer))
  }
}
