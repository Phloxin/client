// Releases a capture, closing its OS device handle. Safe on null. Only call once nothing
// (a producer, a processing graph) still reads the stream.
export function stopStreamTracks(stream) {
  stream?.getTracks().forEach((track) => track.stop())
}
