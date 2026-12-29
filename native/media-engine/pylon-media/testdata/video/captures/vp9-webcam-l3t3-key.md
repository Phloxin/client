# vp9-webcam-l3t3-key.pylonrtp

A Chromium VP9 webcam with spatial layers (`scalabilityMode` L3T3_KEY), payload type 103,
consumer at its default layers. 162 packets, 30 pictures, 1 s: the sink's first packet (the node
starts a consumer at a key picture) to Chromium's switch to H264 simulcast under Xvfb.

- Picture 1 is the key picture: three layer frames (spatial 0, 1, 2; descriptor P = 0 on all,
  V on spatial 0), each sealed on its own (trailer counters one after another), marker on the
  last packet of spatial 2.
- Pictures 2 to 30: the node forwards spatial layer 2 alone, one layer frame a picture (P = 1),
  marker on its last packet; temporal layers 0, 2, 1, 2 in turn. Their counters rise by 3: the
  sender seals all three layers, one is forwarded.
- No gap, no repeat, no reordering.

Test: `recv::video::capture::tests::the_vp9_webcam_capture_is_whole_and_its_layer_frames_end_in_sealed_trailers`.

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
