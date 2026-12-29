# h264-webcam-simulcast.pylonrtp

A Chromium H264 simulcast webcam (two encodings; the consumer's `scalabilityMode` L2T3 counts
them, the node forwards one at a time on one SSRC), payload type 105 (the router's Constrained
Baseline entry), packetization mode 1. 233 packets, the first 2.1 s of the sink: 65 access
units, the node's choice of encoding throughout (no switch).

- Picture 1 is an IDR access unit with SPS and PPS in it; so is the one the watcher's key frame
  request brought 1 s later. The rest are non-IDR pictures (NAL type 1).
- Single NAL units, STAP-A and FU-A all occur; the marker is on each picture's last packet.

Test: `recv::video::capture::tests::the_h264_webcam_capture_depacketizes_into_access_units_each_ending_in_a_sealed_trailer`
(the real H264 depacketizer over every packet: one access unit per timestamp, each ending in a
trailer, two key pictures, the parameter sets' ids read from Chromium's real SPS and PPS).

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
