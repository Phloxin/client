# vp9-webcam-layer-switch-up.pylonrtp

The same kind of VP9 webcam (L3T3_KEY), from a second run, while the watcher asked the node for
spatial layer 0 and then, 1.2 s after its sink was added, for layer 2 (`ConfigureSink`
`layers`). 76 packets, 29 pictures, 0.9 s.

- From the first record: a key picture the watcher's key frame request brought (the node had
  forwarded only spatial 0 since the sink began), cut to spatial 0 alone, marker on spatial 0's
  last packet; then about 20 pictures of spatial 0 alone, each with the marker (the highest
  layer forwarded).
- The switch up comes at a key picture of all three layers (the node said `SinkLayers` spatial
  2 at that picture), marker on spatial 2 only; after it, spatial 2 alone with the marker.
- Sequence numbers continue without a gap across the switch; trailer counters rise throughout.

Test: `recv::video::capture::tests::across_a_switch_up_from_the_lowest_vp9_layer_the_marker_follows_the_top_layer_and_the_switch_is_a_key_picture`.

## Format and capture

The voice CLI's `--capture-video` format, version 1, little-endian (written by
`native/voice/pylon-voice-cli/src/capture.rs`, read by `pylon-media/src/recv/video/capture.rs`):
a header (magic `PYLNRTP\0`, version, codec name, payload type, clock rate, SSRC, RTX SSRC, the
consumer's `scalabilityMode`), then one record per packet: stage (0 arrived, 1 ordered, 2 gap),
marker, sequence number (unwrapped), RTP timestamp, arrival in µs from the first record kept, lost
(a gap's), length, payload. Every packet appears twice: as it reached the sink's worker
(arrived) and as the packet buffer handed it on (ordered).

Captured 2026-12-16 on the dev box through the dev voice node, by `e2e/rig/n2-capture.sh`
(scenario `e2e/scenarios/n2-capture.mjs`): pair b in `harness-b1`. The sender was Electron (the
main checkout's `out/` of 2026-12-15, Chromium's own voice and video, under Xvfb, software
encoders) sending Chromium's fake camera, 1280x720 at 30 frames a second; the app sealed every
frame with E2EE. The watcher was `pylon-voice-cli join --watch webcam --capture-video`, stating the
app's own video receive capabilities, with timed key frame and layer requests. Cut from the full
capture (kept in `e2e/rig/work/n2-fixtures/captures/`) by `e2e/rig/n2-capture-tool.mjs trim`.

Payloads are as on the wire, still encrypted: no key is here and nothing decrypted. What stays
clear is what a depacketizer reads: the VP9 payload descriptor, the H264 NAL unit headers and
parameter sets (and a slice header up to its PPS id), and the E2EE trailer at each sealed
frame's end (tag, counter, kid, epoch, size, `FA FA`).

## What the tests on it can and cannot establish

They check that every frame boundary the codec's own bits give ends in a well-formed E2EE
trailer with counters rising: a boundary drawn in the wrong place would almost never end in one.
Without the key they cannot establish that a frame opens, that its length is exactly right, or
that it decodes; and this run had no loss, no reordering and no NACK, so no repair is in here.
