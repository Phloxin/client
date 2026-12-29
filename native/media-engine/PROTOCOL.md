# pylon-media-host control protocol, version 1

`pylon-media-host` is the sidecar around the `pylon-media` engine. A host program (the probe
or the Electron main process) starts it and drives one session with JSON lines: a share (a
screen or a test source, with its audio), or the voice of a call with the pictures and the
sound it watches (see "Voice" at the end, an addition). One process carries one session;
everything before "Voice" is the share's, except where it says otherwise.

```
pylon-media-host [--insecure-plain] [--test-hooks]
```

- `--insecure-plain`: allows `open` with `"e2ee": null` (media in the clear). Without it such an
  `open` is a fatal error.
- `--test-hooks`: allows the `synthetic` source, `test_drop_media`, `test_end_audio`, the `tone`
  audio and the synthetic picture source (see "The frame channel"). Without it they are refused.
  In a voice process it also puts made-up devices in place of the OS's (see "Test devices" under
  "Voice").
- Any other argument: a usage line on stderr and exit status 2.
- `PYLON_MEDIA_LOG`: the log filter for stderr, in `tracing` env-filter syntax (`info`,
  `debug`, `info,pylon_media=debug`). Default `info`. Key bytes are never logged.
- `PYLON_MEDIA_PRIORITY` (Windows): what the sidecar asks Windows for, without elevation:
  `off`, `cpu` (process class above normal, the media threads in MMCSS), `gpu-thread` (also
  GPU thread priority 7 on the capture's device) or `all` (also the GPU scheduling class
  high). Default `all`. Every refusal is logged and ignored (`priority` lines).
- `PYLON_MEDIA_WAIT` (Windows): how the send loop waits: `sleep`, `event` (the socket's read
  event and a high resolution timer) or `spin`. Default `event`.
- `PYLON_MEDIA_MIN_UPDATE_MS` (Windows): the screen capture's least update interval, in
  milliseconds (a decimal number, 0 or more), `frame` for one frame time of the capture's
  `max_fps` (none without it), or `off` to leave Windows' own (16.0 ms seen). Default one frame
  time, the same as `frame`. On a monitor above 60 Hz one frame time pushes a frame that comes a
  little early to the next refresh (a 240 Hz monitor: 41 to 55 frames sent a second of 60 asked;
  a game at 144 Hz: 48 to 58, 45 to 51 with `off`), and `1` gives them back (60.0 sent of 169.5
  captured; 52.0 to 55.6 in the game). It is not the default because on a 60 Hz laptop with an integrated GPU any
  interval under a frame time took about 9 frames a second from the shared content
  (53 to 54 a second down to 42 to 45 with 1 ms, 45.5 with 10 ms) while the viewer gained 3.
  Read once, logged (`capture least update interval`); anything else is logged and the default
  used.
- `PYLON_MEDIA_ENCODE_TIMING`: `1` makes the encoder log one `encode timing:` line a second with
  the median and the largest time of each stage of a frame (choosing the import, the
  conversion's calls, handing the frame to the encoder, waiting for its packet). A measurement
  aid; anything else leaves it off.
- `PYLON_MEDIA_ENCODER_OPTIONS`: `key=value` pairs separated by commas, set as libavcodec options
  on the encoder after its own, which they replace (`low_power=1` asks Quick Sync for its
  fixed-function encoder for every share, `low_power=0` for none; unset, a share that asked for
  motion gets it). On Linux with AMD's radeonsi driver on a chip with VCN, H264 (and H264High) is opened with
  `compression_level=3`, the driver's balance preset, and `compression_level=0` gives the speed
  preset back. Quick Sync is opened with `preset=fast` (target usage 5), `preset=medium` gives the
  driver's default back. The options go to whichever encoder opens, NVENC included. For
  measurement and support: an option the encoder does not know fails its opening (`encoder_failed`,
  and on Windows, where the encoder opens at `open`, a failed `open`). Read once, logged.

## Framing

- One JSON object per line, UTF-8, `\n` at the end. Empty lines are ignored.
- Every message is externally tagged with a snake_case name: `{"name": {fields}}`. The object
  has exactly one key.
- stdin carries requests from the host. stdout carries messages from the sidecar and nothing
  else. Logs go to stderr. Pictures never travel on stdin or stdout: a voice process hands them
  out on the frame channel (see "The frame channel" at the end).
- Every message from the sidecar carries `t_ms`: milliseconds since the sidecar started, a
  number with up to three decimals.
- Unknown fields in a request are ignored.
- Bitrates are bits per second.

## A normal session

```
host                                          sidecar
{"hello": {"protocol": 1}}               ->
                                         <-   {"hello": {..., "t_ms": 0.05}}
{"open": {...}}                          ->
                                         <-   {"opened": {"dtls_parameters", "rtp_parameters", ...}}
  host: ConnectTransport with dtls_parameters, CreateSource with rtp_parameters
{"start": {}}                            ->
                                         <-   {"ice_state": {"state": "checking", ...}}
                                         <-   {"ice_state": {"state": "completed", ...}}
                                         <-   {"connected": {...}}
                                         <-   {"stats": {...}}               once a second
                                         <-   {"key_frame_request": {...}}   when the node asks
{"key": {...}}                           ->   when the epoch changes
{"preview": {...}}                       ->   any time after opened, if wanted
                                         <-   {"preview": {...}}             a few a second
                                         <-   {"preview_frame": {...}}       or, "mode": "stream", every frame
{"close": {}}                            ->
                                         <-   {"closed": {"reason": "close", ...}}
  sidecar exits with status 0
```

ICE and DTLS start as soon as `open` is answered, so `ice_state` and `connected` may come
before or after `start`. Media flows once both `start` was received and the transport is
connected.

A screen share captures first, because a person may take long in the portal's dialog (Linux)
and the node's stream should not exist before there is something to send:

```
{"hello": {"protocol": 1}}               ->
                                         <-   {"hello": {..., "sources": [..., "screen"]}}
{"capture": {"screen": {"restore_token": null}}} ->
  the portal's dialog, for as long as the person takes
                                         <-   {"capture_ready": {"width", "height", ...}}
                                              or {"capture_cancelled": {}}
{"open": {... "source": {"screen": {...}}}} ->
  and on as above
```

A session changes its codec (an addition) on the same capture and the same transport, with a new
stream the node takes as a new source:

```
{"set_codec": {"codec": "H264"}}         ->   any time after opened
                                         <-   {"codec_set": {"codec", "rtp_parameters", ...}}
  host: CreateSource with rtp_parameters, replacing the source of the stream before
{"start": {}}                            ->
  media in the new codec, from a key frame
```

An encoder that does not open in the session's codec is not fatal (an addition): the sidecar says
`encoder_failed` and sends nothing, and the host changes the codec as above (or closes).

A share sends its audio on the same transport (an addition), when `open` asks for it:

```
{"open": {... "audio": {"mode": "app", "targets": [...]}}} ->
                                         <-   {"opened": {..., "audio_rtp_parameters": {...}}}
                                              or {"opened": {..., "audio_error": "..."}}, video only
  host: CreateSource with rtp_parameters, and with audio_rtp_parameters for the stream's audio
{"start": {}}                            ->   the capture starts with the video, once connected
                                         <-   {"audio_error": {...}}         if it cannot, or stops
```

Audio is never fatal to the share: whatever goes wrong with it, the video goes on.

## Host to sidecar

### `hello`

Must be the first message. Answered with `hello`. A `protocol` other than 1 is a fatal error.
Any other request before `hello` (except `close`) is an error that is not fatal and is
otherwise ignored. A second `hello` is an error that is not fatal.

| field | type | |
|---|---|---|
| `protocol` | integer | 1 |

```json
{"hello": {"protocol": 1}}
```

### `capture`

On Linux, starts a screen capture through the desktop portal's ScreenCast: the portal's dialog
offers monitors and windows, one source, with the cursor in the picture when the portal can draw
it there (else no cursor, the log says which). The choice is asked to be remembered, and a
`restore_token` from an earlier `capture_ready` is tried first, so the portal may answer
without a dialog. Allowed once, before `open`. No answer until the person has chosen:
`capture_ready`, or `capture_cancelled` when they said no, or a fatal `error` when the portal
or PipeWire is not there or failed (the host may then use another path). There is no timeout.
`target` is ignored.

On Windows, starts Windows Graphics Capture of the `target`: a window by its handle, or the
monitor that holds a point, or the primary monitor when `target` is left out. There is no
dialog (the host's own picker chose), so `capture_cancelled` never comes, and `restore_token`
is ignored. The cursor is drawn into the picture. Windows' yellow border around the captured
item is turned off where Windows allows it (the log says whether it did). The sidecar is
per-monitor DPI aware, so window and monitor sizes and the point are physical pixels. Answered
with `capture_ready` once the first frame came (or after 3 s without one). A target that does
not exist (a window that closed, a point on no monitor) is a fatal `error` that says so, as is
a capture that cannot start.

Only in a sidecar built with the `capture` feature on Linux or Windows. Without it, or on
another system, `capture` is a fatal error and `hello` does not list `screen`. A second
`capture`, or one after `open`, is an error that is not fatal.

| field | type | |
|---|---|---|
| `screen` | object | `restore_token`: string or `null` (may be left out), Linux only. `max_fps`: integer 1 to 240 or `null` (may be left out), the most frames a second asked of the compositor in the PipeWire negotiation (Linux) or set as the capture's least time between frames (Windows, where Windows has the setting), the share's rate. Outside 1 to 240 it is a fatal error. `target` (may be left out), Windows only: `{"window": <handle as a number>}` or `{"monitor": {"x": <px>, "y": <px>}}`, a point in physical pixels of the virtual screen |

```json
{"capture": {"screen": {"restore_token": null, "max_fps": 60}}}
{"capture": {"screen": {"max_fps": 60, "target": {"window": 1311922}}}}
{"capture": {"screen": {"max_fps": 60, "target": {"monitor": {"x": 0, "y": 0}}}}}
```

### `open`

Opens the one session of this process: binds the socket, starts ICE and DTLS toward the node's
transport. Answered with `opened`. The first five fields are required (`e2ee` may be `null` but
must be present); `audio` may be left out.

A second `open` is an error that is not fatal. An `open` that fails for any reason (fields that
do not parse, parameters the engine cannot use, a refused `null` or `synthetic`, a file that
cannot be read) is a fatal error. Audio that cannot be had is not: `opened` says why in
`audio_error` and the session is video only (see "audio" below).

| field | type | |
|---|---|---|
| `router_rtp_capabilities` | object | the router's RTP capabilities, as the node sends them (mediasoup's camelCase) |
| `transport` | object | the send transport's parameters, untouched: `id`, `ice_parameters`, `ice_candidates`, `dtls_parameters` (camelCase inside) |
| `e2ee` | object or `null` | frame encryption, see below. `null` is refused without `--insecure-plain` |
| `source` | object | where frames come from, see below |
| `video` | object | `start_bitrate`, `max_bitrate`, integers 1 to 1000000000, and `codec` (optional): `"H264"` (the default, Constrained Baseline), `"H264High"` (an addition, H264 High) or `"AV1"`, anything else is a fatal error. See "H264High" and "AV1" below. `degrade` (optional, an addition): `"rate"` (the default) or `"size"`, what gives way first on a tight link, see below; anything else is a fatal error |
| `audio` | object or `null` | optional, an addition: the stream's audio on the same transport, see "audio" below. Absent or `null`: video only, and `opened` is as before |

`e2ee`, fixed for the life of the session except for what `key` replaces:

| field | type | |
|---|---|---|
| `format` | integer | frame format, 1 |
| `epoch` | integer 0 to 255 | |
| `key` | string | base64 (standard alphabet, padded) of exactly 16 bytes |
| `kid` | integer 0 to 255 | the sender process id in the frame trailer |
| `counter` | integer 0 to 2^32 - 1 | where the frame counter starts |
| `source` | object | the source binding of the AAD: `tag` (1 mic, 2 webcam, 3 stream, 4 stream audio) and `stream_key` (string for tags 3 and 4, absent or `null` otherwise) |

`source`, one of:

| | |
|---|---|
| `{"file": {"path": "<Annex-B H264 file>", "fps": 30}}` | the file's access units, one per frame interval by the wall clock, looping. With `"codec": "H264High"` it is Annex-B too, sent as it is. With `"codec": "AV1"` the file is IVF of AV1 and its temporal units are sent the same way (a key frame is one with a sequence header) |
| `{"synthetic": {"fps": 30}}` | made-up H264 that follows the target bitrate. Only with `--test-hooks`, only with `"e2ee": null`, and only H264 or H264High, the same made-up stream (fatal with `"codec": "AV1"`) |
| `{"pattern": {"width": 1920, "height": 1080, "fps": 60, "kind": "screen", "still": false}}` | a test pattern drawn by the sidecar, handed to the hardware encoder as a DMA-BUF (Linux) or a D3D11 texture (Windows) and sent at its own size and rate, with a frame counter and a UTC clock. `kind` (optional, default `"screen"`): `"screen"` is still colour bars with a small moving box and every 10 s a cut to or from a page of text that scrolls slowly, `"stress"` a field of fine detail and noise moving every frame with a full change every 10 s. `still` (optional, default `false`): the first frame repeated unchanged. Only in a sidecar built with the `encode` feature, refused (fatal) otherwise. Needs no flag, works with or without `e2ee` |

| `{"screen": {"fps": 60, "max_width": 1920, "max_height": 1080}}` | the captured screen, after `capture_ready`, handed to the hardware encoder as the compositor's DMA-BUFs (or uploaded from memory when those cannot be used) on Linux, as the capture's own D3D11 textures on Windows. The capture's own size is sent, scaled down to fit `max_width` by `max_height` and never up. Frames come when the screen changes, at most `fps` a second go to the encoder (the newest wins), and when nothing changes nothing is sent. A key frame asked for while nothing changes is made from the last frame. A changed size (a resized window) is reported as `capture_changed`. The encoder takes it up only once it has stayed the same for 300 ms, and not sooner than 1 s after the encoder was last opened: then it opens again at the new size with a key frame. Until then frames are scaled to the size the encoder runs at, and if nothing newer comes the last frame is encoded again at the new size once it is taken up. A frame held back by the frame rate divisor or a deep send queue is sent once they allow, when nothing newer came. Only in a sidecar built with the `capture` feature. Before `capture_ready` it is a fatal error |

`fps` is 1 to 240. A pattern's `width` and `height` are even, 16 to 4096. A screen's
`max_width` and `max_height` are 16 to 4096. Whatever the source's size, the encoded size stays
within the sizes the GPU's driver encodes (on Linux what the driver says, on radeonsi 128 to
4096 a side; on Windows 160x120 to 4096x2304): a smaller picture is scaled up to the least
size. If the encoder cannot be opened again at a new size, it goes on at the size it runs at
and tries again with the next settled size.

Which sources exist where: `file` everywhere; `pattern` on Linux and Windows in a sidecar built
with the `encode` feature; `screen` (and `capture`) on Linux and Windows in one built with the
`capture` feature; `synthetic` under `--test-hooks`.

What gives way on a tight link (`video.degrade`, an addition): when the target bitrate falls
below what the encoder can do, the `pattern` and `screen` sources give way evenly on frame rate
(`"rate"`, the default and the behaviour before: one frame in N, see `frame_rate_divisor` in
`stats`) or first on the picture's size (`"size"`). With `"size"` the encoded picture is capped
at the share's own maximum, then 1280x720, then 960x540, fitted under the cap keeping its shape;
a cap that would not make the picture smaller is skipped. A size needs `width * height * fps`
times 0.030 bits per second in H264, 0.020 in AV1. One step down when the target has been under
what the current size needs for 2 s, or when the encoder cannot get down to the target (its
output over 1.15 times the target for 1 s at the lowest bitrate it is asked for). Stepping up
moves directly to the highest size above the current one whose threshold (1.25 times what that
size needs, or the share's maximum bitrate — `max_bitrate`, or the last `set_max_bitrate` — if
that is less) the target has met for 5 s at the full frame rate. A size that needs more than the
maximum is never stepped up to, and at most one step is taken every 5 s. On a still screen (no
frame encoded for 3 s), the frame rate divisor relaxes directly to 1 and the ladder continues to
step up once room holds for 5 s, without stepping down on idle dips. A new size is taken up as a resized window's is (300 ms, then
the encoder opens again with a key frame), and the encoder's output is measured afresh from it.
The frame rate gives way only at the smallest size there is for the content. The `file` and
`synthetic` sources ignore it. Anything other than `"rate"` or `"size"` is a fatal error.

A `"size"` share is one that asked for motion over detail, and an encoder with a faster way to
encode takes it for such a share: on Windows Quick Sync is asked for its fixed-function encoder
(`low_power`), which beside a GPU load takes about a third less time a frame and leaves the load
a fifth more frames, and buys less picture for a bit (at the quantizer's ceiling a sixth more bits
at 0.4 to 0.9 dB less). If that encoder does not open, the share is encoded as a `"rate"` share
is. NVENC and VA-API have no such choice.

While the picture is below full size with `"size"`, the engine asks its transport to sustain
the rate the next step up needs (the step up's threshold above, so at most the maximum, and the
audio's reserve on top while the audio is on, as told below):
when the media sends less, padding on the RTX stream fills the gap, capped by the bandwidth
estimate and never during overuse, so the estimate can grow to where the step up is taken. At
full size, with no step up the maximum allows, and with `"rate"` nothing is sustained beyond the
transport's own floor of 50 kbps. Nor is anything while no frame has been encoded for 1 s (a
still picture): the rate returns with the next frame encoded. A changed rate is handed to the
transport when the size changed or the rate moved by more than 5 %.

The engine picks the session's codec (H264 unless `video.codec` says H264High or AV1) and its RTX
payload type and the mid, abs-send-time and transport-wide-cc header extension ids from
`router_rtp_capabilities`, and uses the transport's first UDP candidate (TCP candidates are
ignored) and its sha-256 fingerprint. A router without the codec or its RTX is a fatal error. The
router's other entries for H264, H264High and AV1 are made known to the transport too, for a
`set_codec` later; the session's own comes first (the transport's padding and probes before media
flows use it).

The router may list `video/H264` more than once, one entry for each profile. H264 takes the first
`video/H264` entry whose `profile-level-id` is not High, H264High the first whose
`profile-level-id` is High (profile_idc `64`, and not Constrained High: the constraint flags `0c`
of the second byte not both set), whatever their order; each takes the RTX entry whose `apt` is
its own payload type, and the RTP parameters carry that entry's parameters (`profile-level-id`
`640034` from the node). A router without a High entry makes an H264High `open` a fatal error
("router has no H264High").

H264High (`"codec": "H264High"`, an addition): packetized, encrypted (the E2EE format's H264
codec), sized and stepped down exactly as H264; only the stream differs: the `pattern` and
`screen` sources encode it in the High profile (`profile_idc` 100, CABAC) with
`h264_vaapi` on Linux and `h264_qsv` or `h264_nvenc` on Windows, with the same settings as H264
otherwise (no B frames, one slice, key frames only when asked, BT.709 in the VUI). `file` sends
the Annex-B file as it is. `hello.codecs` lists it where it can be encoded, see `hello`.

AV1 (`"codec": "AV1"`, AV1 step 2): the router's `video/AV1` entry with its `profile`,
`level-idx` and `tier`, and the Dependency Descriptor header extension
(`https://aomediacodec.github.io/av1-rtp-spec/#dependency-descriptor-rtp-header-extension`) at the
id the router gives, which the router must have (mediasoup finds AV1 key frames only through
it). Packets follow the AV1 RTP payload format: OBU elements without their size fields,
temporal delimiters and tile lists left out, at most 1100 bytes of payload, N on the first
packet of a key frame. Every packet carries the descriptor's mandatory fields (3 bytes), the
first packet of a key frame also its template structure (9 bytes): one decode target, one
chain, a key frame template and one that depends on the frame before, the frame number counting
frames sent. The `pattern` and `screen` sources encode with `av1_vaapi` (level 5.1) on Linux,
`file` reads IVF. On Windows an AV1 `open` is a fatal error. Frames are encrypted with the E2EE
format's AV1 codec.

`audio` (an addition), the stream's audio:

| field | type | |
|---|---|---|
| `mode` | string | `"app"`: one application's audio. On Windows the process of the first target (a desktopCapturer window id `"window:<handle>:<n>"`, or a pid as a string) and the processes it started, through WASAPI process loopback; on Linux the playback streams of every pid in `targets`, through PipeWire. `"system"`: everything played. `"system-exclude-self"`: everything but the process tree rooted at `exclude_pid`, or without one the tree of the sidecar's parent (the Electron main process that started it). `"tone"`: the test tone, see below, only under `--test-hooks` |
| `targets` | array of strings | for `"app"`, at least one; ignored by the other modes |
| `exclude_pid` | integer or `null` | for `"system-exclude-self"` (optional there); ignored by the other modes |
| `bitrate` | integer or `null` | the Opus bitrate, 16000 to 510000, 128000 when absent or `null`. It is the `maxaveragebitrate` signalled |
| `ptime_ms` | integer or `null` | the packet length in milliseconds, 10 or 20, 20 when absent or `null` |
| `delay_ms` | integer or `null` | for `"tone"` only (any other mode with a number here is refused): each packet is pushed this many milliseconds after its capture time, 0 to 100, 0 when absent or `null`. See the tone below |

The audio is 48 kHz stereo Opus (libopus 1.5.2 in the sidecar, application "audio", in-band FEC
for the loss the node reports on the audio, held to 1 to 15 %, 5 % before its first report; DTX
off, so a packet every `ptime_ms`). It goes on mid `"a0"` with the router's Opus payload type,
unpaced ahead of the video, with `transport-cc` but no NACK and no RTX (nothing on the node could
answer one). With `e2ee` it is sealed with the same key and the same counter as the video,
bound as stream audio (tag 4) with the video binding's `stream_key`. Its RTP parameters carry
the session's CNAME, the one the video's carry, so the node estimates one capture clock for both.

Nothing is captured before `start`: the capture starts with the video's first `start`, once the
transport is connected. Each packet's capture time is the OS's for its first sample (on Windows
the audio engine's performance counter stamp, on Linux PipeWire's graph time less the device's
delay; the arrival when there is none), the clock the video's capture times come from. The
RTP timestamps step by each packet's samples; the sender reports follow the capture times. When
the target renders nothing (Windows process loopback then delivers nothing), silence is sent,
50 packets a second at 20 ms. A gap of up to 500 ms in what the OS delivers is filled with
silence, a longer jump starts the audio's timeline anew (the packet after it is marked). A packet
finished more than 120 ms after its capture (the sidecar fell behind) is not sent. While the
audio is on, the video's target is 0.9 of the estimate less the audio's reserve: its bitrate and
83 bytes of packet overhead a packet (RTP, SRTP and frame encryption, UDP and IPv4), 33.2 kbps at
20 ms and 66.4 kbps at 10 ms. The estimator may grow to the video's maximum plus that, so the audio
does not lower the video's ceiling, and a rate sustained toward a step up (below) has the reserve
added, so the step up needs no more over what is sent than without the audio.

What `open` can tell at once is `opened.audio_error`, and the session is video only: `audio` that
does not parse, a mode that is none of the four, `"app"` without targets, `"tone"` without
`--test-hooks` or in a sidecar without the `audio` feature, the other modes in one without the
`capture` feature or on a system other than Linux and Windows, a `bitrate`, `ptime_ms` or
`delay_ms` out of range, a `delay_ms` with a mode other than `"tone"`, a router without 48 kHz
stereo Opus, one with other header extension ids for audio than for video, or one
that gives another audio header extension the id of video's mid, abs-send-time or
transport-wide-cc, an `e2ee.source` that is not a stream (tag 3). What only the OS can tell
comes later as the `audio_error` message, the video going on: a capture that cannot start (PipeWire not there,
a Linux target that is not a pid, a Windows window that closed, a WASAPI activation refused or
not answered within 3 s), and a capture or an encoder that fails or ends later. After it the
audio's media is gone from the transport and `stats` have no `audio`.

The `tone` (under `--test-hooks`, in a sidecar built with the `audio` or `capture` feature): a
1 kHz sine at half scale for the first 50 ms of each whole second after an epoch the sidecar takes
at `open`, zeros between, encoded in real time; each packet's capture time is when it is due, on
the epoch's grid of packets. With `delay_ms` each packet is encoded and pushed that long after its
capture time instead of at once, as a real capture's packets come late by what the OS and the
framing hold them (its capture times stay; `stats.audio.capture_delay_ms_median` shows the delay).
`opened` then carries the epoch as the system clock read it, `tone_epoch_unix_ms`, so a test can
put the pulses and the flashes on a clock of its own.
With the `pattern` source the picture flashes on the same epoch: a square at the bottom right,
black on every frame and white on the frames captured in the first 50 ms of each whole second
after the epoch (a frame's capture time is the one its RTP timestamp is made from). While it
flashes, the pattern's frames are captured on the epoch's grid, `epoch + n / fps` for whole `n`
(the first frame is the one due at or after the source starts), so the first white frame of each
second is captured on the whole second, as the pulse starts. For a
`width` by `height` pattern the square's side is `height / 8` rounded down to even, at least 16
(`side = max(floor(height / 16) * 2, 16)`), and it lies `pad = 2 * max(floor(height / 120), 2)`
from the right and the bottom edges: its top left corner is `x = width - pad - side`,
`y = height - pad - side` (0 where that would be less). 1920x1080: side 134 at 1768,928;
1280x720: side 90 at 1178,618. A `still` pattern redraws the square whenever it changes. The
pattern draws no square unless the tone was asked for and the sidecar accepted the request, and
the tone with another source flashes nothing. The square and the epoch follow that accepted
request, not the engine's answer: when the engine then refuses the audio, `opened` carries
`audio_error` and the epoch, and the pattern flashes with no tone.
Without the flash the pattern's frames are on a grid of their own, from when the source starts.

```json
{"open": {
  "router_rtp_capabilities": {"codecs": [...], "headerExtensions": [...]},
  "transport": {"id": "5ab0b66c", "ice_parameters": {...}, "ice_candidates": [...], "dtls_parameters": {...}},
  "e2ee": {"format": 1, "epoch": 0, "key": "AAECAwQFBgcICQoLDA0ODw==", "kid": 1, "counter": 12345,
           "source": {"tag": 3, "stream_key": "probe-stream"}},
  "source": {"file": {"path": "/tmp/testsrc2-720p30.h264", "fps": 30}},
  "video": {"start_bitrate": 1500000, "max_bitrate": 8000000}}}
```

With audio, the same and one of:

```json
"audio": {"mode": "app", "targets": ["window:1311922:0"]}
"audio": {"mode": "system-exclude-self", "exclude_pid": 4210, "bitrate": 128000, "ptime_ms": 20}
"audio": {"mode": "tone"}
"audio": {"mode": "tone", "ptime_ms": 10, "delay_ms": 19}
```

### `start`

Hands the source to the engine, and the audio's when `opened` gave `audio_rtp_parameters`. Media
flows once the transport is connected. After a
`codec_set` (an addition), once more: the host has made the new stream's source, and the stream's
media flows, from its first frame in the new codec, a key frame. A `codec_set` before the first
`start` is the stream that `start` begins with. Before `opened`, or a second time without a
`codec_set` between, it is an error that is not fatal. No answer.

```json
{"start": {}}
```

### `key`

Replaces the frame key: format, epoch and key. The kid and the counter carry on. An error that
is not fatal before `opened`, for a session opened with `"e2ee": null`, for an unknown format
or for a key that is not 16 bytes of base64. No answer.

| field | type | |
|---|---|---|
| `format` | integer | 1 |
| `epoch` | integer 0 to 255 | |
| `key` | string | base64 of 16 bytes |

```json
{"key": {"format": 1, "epoch": 1, "key": "AAECAwQFBgcICQoLDA0ODw=="}}
```

### `set_max_bitrate`

Caps the target bitrate and what the bandwidth estimator probes for. An error that is not fatal
before `opened` or outside 1 to 1000000000. No answer.

```json
{"set_max_bitrate": {"bps": 4000000}}
```

### `set_codec`

An addition. Changes the session's video codec, keeping the capture, the transport (ICE, DTLS,
the bandwidth estimate) and the session. Allowed at any time after `opened` and before `close`,
again too. Answered with `codec_set`.

| field | type | |
|---|---|---|
| `codec` | string | required: `"H264"`, `"H264High"` or `"AV1"`, as `open`'s `video.codec`, taking the router entry `open` would take for it |

What it does, in this order:

- It is refused, an error that is not fatal whose message starts with `set_codec`, with
  nothing changed (the stream being sent goes on): before `opened` (`set_codec before opened`), a
  codec that does not parse or is missing, a codec the source cannot make (the `file` and
  `synthetic` sources send their H264 as it is, in either profile, and never change between H264
  and AV1, the file being Annex-B or IVF; the `pattern` and `screen` sources only to a codec
  `hello.codecs` lists here), a router without an entry for it or its RTX ("router has no ...").
- Otherwise the stream being sent ends: nothing more of it is sent (no resends either), and the
  frames the source makes from now on are dropped, never queued.
- The next stream is declared on the same transport: the router's entry for the codec and its
  RTX, new SSRCs (the node sees a new source), and a mid of its own, one more than the stream
  before (`"0"` is `open`'s stream, then `"1"`, `"2"`, ...), because the node's old source keeps its
  mid until the new one replaces it. The same codec again is a new stream too.
- `codec_set` answers with its RTP parameters.
- Nothing is sent of it until the next `start` (the host has made the stream's source on the
  node): then the source changes to the codec. The pattern's and the screen's encoder opens in it
  at the size frames are encoded at now and the bitrate asked for then; its first frame is a key
  frame, made at once from the newest frame (on a screen that does not move too). The file source
  starts its new stream at its first key frame, the synthetic one with a key frame. `stats` and
  `encoder_failed` name the new codec from `codec_set` on, `preview_frame` from the new stream's
  first frame, a key frame (the stream preview waits for it).

Whether the encoder opens in the codec is known only at its first frame: when it does not,
`encoder_failed` names the codec, and the session waits for another `set_codec` or `close`.

```json
{"set_codec": {"codec": "H264"}}
```

### `preview`

Asks for the sharer's preview: a small JPEG of what is being shared, a few times a second, as
`preview` messages. Allowed at any time after `opened`, and again to change it; each request
replaces the one before. No preview is made unless asked. No answer: the pictures follow.

| field | type | |
|---|---|---|
| `fps` | integer 0 to 10 | the most pictures a second. `0` stops the preview |
| `max_width` | integer 16 to 1280 | each picture fits into `max_width` by `max_height` with the frame's shape kept, never larger than the frame, even sides |
| `max_height` | integer 16 to 720 | |

Each picture is taken from the frame the encoder has just converted (the size being encoded), on
a thread of its own: it is scaled down (on the GPU on Linux, on the CPU after the read back on
Windows), read back and compressed as JPEG. Nothing the
share does waits for it; a frame the preview is not ready for is simply not previewed. The first
picture after a request is made from the last frame (so a share of something that does not move
shows its picture), after that pictures follow new frames only, at most `fps` a second: a screen
that does not change sends no more pictures.

The pictures are the sharer's screen. They are sent only to the host on stdout, never logged and
never sent to the network.

An error that is not fatal, the share going on: before `opened`; a field outside its range (the
request is ignored, the one before stays); a source without a picture (`file`, `synthetic`: "the
file source has no picture to preview"). If making a picture fails, the preview stops with an error
that is not fatal (its message starts with `preview:`) and the share goes on; a new request starts
it again.

```json
{"preview": {"fps": 5, "max_width": 480, "max_height": 270}}
{"preview": {"fps": 0, "max_width": 480, "max_height": 270}}
```

**The stream preview**: with `"mode": "stream"` the preview is the share itself,
the frames the encoder made, as `preview_frame` messages instead of JPEG pictures.

| field | type | |
|---|---|---|
| `mode` | `"jpeg"` or `"stream"`, optional | `"jpeg"` when left out: the pictures above, unchanged. `"stream"`: `fps` 0 stops it and any other `fps` turns it on; `max_width` and `max_height` must be there and are otherwise ignored |

Every frame handed to the transport from the next key frame on is also handed to the host, in the
clear: the plaintext of the frame that is encrypted and sent, after its encryption succeeded and
before it is packetized (a frame encryption drops is not previewed). Turning the stream preview on,
again too, asks the encoder for a key frame (at most one every 500 ms, as for the node's requests),
and nothing is handed over before a key frame. Nothing the share does waits for the host: while 8
frames handed over have not been written to stdout yet, a frame is dropped for the preview only,
the frames after it wait for the next key frame, and one is asked for, at most once every 5 s
while the host does not take them. So each start of the stream preview, and each drop, costs
viewers a key frame, and a host that stops reading costs them one every 5 s. A frame handed over
before the stream preview was last turned on is not written.

One preview at a time: a request in one mode stops the other, and `fps` 0 in either mode stops
both. The refusals are those of the JPEG preview (before `opened`, a source without a picture). An
unknown `mode` is a field that does not parse.

```json
{"preview": {"fps": 10, "max_width": 1280, "max_height": 720, "mode": "stream"}}
{"preview": {"fps": 0, "max_width": 1280, "max_height": 720, "mode": "stream"}}
```

### `test_drop_media`

Test hook: throws the next `count` media packets away between the transport and the socket, to
exercise NACK and RTX. Refused (an error that is not fatal) without `--test-hooks`, and before
`opened`. No answer.

```json
{"test_drop_media": {"count": 40}}
```

### `test_end_audio`

Test hook (an addition): ends the running audio as a failed source would, whatever its mode (the
tone or a capture): the `audio_error` message with `"message": "test: audio ended"`, the audio's
media gone from the transport, the video going on. The audio is running from the `start` that
started it until it ends. Refused (an error that is not fatal) without `--test-hooks`, before
`opened`, and with no audio running (`test_end_audio: no audio is running`: opened without audio,
not started yet, or ended already, by this too). No answer but the `audio_error` that follows.

```json
{"test_end_audio": {}}
```

### `close`

Stops the engine. The sidecar answers `closed` with reason `close` and exits with status 0.
Accepted at any time.

```json
{"close": {}}
```

## Sidecar to host

### `hello`

| field | |
|---|---|
| `protocol` | 1 |
| `engine` | the `pylon-media-host` crate version |
| `codecs` | `["H264"]`; `"H264High"` directly after it when this sidecar can encode H264 High here: built with `encode` on Linux, FFmpeg with `h264_vaapi`, and a driver with an H264 High encode config (asked once per process, no encoder opened), or built with `encode` on Windows (Quick Sync and NVENC both encode it); and `"AV1"` after those when this sidecar can encode AV1 here: built with `encode` on Linux, FFmpeg with `av1_vaapi`, and a driver with an AV1 Profile 0 encode config (asked once per process, no encoder opened) |
| `sources` | the sources `open` accepts: `["file"]`, `"pattern"` in a sidecar built with the `encode` feature, `"screen"` (and with it `capture`) in one built with the `capture` feature, both on Linux and Windows only, `"synthetic"` under `--test-hooks` |
| `audio_backends` | the OS audio capture `open.audio` can use (an addition): `["pipewire"]` on Linux and `["wasapi-process-loopback"]` on Windows in a sidecar built with the `capture` feature, `[]` otherwise. By the build, nothing is probed: a capture may still fail when it starts (`audio_error`). The `tone` is not listed |
| `voice` | an addition, only in a sidecar that carries voice: what its voice session takes, see "Finding voice" under "Voice". Absent otherwise |
| `video` | an addition, only in a sidecar that carries voice and decodes pictures: what its voice session decodes and whether it can hand out surfaces, see "Finding video" under "Voice". Absent otherwise |

```json
{"hello": {"protocol": 1, "engine": "0.1.0", "codecs": ["H264"], "sources": ["file"], "audio_backends": [], "t_ms": 0.05}}
{"hello": {"protocol": 1, "engine": "0.1.0", "codecs": ["H264", "H264High"], "sources": ["file", "pattern", "screen"],
  "audio_backends": ["pipewire"], "t_ms": 0.06}}
```

### `capture_ready`

The person chose (Linux) and frames flow. What was agreed with the compositor:

| field | |
|---|---|
| `width`, `height` | the capture's size (on Windows the captured window's or monitor's size) |
| `format` | DRM fourcc of the frames, e.g. `"AR24"` (BGRA), `"XR24"` (BGRx). `null` on Windows, where frames are BGRA D3D11 textures |
| `modifier` | the DMA-BUF modifier as a string, `"0x"` and 16 hex digits (a JSON number would lose digits in JavaScript), `null` on the memory path and on Windows |
| `dmabuf` | `true`: frames reach the encoder as the compositor's DMA-BUFs, checked by importing the first. `false`: they are copied out of memory buffers and uploaded, because no DMA-BUF format was agreed or the compositor's DMA-BUFs did not import. Always `false` on Windows, where they reach the encoder as the capture's own textures, with no copy |
| `restore_token` | for the next `capture`, or `null` when the portal gave none. Always `null` on Windows |

```json
{"capture_ready": {"width": 2560, "height": 1440, "format": "AR24", "modifier": "0x0200000028a6bf04",
  "dmabuf": true, "restore_token": null, "t_ms": 2797.6}}
{"capture_ready": {"width": 1920, "height": 1080, "format": null, "modifier": null,
  "dmabuf": false, "restore_token": null, "t_ms": 137.9}}
```

### `capture_cancelled`

The person said no in the portal's dialog: the share is off. The sidecar waits for `close`. Never
on Windows, where nobody is asked.

```json
{"capture_cancelled": {"t_ms": 4120.2}}
```

### `capture_changed`

The captured source changed its size (a resized window; on Windows the size of the window's content, to which the capture follows). The encoder opens again at the new
size (fitted to the maximum) with a key frame once the size has stayed the same for 300 ms and
at least 1 s has passed since it was last opened. Until then frames are scaled to the size it runs
at.

```json
{"capture_changed": {"width": 1280, "height": 900, "t_ms": 31200.4}}
```

### `opened`

The parameters are for the host to forward to the node untouched. With `audio` asked for, exactly
one of `audio_rtp_parameters` and `audio_error` is there; without it neither, and `opened` is as
it was before audio.

| field | |
|---|---|
| `dtls_parameters` | for `ConnectTransport`: `{"role": "client", "fingerprints": [{"algorithm": "sha-256", "value": "AB:..."}]}` |
| `rtp_parameters` | for `CreateSource`: mid `"0"`, the session's codec (H264, H264High as `video/H264` with the High entry's parameters, or AV1) and RTX with the router's payload types, the three header extensions (four with AV1: the Dependency Descriptor), one encoding with a random SSRC and RTX SSRC, and the session's random CNAME (20 letters and digits) |
| `audio_rtp_parameters` | an addition, when the audio asked for can be sent: for `CreateSource` of the stream's audio (`StreamAudio`): mid `"a0"`, the router's Opus with `stereo`, `sprop-stereo`, `useinbandfec` 1, `usedtx` 0, `maxaveragebitrate` (the bitrate), `maxplaybackrate` 48000 and `ptime`, `transport-cc` feedback, the audio's mid, abs-send-time and transport-wide-cc extensions where the router lists them for audio, one encoding with a random SSRC, and the session's CNAME |
| `audio_error` | an addition, when the audio asked for cannot be had (see "audio" under `open`): why, as a string. The session is video only |
| `tone_epoch_unix_ms` | an addition, only under `--test-hooks` with the `tone` (whether or not the router took the audio, since the pattern flashes on it too): the epoch the tone and the flash keep to, in milliseconds since 1970 on the system clock, read beside the epoch (a number with a fraction). Absent otherwise |

```json
{"opened": {
  "dtls_parameters": {"role": "client", "fingerprints": [{"algorithm": "sha-256", "value": "3F:...:9A"}]},
  "rtp_parameters": {"mid": "0", "codecs": [...], "headerExtensions": [...],
                     "encodings": [{"ssrc": 4074920211, "rtx": {"ssrc": 1292475779}}],
                     "rtcp": {"cname": "Qx3...", "reducedSize": true}},
  "t_ms": 30.75}}
{"opened": {"dtls_parameters": {...}, "rtp_parameters": {...},
  "audio_rtp_parameters": {"mid": "a0", "codecs": [{"mimeType": "audio/opus", "payloadType": 111, ...}],
                           "headerExtensions": [...], "encodings": [{"ssrc": 2941830211}],
                           "rtcp": {"cname": "Qx3...", "reducedSize": true}},
  "t_ms": 31.2}}
{"opened": {"dtls_parameters": {...}, "rtp_parameters": {...},
  "audio_error": "audio: the tone is refused without --test-hooks", "t_ms": 30.9}}
```

### `audio_error`

An addition. The audio stopped, or could not start once `start` came: a capture that cannot
start or that failed, an encoder that failed (see "audio" under `open`). Not fatal: the audio's
media is gone from the transport, the video goes on, `stats` have no `audio` from then. The host
closes the stream's audio at the node. It comes at most once.

| field | |
|---|---|
| `message` | what went wrong, from the capture (`audio capture: ...`) or the encoder |

```json
{"audio_error": {"message": "audio capture: pipewire connect: Creation failed", "t_ms": 48210.4}}
```

### `codec_set`

An addition. The answer to `set_codec`: the new stream, for the host to forward to the node
untouched, replacing the source of the stream before.

| field | |
|---|---|
| `codec` | the codec, as `set_codec` named it |
| `rtp_parameters` | for `CreateSource`, exactly of the shape `opened` carries: the stream's mid (`"1"` after the first change, one more after each), the codec's router entry and its RTX, the header extensions, one encoding with new random SSRCs, the session's CNAME as before. The audio goes on as it was |

```json
{"codec_set": {"codec": "H264",
  "rtp_parameters": {"mid": "1", "codecs": [...], "headerExtensions": [...],
                     "encodings": [{"ssrc": 2214011879, "rtx": {"ssrc": 3790232144}}],
                     "rtcp": {"cname": "Qx3...", "reducedSize": true}},
  "t_ms": 9120.4}}
```

### `encoder_failed`

An addition. The encoder did not open in the stream's codec: an error from its first frame
(opening it, or the frame's import, conversion or encoding before anything was encoded in that
codec), for the session's first codec or one `set_codec` changed to. Not fatal: the capture and
the transport go on, nothing is sent, the newest frame is kept, and the session waits for
`set_codec` (whose stream starts from that frame) or `close`. An encoder that fails after it has
encoded a frame in its codec is a fatal `error` as before. On Windows the encoder of the first codec
opens at `open`, whose failure is a failed `open` as before.

| field | |
|---|---|
| `codec` | the codec that did not open, as `hello.codecs` names it |
| `message` | the encoder's error |

```json
{"encoder_failed": {"codec": "H264High", "message": "open h264_vaapi: Invalid argument", "t_ms": 2410.7}}
```

### `ice_state`

`state`: `new`, `checking`, `connected`, `completed` or `disconnected`. In a voice process it
also names its transport (see "`ice_state` and `connected` in a voice process").

```json
{"ice_state": {"state": "checking", "t_ms": 30.8}}
```

### `connected`

ICE and DTLS are done, SRTP is ready. In a voice process it also names its transport.

```json
{"connected": {"t_ms": 31.9}}
```

### `key_frame_request`

The node asked for a key frame. `kind`: `pli` or `fir`. A source that can make key frames makes
one (the pattern source: the next encoded frame, at most one every 500 ms), the file source
ignores it.

```json
{"key_frame_request": {"kind": "pli", "t_ms": 8037.4}}
```

### `stats`

Once a second after `connected`. Counters are totals since `open`, across codec changes. A
voice process sends other fields under the same name (see "`stats` in a voice process").

| field | |
|---|---|
| `codec` | the codec of the stream being sent (the last `codec_set`'s, else `open`'s), as `hello.codecs` names it (an addition) |
| `ms_since_open` | |
| `frames_sent` | frames handed to the transport |
| `key_frames_sent` | of those, key frames |
| `frames_dropped_source` | frames the source could not hand over because the engine was behind |
| `frames_dropped_encryption` | frames dropped because encryption failed (never sent in the clear) |
| `media_packets_sent`, `media_bytes_sent` | media packets and their bytes (SRTP) on the socket |
| `rtx_packets_sent` | packets on the RTX stream: retransmissions and probe padding |
| `rtx_bytes_sent` | the bytes of those (SRTP) on the socket, a total (an addition). str0m does not count its padding apart from retransmissions, so this is the padding and the retransmissions together |
| `sustain_bitrate_bps` | the rate the estimator is asked to sustain with media and padding now (an addition): 0, except with `"degrade": "size"` below full size, see "What gives way" |
| `queued_packets` | packets waiting in str0m's send queue (media, resends, padding) at that moment |
| `queued_packets_max` | the highest `queued_packets` since the last `stats` (the queue is read on every turn of the transport loop) |
| `queued_bytes`, `queued_bytes_max` | the same queue in bytes, now and the highest since the last `stats` |
| `queued_ms_max` | the highest queue since the last `stats` in milliseconds of the target bitrate at that moment |
| `bandwidth_estimate_bps` | the estimate from transport-wide feedback, `null` before the first |
| `target_bitrate_bps` | what the source is asked for: 0.9 of the estimate, at most the max bitrate |
| `frames_skipped_backlog` | frames the encoder did not encode because more than 200 ms of the target bitrate was waiting in the send queue |
| `frames_skipped_rate` | frames not encoded because the frame rate gave way: when the encoder cannot get down to the target, one frame in N is encoded, evenly |
| `frame_rate_divisor` | that N now (1, 2, 3, 4, 6 or 10), `null` for sources without an encoder |
| `encoded_width`, `encoded_height` | the size the encoder runs at now (an addition), `null` for sources without an encoder and before it opened |
| `size_steps_down`, `size_steps_up` | steps of the picture's size down and up with `"degrade": "size"`, totals (an addition); 0 with `"rate"` |
| `encoder_bitrate_bps` | the bitrate the encoder is configured for now: the target scaled down by the encoder's overshoot over the last second, 0.7 to 1.0 of it. `null` for sources without an encoder |
| `encoder_output_bps` | what the encoder produced over the last second. `null` before a second has passed and for sources without an encoder |
| `encode_ms_median`, `encode_ms_max` | encode time per frame since the last `stats` (DMA-BUF import or the D3D11 video processor, colour conversion and encode), `null` without frames |
| `key_frames_forced` | key frames the encoder made because one was asked for (not the first) |
| `key_frames_repeated` | of those, key frames made from the last frame because nothing new had come for two frame intervals |
| `capture_frames_delivered` | frames the compositor (Windows Graphics Capture on Windows) delivered, `null` for sources other than `screen` |
| `capture_frames_taken` | of those, frames handed to the encoder (at most `fps` a second) |
| `capture_frames_dropped_rate` | frames a newer one replaced before the encoder took them |
| `capture_buffer_path` | `"dmabuf"` or `"memory"` on Linux, the path frames take now; `"d3d11"` on Windows |
| `capture_delay_ms_median`, `capture_delay_ms_max` | from a frame's capture time to the encoder taking it (with the upload on the memory path), since the last `stats`, `null` without frames. On Linux the capture time is when the compositor composed the frame (its buffer's `pts`), or its arrival when the compositor gave no usable time |
| `capture_frames_untimed` | frames timed by their arrival because the compositor gave no usable time (on Linux: no `pts`, one of 0 or less, in the future, or over 1 s old), a total; `null` for sources other than `screen`. On Windows the compositor's time is the frame's `SystemRelativeTime` (the time it is shown), trusted from 1 s before the arrival to 50 ms after it; a frame without one, or with one outside that, is counted here |
| `frame_interval_ms_median`, `frame_interval_ms_p95`, `frame_interval_ms_max` | the time between frames the encoder handed on, by their capture times (the timeline a viewer plays back), since the last `stats`: median, 95th percentile (nearest rank) and largest. `null` with fewer than two intervals since the last `stats` (fewer than two frames in that second) and for sources without an encoder |
| `frame_gaps_long` | of those intervals, ones longer than 1.5 times the frame interval at the share's rate times the `frame_rate_divisor` in force, a total (a still screen counts one when it moves again) |
| `send_interval_ms_p95`, `send_interval_ms_max` | the time between frames handed to the transport, by the clock, since the last `stats`: 95th percentile and largest, `null` with fewer than two |
| `rtt_ms`, `loss_fraction` | when str0m has them, else `null` |
| `nacks`, `plis`, `firs` | received from the node |
| `dtls_version` | e.g. `"DTLS1_2"` |
| `audio` | the audio's counters (an addition), from an `opened` with `audio_rtp_parameters` until an `audio_error`; absent otherwise. Totals since `open` unless said: `frames_sent` (packets handed to the transport), `silence_frames_sent` (of those, ones whose every sample was zero, whoever made the zeros: the OS while the target is quiet, or the sidecar filling in when the target renders nothing or for a gap), `frames_dropped_capture` (packets the transport had no room for), `frames_dropped_stale` (packets not encoded because they were finished more than 120 ms after their capture), `frames_dropped_encryption` (never sent in the clear), `packets_sent` and `bytes_sent` (SRTP, on the socket), `bitrate_bps` (those bytes since the last `stats`), `capture_delay_ms_median` (since the last `stats`, from a packet's capture time, its first sample's, to the encoder taking it: with the OS's audio a packet's own length and the OS's delivery; with the tone about 0, or its `delay_ms`) and `encode_ms_median` (since the last `stats`), the two medians `null` without packets |

```json
{"stats": {"ms_since_open": 2019, "frames_sent": 60, "key_frames_sent": 1,
  "frames_dropped_source": 0, "frames_dropped_encryption": 0, "media_packets_sent": 1694,
  "media_bytes_sent": 1890224, "rtx_packets_sent": 6, "queued_packets": 0,
  "bandwidth_estimate_bps": 8253766, "target_bitrate_bps": 7428389, "rtt_ms": 0.37,
  "loss_fraction": 0.0, "nacks": 0, "plis": 0, "firs": 0, "dtls_version": "DTLS1_2",
  "t_ms": 2042.5}}
```

With audio, also:

```json
"audio": {"frames_sent": 500, "silence_frames_sent": 12, "frames_dropped_capture": 0,
  "frames_dropped_stale": 0, "frames_dropped_encryption": 0, "packets_sent": 500,
  "bytes_sent": 158400, "bitrate_bps": 126720, "capture_delay_ms_median": 30.4, "encode_ms_median": 0.35}
```

### `preview`

One picture of the sharer's preview, after a `preview` request. Only to the host (see the
request).

| field | |
|---|---|
| `width`, `height` | the picture's size |
| `jpeg` | the JPEG file as base64 (standard alphabet, padded): YUV 4:2:0, full range, BT.601, as JPEG viewers take it |
| `t_ms` | as on every message: when it was written |

```json
{"preview": {"width": 480, "height": 270, "jpeg": "/9j/4AAQSkZJRgABAgAAAQABAAD...", "t_ms": 10075.2}}
```

### `preview_frame`

One encoded frame of the stream preview, after a `preview` request with `"mode": "stream"`.
Only to the host, never logged: it is the sharer's screen in the clear.

| field | |
|---|---|
| `codec` | `"h264"` (Annex B, one access unit, with its SPS and PPS in a key frame), `"h264high"` (an addition: the same for an H264High session, its SPS with `profile_idc` 100) or `"av1"` (one temporal unit, OBUs with their size fields, with its sequence header in a key frame): the codec of the stream the frame was sent in, which a `set_codec` changes |
| `key` | whether it is a key frame. The first frame after a request, after a drop, and of a new stream after `set_codec`, is one |
| `t_ms` | **not** when it was written, as on every other message: the frame's capture time in milliseconds since `open` (the time its RTP timestamp is made from) |
| `data` | the frame as base64 (standard alphabet, padded) |

```json
{"preview_frame": {"codec": "h264", "key": true, "t_ms": 5012.338, "data": "AAAAAWdCwCqVoA..."}}
```

### `error`

| field | |
|---|---|
| `message` | what went wrong |
| `fatal` | `true`: the session is over, `closed` follows and the sidecar exits with status 1. `false`: the request was ignored and everything else carries on |
| `sink` | an addition, only on an error about one sink of a voice process (`add_sink`, `add_video_sink`, `remove_sink`, `set_sink_audio`): that sink's id. Absent otherwise |

The errors of a voice process are listed under "`error` and `closed` in a voice process".

Not fatal: a line that is not JSON, an unknown message, a request with fields that do not
parse (other than `open`), a request out of order, a refused `test_drop_media` or `test_end_audio`, a second
`open`, a second `capture` or one after `open`, a refused `preview` and a preview that stopped, a
refused `set_codec`. An encoder that did not open is `encoder_failed`, not an `error`, and audio
that cannot be had or stops is `opened.audio_error` or `audio_error`, never an `error`. Fatal: a protocol other than 1, any failed
`open`, `capture` without the feature, a capture that failed (the portal or PipeWire, Windows Graphics Capture, a Windows target that does not exist), an
engine failure after `open` (also a source that stopped, an encoder that failed after it encoded
a frame, or an engine thread that ended without closing).

A message never repeats what the host sent, because a line may carry the frame key: a line
that is not JSON is reported by its line and column, an unknown message by its name only when
that is lower case letters and underscores, fields that do not fit as the message's name and
either the missing field's name or `the fields do not fit the message`, a key that is not
base64 as `key is not base64`.

```json
{"error": {"message": "unknown message dance", "fatal": false, "t_ms": 0.09}}
{"error": {"message": "open: e2ee null is refused without --insecure-plain", "fatal": true, "t_ms": 0.1}}
```

### `closed`

The last message. `reason`:

| reason | | exit status |
|---|---|---|
| `close` | the host sent `close` | 0 |
| `end_of_input` | stdin ended (the host is gone or closed the pipe) | 0 |
| `error` | after a fatal `error` | 1 |
| `disconnected` | the transport stopped by itself | 1 |
| `capture_ended` | the screen capture ended by itself (stopped from the compositor, the window closed) | 0 |

In a voice process `disconnected` means either of its two transports stopped by itself, and
`capture_ended` never comes.

```json
{"closed": {"reason": "end_of_input", "t_ms": 21059.5}}
```

## The host going away

The sidecar reads stdin on its own thread and treats end of input (or a read error) like
`close`: it stops the engine, writes `closed` if it still can and exits with status 0. If
stdout cannot be written, it stops the engine and exits with status 1. A sidecar whose host
has gone does not keep running or sending.

Once the sidecar has decided to exit, for any reason, it is gone within 2 s: if stopping the
capture and the engine takes longer (a GPU call that hangs), it ends itself with the exit
status it had decided on, without writing `closed`. The capture is stopped before the engine
is waited for. The audio's capture is stopped first thing when the engine stops, and never
waited for: one stuck in the OS (a WASAPI activation waits up to 3 s) holds up nothing. A release
build aborts on a panic in any thread.

In a voice process the same holds: the microphone, the output, the video sinks and both
transports are stopped on the way out, the output fading out, and the process is gone within
2 s, a decoder that hangs in its driver included.

## Voice

An addition. A sidecar that carries voice (see "Finding voice") also carries the voice of a
call. It captures the microphone, runs it through the processing chain (echo cancellation,
noise suppression, gain control, the gate), encodes it as Opus, seals it and sends it on a send
transport of its own. It receives the others' microphones on a receive transport of its own,
opens them with their senders' keys, decodes them, buffers them against jitter, mixes them and
plays them on the output device; what it plays is the echo canceller's reference. On the same
receive transport it also receives what the person watches, when the host hands it over: a
webcam's or a stream's picture (a video sink), opened, decoded into GPU surfaces and handed to
the host on the frame channel at the moment each is to be shown; and a stream's sound (an audio
sink of its own kind), played through the same mixer and held to its picture. The host keeps
all signalling: it creates both transports at the node, connects them, creates the Microphone
source and one sink per remote microphone, webcam, stream and stream sound received here, sets
the node's pause, layers and priority of each, and passes on what the node and the encryption
group tell it. Out of a call the same process runs the microphone alone, for the settings' meter
and Test Mic (the preview).

What stays with the host: every picture and stream sound it does not hand to the sidecar (by
codec, when the call carries no video, after a failure), sending a webcam or a share, and every
other sound.

### Voice processes and share processes

One process carries one session, a share or a voice, for its whole life. The first of these
requests the sidecar accepts decides which: `capture` or `open` makes it a share process,
`open_voice` or `open_voice_preview` makes it a voice process. After `hello` alone, or with
`devices` only, it is neither yet.

In a voice process:

- as in a share process: `hello`, `close`, `error`, `closed`, "Framing" and "The host going
  away";
- with a voice meaning, described below: `start` (the microphone starts sending), `key` (our own
  sending key), `ice_state` and `connected` (with `transport`), `stats` (the voice's counters);
- refused, an error that is not fatal, nothing changed: `capture`, `open`, `set_max_bitrate`,
  `set_codec`, `preview`, `test_drop_media`, `test_end_audio` (`<name>: not in a voice process`);
- never sent: `opened`, `capture_ready`, `capture_cancelled`, `capture_changed`, `codec_set`,
  `encoder_failed`, `audio_error`, `key_frame_request`, `preview`, `preview_frame`.

In a share process every voice request (`open_voice`, `open_voice_preview`, `devices`,
`set_devices`, `set_mic`, `set_monitor`, `set_muted`, `set_profile`, `add_sink`,
`add_video_sink`, `remove_sink`, `set_stream`, `set_sink_audio`, `set_stream_bus`,
`set_output`, `recv_key`, `recv_key_remove`, `restart_ice`, and the test hook
`test_fail_video`) is refused, an error that is not fatal (`<name>: not in a share process`),
and the share goes on.

Why two processes and not one: the voice of a call must not end with a share, nor fail with
it, and the share's path stays as it was.

Why the pictures and the sound received are in the voice process and not in one of their own:
one receive transport and one clock carry the voices, the pictures and the stream sound, so a
picture can be held to its sound and a webcam to its owner's voice, and a stream's sound is part
of what the echo canceller hears as played. The call needs no more transports at the node than
voice alone. The price: a decoder that brings the process down takes the call's voice with it,
and the host carries the whole call on in its own path (see "What the host can rely on for
fallback").

A window has at most one voice process. It may run the preview, and `open_voice` turns that
same process into the call (see "The preview"). A call ends with `close`, and the process with
it; a meter still shown after the call starts a new process for its preview.

### Names shared with the share

A name means one thing in the whole protocol; where the meaning differs the voice has its own
name:

- `hello`, `start`, `key`, `close`, `error`, `closed`, `ice_state`, `connected`: the same
  meaning in both kinds of process; in a voice process `ice_state` and `connected` also name
  their transport, `error` may name a sink, `start` and `key` are the microphone's.
- `stats`: the same meaning (the process's counters, once a second), with the fields of its
  kind: a voice process sends those of "`stats` in a voice process", never a share's.
- `key_frame_request` (the node asking a share for a key frame) is not used by voice: a voice
  process asks for the key frames it needs itself, and tells none.
- Codec names (`"H264"`, `"H264High"`, `"AV1"`) mean the same codec in a share's `hello.codecs`,
  `open`, `set_codec` and `stats` as in a voice process's `hello.video`, `video_sink_opened` and
  `stats`; a voice process adds `"VP9"`, and `"H265"` is kept for H265.
- A sink's `kind` (`"microphone"`, `"stream_audio"`, `"webcam"`, `"stream"`) is the source's
  kind at the node, and the frame binding its frames open with (tags 1, 4, 2 and 3 of `e2ee.source`).
- `preview` (a share's picture, request and message) is not used by voice: the microphone with
  no call is `open_voice_preview`, answered `voice_preview_opened`, and Test Mic is
  `set_monitor`.
- `opened` (a share's answer) is not used by voice: `open_voice` is answered `voice_opened`.
- `audio_error` (a share's sound) is not used by voice: devices that fail are `mic_device` and
  `speaker_device`; a share's `stats.audio` is not a voice process's `stats.mic`.
- `devices` is both a request and its answer, as `preview` is in a share, both meaning the
  lists.
- `restart_ice` is the request, `ice_restart` the message that tells how it ended.

### Finding voice

The protocol stays version 1. A sidecar that carries voice says so in `hello`:

| field | type | |
|---|---|---|
| `voice.opus` | array of strings | the microphone profiles `send.opus` takes: `["speech", "hifi"]` |
| `voice.noise_suppression` | array of strings | the `settings.noise_suppression` values it takes: `["off", "rnnoise", "standard"]` |
| `voice.echo_reference` | array of strings | the `settings.echo_reference` values it takes: `["own", "loopback"]` |

```json
{"hello": {"protocol": 1, "engine": "0.1.0", "codecs": ["H264", "H264High"], "sources": ["file", "pattern", "screen"],
  "audio_backends": ["pipewire"],
  "voice": {"opus": ["speech", "hifi"], "noise_suppression": ["off", "rnnoise", "standard"], "echo_reference": ["own", "loopback"]},
  "t_ms": 0.06}}
```

`voice` is there in a sidecar built with the `voice` feature on Linux or Windows (the shipping
builds have it), by the build: nothing is probed, so a device may still fail to open later (see
`mic_device`). Without it `hello` has no `voice` key at all.

A host that finds no `voice` object in `hello` (an older sidecar, a build without the feature,
another system) treats native voice as unavailable and sends no voice request: it uses its own
voice path. A host whose user's settings ask for a value a list does not have uses its own path
for that call too, rather than a value close to it. Every value a list has works.

A sidecar without voice refuses `open_voice` and `open_voice_preview` as fatal errors
(`open_voice: this sidecar has no voice`) and every other voice request as an error that is not
fatal (`<name>: this sidecar has no voice`).

### Finding video

A sidecar that can receive pictures in its voice process says what it decodes in `hello`, beside
`voice`:

| field | type | |
|---|---|---|
| `video.decode` | array of objects | one per codec this sidecar decodes here, in the order `"H264"`, `"H264High"`, `"VP9"`, `"AV1"`: `{"codec": string, "hardware": boolean, "software": boolean}`. A codec neither can decode is not listed |
| `video.surfaces` | boolean | whether this sidecar can make GPU surfaces on this machine and hand them out on the frame channel. Every picture goes out as one, a software-decoded one too, so with `false` no picture can be handed out |

- `hardware`: the GPU's driver has a decoder for the codec here (on Linux a VA-API decode
  entrypoint for the profile: Constrained Baseline for `"H264"`, High for `"H264High"`, VP9
  Profile 0, AV1 Profile 0; on Windows a D3D11 video decoder profile for it). Asked once per
  process, when `hello` is answered, without opening a decoder.
- `software`: this build has the codec's software decoder (FFmpeg's own H264 and VP9, libdav1d
  for AV1). By the build.
- `"H265"` is never listed: no H265 stream is received yet (see `add_video_sink`).

```json
{"hello": {"protocol": 1, "engine": "0.1.0", "codecs": ["H264", "H264High", "AV1"], "sources": ["file", "pattern", "screen"],
  "audio_backends": ["pipewire"],
  "voice": {"opus": ["speech", "hifi"], "noise_suppression": ["off", "rnnoise", "standard"], "echo_reference": ["own", "loopback"]},
  "video": {"decode": [{"codec": "H264", "hardware": true, "software": true}, {"codec": "H264High", "hardware": true, "software": true},
                       {"codec": "VP9", "hardware": true, "software": true}, {"codec": "AV1", "hardware": true, "software": true}],
            "surfaces": true},
  "t_ms": 0.09}}
```

`video` is there in a sidecar that carries voice, is built with the `video` feature and hands
pictures out on this system: on Linux. A Windows sidecar has no `video` key until its frame
channel's transport is built and shown to work (see "Windows"), whatever its build. Without it
`hello` has no `video` key at all, and the host keeps every picture on its own path.

The GPU is asked for `hello` once, on one thread: the encoder's checks (`codecs`) first, then the
decode probe, each answer taken as it comes, both waited for at most 2 s in all: a driver that
hangs while it is opened must not hold `hello`. What has come by then is said; what has not is
said as a machine without a GPU says it, and the questions' thread is left behind. So a decode
probe that hangs leaves `codecs` as the encoder's checks found them, with `video` as below; an
encoder check that hangs leaves both so, the probe being asked after it:

```json
{"hello": {..., "codecs": ["H264"], ...,
  "video": {"decode": [{"codec": "H264", "hardware": false, "software": true}], "surfaces": false}, ...}}
```

How the host chooses a stream's path from it, before it makes the sink at the node: a picture
goes to the sidecar only when `video.surfaces` is `true`, the call's `open_voice` said
`"video": true`, and its codec is listed with a decoder for it: either kind for a stream (a
share) and for an H264 webcam; `software` for a VP9 webcam, whose spatial layers are decoded in
software; an AV1 webcam with spatial layers, and VP8, never (see `add_video_sink`). Every other
picture, and the sound of every stream whose picture is not here, stays on the host's own path.
A stream's sound goes where its picture goes, so the two can be held together.

### Order, answers and errors

Requests are handled in the order they come, each before the next line is read; only the
answer to `devices` may come later (it is never waited for by the requests after it). So a
request written after `open_voice` is handled after it: the host may write `recv_key`,
`add_sink` and the rest as soon as it has them, without waiting for `voice_opened` (if
`open_voice` fails, the process is over anyway).

| request | answer |
|---|---|
| `open_voice` | `voice_opened` |
| `open_voice_preview` | `voice_preview_opened` |
| `devices` | `devices` |
| `set_profile` | `profile_set` |

Every other voice request has no answer; what follows from it comes as messages (`restart_ice`
ends in an `ice_restart` message when the restart ends, up to 10 s later; `set_devices` brings
`mic_device` and `speaker_device`).

A voice request that is refused is an error that is not fatal whose message starts with the
request's name, a colon or a space, and why (`set_profile: a profile change is waiting for
start`, `set_muted before voice_opened`), and nothing it asked for is done. So a host waiting
for an answer fails that wait on an error that starts with the request's name. A message never
repeats what the host sent, as for every request (see `error`).

A refusal's text is fixed only where this document quotes it. Everything after the request's name
is for the log: a host acts on the request's name and `sink`, never on the rest.

A request that belongs to a call (`start`, `key`, `set_muted`, `set_profile`, `add_sink`,
`add_video_sink`, `remove_sink`, `set_stream`, `set_sink_audio`, `set_stream_bus`,
`set_output`, `recv_key`, `recv_key_remove`, `restart_ice`) before `voice_opened`, in a preview
included, is refused as `<name> before voice_opened`.

| request | no session | preview | call |
|---|---|---|---|
| `devices` | yes | yes | yes |
| `open_voice_preview` | yes | refused (`open_voice_preview: already open`) | refused (`open_voice_preview: a call is open`) |
| `open_voice` | yes | yes: the preview becomes the call | refused (`open_voice: already open`) |
| `set_mic`, `set_devices`, `set_monitor` | refused (`<name> before voice_opened`) | yes | yes |
| `start`, `key`, `set_muted`, `set_profile`, `add_sink`, `add_video_sink`, `remove_sink`, `set_stream`, `set_sink_audio`, `set_stream_bus`, `set_output`, `recv_key`, `recv_key_remove`, `restart_ice`, `test_fail_video` | refused | refused | yes |

With no session yet, `start` and `key` are refused as a share's are, `start before opened` and
`key before opened` (the process's kind is not decided yet), not `<name> before voice_opened`;
the message still starts with the request's name.

### Ids and units

- **Client ids** (`client`, `sender`): a client's snowflake as a decimal string, as the voice
  socket writes them (a JSON number cannot hold every snowflake in JavaScript), at most 20
  digits, a value up to 2^64 - 1. The two names are the same id: `client` where it names whose
  voice is played, `sender` where it names whose key it is. Anything else is a field that does
  not fit.
- **Sinks** (`sink`): the LocalId the host named in `CreateSink`'s `new_node` for that sink, an
  integer 1 to 2^32 - 1: the id the node's `Closed {nodes}` names. Never reused by the host on
  one voice socket, and a sink id is never taken twice in one process, whatever the sink's kind:
  audio sinks and video sinks share the one set of ids.
- **Stream keys** (`stream_key`): the stream's key as the node names the stream, the string its
  frames are bound with (`e2ee.source.stream_key`). Two sinks of one `client` with the same
  `stream_key` are one stream's picture and its sound.
- **Codecs** (`codec`): `"H264"` (Constrained Baseline), `"H264High"`, `"VP9"` (Profile 0),
  `"AV1"` (Profile 0), and `"H265"`, kept for H265 and refused today.
- **Devices** (`device`, `id`): `"default"`, the OS's default device of that direction, whichever
  it is at the moment; or a device id from `devices`: PipeWire's `node.name` on Linux, the
  WASAPI endpoint id on Windows. They survive restarts of the app and are unrelated to
  Chromium's device ids. `"default"` never appears in the lists.
- **Levels**: the speech-level scale, 0 to 100, which maps -60 to -5 dBFS onto 0 to 100 linearly
  (the scale of the app's gate threshold and its meter). Powers in dBFS.
- **Gains**: linear factors, 0 to 2 (1 leaves the sound as it is). Times in milliseconds.

### Timing

What the sidecar keeps to, from when it reads the request:

| what | promise |
|---|---|
| `mic_level` | every 40 ms while the input is open, in a preview and in a call, muted or not, connected or not |
| `set_muted` to `true` | nothing more is encoded; at most two packets (40 ms of audio) already encoded leave after it |
| `set_muted` to `false` | sending from the next 20 ms packet, within 40 ms |
| `set_mic` | from the next 10 ms block, without a gap: echo cancellation, noise suppression and gain control switched on warm up for 20 ms, then cross-fade over 20 ms; switched off, they cross-fade out over 20 ms; the gate switched on decides at once, switched off releases over 30 ms; the threshold from the next 40 ms tick |
| `set_stream`, `set_sink_audio`, `set_output`, deafen | a 10 ms linear ramp to the new gain |
| `set_stream_bus` | a linear ramp from the bus's gain at that moment to the new one over `ramp_ms` (at least 10 ms) |
| `add_sink`, `remove_sink` | the stream fades in or out over 10 ms |
| a video sink's first picture | the first key frame that opens is decoded as soon as its last packet is in and handed out at once; in a share with its sound playing, at the moment the sound plays its capture instant. Nothing else is waited for |
| a video sink with packets and no key frame yet | a key frame asked for (PLI) at its first packet, and again every 250 ms until one opens |
| a picture that opens after pictures that did not | a key frame asked for at once |
| a picture handed out | within 2 ms of its presentation time, on the frame channel |
| pictures of a sink that are late together (held behind a repaired packet, a blackout's repaired burst) | handed out no closer together than 12 ms, or 0.7 of the stream's picture interval above 60 fps; one superseded meanwhile by a newer due picture is dropped as `late` (an output timed by the display would show only the newest of them in a refresh anyway) |
| after 250 ms or more without a picture arriving | the pictures that then catch up (later than the delay covers, each come faster than its RTP step) do not raise the sink's own delay: the picture is current again when they have come, its sound in step |
| `remove_sink` of a video sink | no picture of it handed out after the request is read |
| a hardware decoder that fails | the stream decoded in software from the next key frame, which is asked for at once: pictures again within 1 s of the failure |
| `video_sink_failed` | within 1 s of the failure, a decode that has not returned after 1 s included |
| a stream's picture and its sound | within ±30 ms of each other from 2 s after the first picture, as far as the senders' reports tell their capture times (see "Sync") |
| a webcam's picture and its owner's voice | handed out so its estimated screen time (33 ms after hand-out, an estimate for a 60 Hz display) is the later of the voice's moment and the picture's own smoothed moment (at most 60 ms after the voice), never before the picture is ready; the voice never waits |
| `mic_speaking` | decided every 40 ms, sent when it changes |
| `remote_talking` | decided every 40 ms per stream, sent when it changes |
| `stats` | once a second, from `voice_opened` or `voice_preview_opened` on |
| a lost device | the default device is open within 1 s of the loss; back on the chosen device within 1 s of it being listed again |
| `devices` | answered within 5 s |
| `restart_ice` | `ice_restart` when the restart ends: at the latest 10 s after the request |
| exit | gone within 2 s of deciding to exit |

### A normal voice session

```
host                                          sidecar
{"hello": {"protocol": 1}}               ->
                                         <-   {"hello": {..., "voice": {...}}}
  host: CreateTransport Send and CreateTransport Receive for the sidecar (beside its own)
  host: registers an engine for the sending key (kid, counter) and for the receive keys
{"open_voice": {...}}                    ->
                                         <-   {"voice_opened": {"send": {...}, "receive": {...}, "input", "output"}}
{"recv_key": {...}}                      ->   one per sender and epoch held, sent at once
  host: ConnectTransport (send) with send.dtls_parameters,
        ConnectTransport (receive) with receive.dtls_parameters,
        CreateSource Microphone on the send transport with send.rtp_parameters
{"start": {}}                            ->
                                         <-   {"ice_state": {"state": "checking", "transport": "send", ...}}
                                         <-   {"ice_state": {"state": "completed", "transport": "send", ...}}
                                         <-   {"connected": {"transport": "send", ...}}
                                         <-   the same for "receive"
                                         <-   {"mic_level": {...}}           every 40 ms
                                         <-   {"mic_speaking": {...}}        when it changes
                                         <-   {"stats": {...}}               once a second
```

ICE and DTLS start on both transports at `open_voice`, so `ice_state` and `connected` may come
before or after `start`. The microphone's audio flows once both `start` was read and the send
transport is connected. `mic_level` comes from `voice_opened` on, before `start` too.

Another member's microphone appears (`SourcesAdded`, or the channel's snapshot), and its keys
are there:

```
  host: CreateSink {new_node: 41, transport: <the sidecar's receive transport>, source} -> Sink {node: 41, rtp_parameters}
{"add_sink": {"sink": 41, "client": "1204998712233918464", "rtp_parameters": {...}, "gain": 1, "muted": false}} ->
  host: ConfigureSink {node: 41, paused: false}
                                         <-   {"remote_talking": {"client": "1204998712233918464", "talking": true, ...}}
                                              when it changes
```

The epoch changes (a member joins or leaves):

```
{"recv_key": {...}}                      ->   the new epoch's keys, one per sender, at the epoch's entry
{"key": {...}}                           ->   our own sending key, when the group sends in the new epoch
{"recv_key_remove": {"epoch": 6}}        ->   when the old epoch is retired, 10 s after
```

A member leaves, or replaces its source (Hi-Fi on or off):

```
  node: Closed {nodes: [41]}
{"remove_sink": {"sink": 41}}            ->
  and for a replaced source, the new one as above: CreateSink, add_sink, ConfigureSink
{"recv_key_remove": {"sender": "1204998712233918464"}} ->   once the encryption group no longer has it
```

The person watches someone's share, with its sound (a call opened with `"video": true`; the
share's codec listed in `hello.video`):

```
  host: CreateSink {new_node: 57, transport: <the sidecar's receive transport>, source: <the Stream>} -> Sink {node: 57, rtp_parameters}
{"add_video_sink": {"sink": 57, "client": "1204998712233918464", "kind": "stream", "stream_key": "...", "rtp_parameters": {...}}} ->
  host: CreateSink {new_node: 58, ..., source: <the StreamAudio>} -> Sink {node: 58, rtp_parameters}
{"add_sink": {"sink": 58, "client": "1204998712233918464", "kind": "stream_audio", "stream_key": "...", "rtp_parameters": {...}, "gain": 1, "muted": false}} ->
  host: ConfigureSink {node: 57, layers, priority, paused: false} (from the tile's role), ConfigureSink {node: 58, paused: false}
                                         <-   {"video_sink_opened": {"sink": 57, "codec": "AV1", "decoder": "av1 (vaapi)", "hardware": true, ...}}
                                              the pictures on the frame channel, the sound in the mixer, held together
  the tile is hidden:  host: ConfigureSink {node: 57, paused: true}; nothing comes, nothing is asked for
  the tile is shown:   host: ConfigureSink {node: 57, paused: false}; the next key frame shows
  the decoder fails:                     <-   {"video_sink_failed": {"sink": 57, "reason": "decoder", ...}}
                       host: receives that stream's picture and sound through its own path,
                             remove_sink 57 and 58, closes both sinks at the node
  stops watching:      host: closes both sinks at the node, {"remove_sink": {"sink": 57}}, {"remove_sink": {"sink": 58}}
```

The person mutes, deafens, turns someone down, changes a setting:

```
{"set_muted": {"muted": true}}           ->   host: op 5 on the event socket, as for its own path
{"set_output": {"deafened": true}}       ->   and set_muted true with it: a deafen mutes the microphone
{"set_stream": {"client": "1204998712233918464", "gain": 0.6}} ->
{"set_output": {"volume": 0.8}}          ->
{"set_mic": {"noise_suppression": "standard"}} ->
```

The device changes, or is unplugged and comes back:

```
{"set_devices": {"input": {"device": "alsa_input.usb-Blue_Yeti-00.analog-stereo"}}} ->
                                         <-   {"mic_device": {"state": "open", "id": "alsa_input.usb-...", "name": "Yeti Stereo Microphone", ...}}
  unplugged:                             <-   {"mic_device": {"state": "lost", "id": "alsa_input.usb-...", ...}}
                                         <-   {"mic_device": {"state": "open", "id": "<the default's>", ...}}
  plugged in again:                      <-   {"mic_device": {"state": "open", "id": "alsa_input.usb-...", ...}}
```

The profile changes (Hi-Fi Voice on), on a new send transport, without a leave:

```
  host: CreateTransport Send (a new one), registers a new engine for the sending key (a new kid)
{"set_profile": {"opus": "hifi", "transport": {...}, "e2ee": {...}}} ->
                                         <-   {"profile_set": {"opus": "hifi", "dtls_parameters", "rtp_parameters", ...}}
  host: ConnectTransport (the new one), CreateSource Microphone with replaces: <the old source>
{"start": {}}                            ->   the new session sends, the old one stops
  host: CloseTransport (the old one), releases the old engine's kid
```

ICE restart, for either transport on its own (here the receive transport):

```
                                         <-   {"ice_state": {"state": "disconnected", "transport": "receive", ...}}
  host: after 4 s, RestartIce {transport: <the receive transport's id>} -> IceRestarted {ice_parameters}
{"restart_ice": {"transport": "receive", "ice_parameters": {...}}} ->
                                         <-   {"ice_state": {"state": "connected", "transport": "receive", ...}}
                                         <-   {"ice_restart": {"transport": "receive", "outcome": "connected", ...}}
  not connected within 10 s:             <-   {"ice_restart": {"transport": "receive", "outcome": "failed", "reason": "..."}}
                                              the host starts a fresh session, as for its own transports
```

Leave, a channel move's leave included, or a fresh voice session:

```
{"close": {}}                            ->
                                         <-   {"closed": {"reason": "close", ...}}
  sidecar exits with status 0
  host: CloseTransport for both, in either order with the close (or the node ends them with the session)
```

A dropped voice socket that resumes needs nothing here: the transports and the sidecar keep
running, as a share's do. A fresh voice session is a new process with `open_voice` on the new
session's transports. A receive transport's ICE restart keeps every sink, video sinks included:
pictures come again from the next key frame, asked for by the rules of "Key frames, pause, layers and priority".

### The preview

Out of a call, the settings' meter and Test Mic run the microphone in a voice process of their
own, with no transport:

```
{"hello": {"protocol": 1}}               ->
                                         <-   {"hello": {..., "voice": {...}}}
{"devices": {}}                          ->
                                         <-   {"devices": {"inputs": [...], "outputs": [...], ...}}
{"open_voice_preview": {"input": {"device": "default"}, "settings": {...}}} ->
                                         <-   {"voice_preview_opened": {"input": {...}, "output": null, ...}}
                                         <-   {"mic_level": {...}}           every 40 ms
                                         <-   {"mic_speaking": {...}}        when it changes
{"set_mic": {"gate_threshold": 30}}      ->   the person moves the threshold
{"set_monitor": {"on": true}}            ->   Test Mic: the processed microphone on the output
                                         <-   {"speaker_device": {"state": "open", ...}}
{"set_monitor": {"on": false}}           ->
then either
{"close": {}}                            ->   the settings closed
or, when a call starts in this window,
{"open_voice": {...}}                    ->   the preview becomes the call, as above
```

`open_voice` in a preview takes its input over: the device stays open when `open_voice.input`
names the same device (the meter and the chain go on without a gap), and is reopened otherwise;
the settings become `open_voice`'s, the monitor goes off (as starting a call ends Test Mic), and
the output opens on `open_voice.output`. From then on the process is the call in every way.
There is no way back from a call to a preview: the call ends with `close`.

In a call, Test Mic is `set_monitor`, and the settings' meter reads the call's `mic_level`.

### What the host can rely on for fallback

The sidecar never changes to another path by itself, and never leaves the call at the node.
What the host can watch, to move the call's voice to its own path:

- the process's exit (every way it ends, a crash and an abort included);
- a fatal `error`, always followed by `closed {reason: "error"}` and exit status 1;
- `closed` with any reason, always the last message;
- `stats` once a second from `voice_opened` on, whatever the transports do: none for some
  seconds means the sidecar is stuck;
- per transport, `ice_state` `disconnected`, and an `ice_restart` that `failed`.

Every one of these moves the whole call, the pictures and stream sound received here included.
One stream on its own moves to the host's path on:

- a refused `add_video_sink`, or a refused `add_sink` of a stream's sound: that sink is not
  received here;
- `video_sink_failed`: that picture is not received here any more. Its sound, if the sidecar
  plays it, plays on until the host removes it; the host moves the two together.

Neither closes the process nor touches the voices or the other sinks.

Devices that come and go are never fatal and never close the process: they are `mic_device`
and `speaker_device`.

### Sync

A stream's picture and sound, and a webcam's picture and its owner's voice, are held together
by rules the host relies on and does not drive: there is no request or field for it.

What is compared is capture time: the instant the sender captured a picture or a stretch of
sound, as the sender reports (RTCP) the node forwards tell it for each sink. A sink without a
sender report yet has no capture times, and is shown or played by its own timing until it has
one.

- **A stream** (a share): its video sink and its stream-audio sink (same `client`, same
  `stream_key`) are one group, from when both are added, in either order, until either is
  removed. The picture and the sound play each capture instant at the same moment; whichever
  of the two comes later sets the delay: the sound is held back, or the pictures wait. The
  group is locked from the first picture both have capture times for: that picture is already
  shown at its sound, and no later correction is needed for the lock (only for the network's
  changes, which move the two together). A stream's sound held for its picture is outside the
  voices' playout: the voices are never held for it.
- **A webcam** follows its owner's voice: the microphone sinks of its `client`. While the voice
  plays, a picture is due on screen at the later of the moment the voice plays its capture instant
  and its own smoothed moment, the latter at most 60 ms after the voice, with the screen taken to
  be 33 ms after hand-out (an estimate for a 60 Hz display). Its hand-out is therefore due 33 ms
  before the voice plays that instant, and never before the picture is ready; a picture decoded
  after its target goes out at once. The voice is never held for a picture, so a webcam's lips may
  trail its voice by the picture's own delay. While the owner has no microphone sink here, or the
  voice plays nothing of the sender's (silent, or nothing coming), the pictures keep the delay they
  last had, or their own timing if they never had one. (A stream's picture is unchanged: it is
  handed out at the moment its sound plays, without the 33 ms display allowance.)
- **Their own timing**: each picture at its capture time plus the delay the stream's own jitter
  calls for, so that a picture late by the network's usual jitter is still on time.

A sender whose share's picture and sound leave through two transports with two clocks (a native
share whose client sends its sound through its own browser path, as clients before native share
sound do) is held together as well as the node's sender reports of the two allow.

`stats` tells how well it holds: `sync_offset_ms` of a video sink, `sync_hold_ms` of a
stream-audio sink.

### Key frames, pause, layers and priority

The sidecar asks for the key frames its video sinks need itself, as RTCP PLI on the receive
transport, at most one every 250 ms per sink: while a sink has packets and no key frame yet;
at the first picture that opens after pictures that did not (a new epoch's key that came late,
for example), as the host's own receive path does; when a gap is not repaired within its repair
window; when a picture is dropped because the decoder was behind; and when a decoder asks for
one (after an error, or when software takes over from hardware). The host sends no `RequestKeyFrame` for a video sink of the sidecar, and is told
of none (`stats` counts them as `plis`).

Pause, spatial and temporal layers and priority stay the node's `ConfigureSink`, sent by the host
from the tile's role as for its own consumers, before and after `add_video_sink`. A sink nobody
shows is paused at the node and receives nothing; while nothing comes, nothing is asked for.
Packets of a layer the host left out never come; a change of layer reaches the sidecar as a
picture of another size, which it decodes as it comes.

### Test devices

Under `--test-hooks` a voice process opens no audio device of the OS's, nor reads its device
lists: every input and output is one of these, for tests that must neither record nor play
anything on the machine they run on.

| id | name | |
|---|---|---|
| `test-tone` | `Test tone` | an input, the default: a steady 440 Hz tone at -20 dBFS, the same on both channels with `"hifi"` |
| `test-silence` | `Test silence` | an input: digital silence |
| `test-slow-tone` | `Test slow tone` | an input: the tone of `test-tone`, which opens only 2.5 s after it is asked, as a device that keeps the OS busy |
| `test-output` | `Test output` | an output, the default: takes what is played every 10 ms, as a device does, and throws it away |
| `test-slow-output` | (not listed) | an output as `test-output`, which opens only 800 ms after it is asked, as a device that keeps the OS busy; it is in no device list and is opened by name |

Each runs on a thread of its own, paced by the clock in 10 ms periods, and opens and is told as
a device of the OS's is (`mic_device`, `speaker_device`). `devices` is answered with these lists
at once, and `devices_changed` never comes. Any other device id is one that is not there: the
default stands in for it. There is nothing to record for the `"loopback"` echo reference, which
stays on what the sidecar plays. Without the flag these ids are device ids like any other.

The GPU too can be kept out of a test: under `--test-hooks`, with `PYLON_MEDIA_TEST_GPU=none` in
its environment, `hello` asks the GPU nothing and says every codec is decoded in software and
surfaces are made, and `codecs` is `["H264"]`. So a test of the protocol can
open a call with `"video": true` and have video sinks refused for what the request and the router
say; a video sink that passes every check opens the GPU all the same.

## Voice: host to sidecar

### `open_voice`

Opens the voice of a call: the microphone and its chain, the output and its mixer, the send
transport and the receive transport. Answered with `voice_opened`. Allowed once, after `hello`,
in a process with no session or in a preview (see "The preview"). A second `open_voice` is an
error that is not fatal.

| field | type | |
|---|---|---|
| `router_rtp_capabilities` | object | the router's RTP capabilities, as the node sends them, as for `open` |
| `send` | object | required: the microphone's sending, below |
| `receive` | object | required: `transport`, the receive transport's parameters, untouched, of the shape of `open.transport` |
| `input` | object | required: `device`, a string, `"default"` or a device id |
| `output` | object | required: `device`, a string, `"default"` or a device id |
| `settings` | object | required: the chain's settings, below, every field required |
| `volume` | number 0 to 2 | optional, 1 when absent: the output volume, see `set_output` |
| `muted` | boolean | required: nothing is sent while `true`, see `set_muted` |
| `deafened` | boolean | required: the others' voices are silent while `true`, see `set_output` |
| `video` | boolean | required: whether this call receives pictures here (`add_video_sink`). `false` when the host keeps every picture on its own path, as it does while the app's hardware acceleration is off. `true` only from a sidecar whose `hello.video.surfaces` is `true` |

`muted` and `deafened` are required so that a host can never send a microphone the person had
muted by leaving a field out. `video` is required so that whether the GPU is used is always the
host's saying.

With `"video": true` the receive transport also takes the router's video codecs, from
`router_rtp_capabilities`: each `video/H264`, `video/VP9` and `video/AV1` entry with the RTX
entry whose `apt` is its payload type, and the header extension ids the router gives for video:
`mid`, `transport-wide-cc`, `abs-send-time` and the Dependency Descriptor. The ids read are those
of audio's `mid`, `transport-wide-cc` and `ssrc-audio-level` and of those four for video; any
other extension of the router is not read. A router that gives one of these extensions one id for
audio and another for video, or one id to two of them, opens all the same: the call carries voice,
and every `add_video_sink` is refused (`add_video_sink: the router's video extension ids do not fit
the session's: the router numbers ...`), so its pictures stay with the host. Nothing of the GPU
is opened by `open_voice`: the call's GPU device opens with its first video sink (and again with
the next one after the device was lost, see `video_sink_failed`), a sink's decoder with the sink.
With `"video": false` the receive transport takes Opus alone, as before, and `add_video_sink` is
refused.

`send`:

| field | type | |
|---|---|---|
| `transport` | object | the send transport's parameters, untouched, of the shape of `open.transport` |
| `e2ee` | object or `null` | required (`null` must be said): frame encryption, the fields of `open.e2ee`, bound as the microphone: `source` is `{"tag": 1}`, `stream_key` absent or `null`; `kid` from the host's engine registration (1 to 255, never the host's own 0). `null` is refused without `--insecure-plain`; with `null` the receiving is in the clear too, and `recv_key` is refused |
| `opus` | string | `"speech"` or `"hifi"`, a value `hello.voice.opus` lists |

The profiles, as the app's two microphone profiles:

| `opus` | sent | captured | the chain |
|---|---|---|---|
| `"speech"` | Opus at 96000 bit/s, mono (VOIP), 20 ms packets, in-band FEC, DTX as libwebrtc does it | one channel | every stage as `settings` say |
| `"hifi"` | Opus at 128000 bit/s, stereo (AUDIO), 20 ms packets, in-band FEC, no DTX | two channels | echo cancellation, noise suppression and gain control are not applied, whatever `settings` say (they apply again under `"speech"`); the gate and the threshold are, to both channels together, from their joint level |

`settings`:

| field | type | |
|---|---|---|
| `echo_cancellation` | boolean | |
| `echo_reference` | string | what the echo canceller takes as the sound to remove, a value `hello.voice.echo_reference` lists. `"own"`: what this sidecar plays (its mixer's output): the call's voices, and the sound of the streams it plays. `"loopback"`: everything the output device plays, as the OS captures it (PipeWire's monitor of the sink, WASAPI loopback of the endpoint), which also has the sounds the host plays itself; it follows the output device |
| `noise_suppression` | string | `"off"`, `"rnnoise"` (the app's AI noise suppression) or `"standard"` (WebRTC's noise suppressor), a value `hello.voice.noise_suppression` lists |
| `gain_control` | boolean | |
| `gate` | boolean | |
| `gate_threshold` | number 0 to 100 | on the speech-level scale, as the app stores it |

What it does:

- Opens the input on `input.device` and the output on `output.device`. A device id that is not
  there opens the default device of that direction instead, and the chosen one again when it is
  listed (see `mic_device`). A side that cannot be opened at all is not fatal: `voice_opened`
  says `null` for it and the sidecar keeps trying (see `mic_device`). The answer waits at most
  about a second for the devices: a side still opening then is `null` in it too, and is told by
  `mic_device` or `speaker_device` once it opens; meanwhile `stats` come and `close` is read.
- Starts the chain: `mic_level` and `mic_speaking` from now on. Nothing is sent yet.
- Binds a socket for each transport and starts ICE and DTLS toward both. Each transport uses its
  first UDP candidate (TCP candidates are ignored) and its sha-256 fingerprint, as `open`'s.
- With `send.e2ee`, everything sent is sealed with the key, kid and counter given, bound as the
  microphone (tag 1), and everything received is opened with the keys `recv_key` gives.
- Answers `voice_opened`.

The microphone is sent on mid `"0"` of its own transport, the router's Opus payload type, with
the `mid`, `transport-wide-cc` and `ssrc-audio-level` header extensions where the router lists
them for audio; each packet carries its audio level for the node's speaking detection. No NACK
and no RTX are sent for it.

An `open_voice` that fails is a fatal error: fields that do not parse or are missing, a value a
`hello.voice` list does not have, a number out of its range, a refused `null`, an `e2ee` with
another tag or a stream key, a key that is not 16 bytes of base64, a router without 48 kHz
stereo Opus, a transport without a UDP candidate or that cannot be used, a sidecar without voice,
`"video": true` from a sidecar without `hello.video` (`open_voice: this sidecar receives no
video`) or whose `hello.video.surfaces` is `false` (`open_voice: no picture can be handed out on
this machine`). A device that cannot be opened is not, nor a router whose video cannot be
received (above).

```json
{"open_voice": {
  "router_rtp_capabilities": {"codecs": [...], "headerExtensions": [...]},
  "send": {"transport": {"id": "7c0e1d22", "ice_parameters": {...}, "ice_candidates": [...], "dtls_parameters": {...}},
           "e2ee": {"format": 1, "epoch": 5, "key": "AAECAwQFBgcICQoLDA0ODw==", "kid": 2, "counter": 811234,
                    "source": {"tag": 1}},
           "opus": "speech"},
  "receive": {"transport": {"id": "9f31a0b4", "ice_parameters": {...}, "ice_candidates": [...], "dtls_parameters": {...}}},
  "input": {"device": "default"},
  "output": {"device": "default"},
  "settings": {"echo_cancellation": false, "echo_reference": "own", "noise_suppression": "rnnoise",
               "gain_control": false, "gate": false, "gate_threshold": 15},
  "volume": 1,
  "muted": false,
  "deafened": false,
  "video": true}}
```

### `start` in a voice process

After `voice_opened`, the host's `CreateSource` of the Microphone made: the microphone's audio
is sent from the next packet once the send transport is connected (at once if it is), unless
muted or the monitor is on. After `profile_set`, once more: the host has made the new source
(with `replaces`), and the new session sends from its next packet while the old one stops (see
`set_profile`). Refused, an error that is not fatal: before `voice_opened`
(`start before voice_opened`), or a second time with no `profile_set` waiting
(`start: already started`). No answer.

```json
{"start": {}}
```

### `key` in a voice process

Our own sending key, as `key` in a share: `format`, `epoch`, `key` (base64 of 16 bytes); the kid
and the counter carry on. It replaces the key of every microphone session of the process (the
one sending and one waiting after `profile_set`). Refused, an error that is not fatal: before
`voice_opened`, in a session opened with `"e2ee": null`, an unknown format, a key that is not 16
bytes of base64. No answer. The key is never logged.

```json
{"key": {"format": 1, "epoch": 6, "key": "AAECAwQFBgcICQoLDA0ODw=="}}
```

### `set_muted`

| field | type | |
|---|---|---|
| `muted` | boolean | required |

Muted, nothing more is encoded and nothing is sent: at most two packets (40 ms of audio)
already encoded leave after the request is read. The chain keeps running: `mic_level` and
`mic_speaking` go on, so talking while muted can be told. Unmuted, sending starts again from the
next 20 ms packet, within 40 ms. The same value again changes nothing. It does not touch the
voice state at the node (op 5 on the event socket is the host's), nor the transports. Call only.
No answer.

```json
{"set_muted": {"muted": true}}
```

### `set_mic`

Changes the chain's settings while it runs: any of the fields of `open_voice.settings`, the
others staying as they are. In a preview and in a call. Applied from the next 10 ms block
without a gap and without reopening the input, as "Timing" says. `echo_reference` changes to
`"own"` at once, to `"loopback"` once the loopback capture is open (on Windows that may take
over a second), the reference before staying until then. An empty object changes nothing.

A field that does not parse, a number out of range or a value a `hello.voice` list does not
have refuses the whole request, an error that is not fatal, and nothing changes. No answer.

```json
{"set_mic": {"noise_suppression": "standard", "gate": true, "gate_threshold": 32.5}}
```

### `set_profile`

Changes the microphone's profile during a call, as the app does: a new stream that replaces the
old one at the node, here on a new send transport, because a microphone session is bound to the
encoder settings and the transport it opened with. Answered with `profile_set`. Call only.

| field | type | |
|---|---|---|
| `opus` | string | required: `"speech"` or `"hifi"`. The same profile again makes a new session too |
| `transport` | object | required: the new send transport's parameters, untouched |
| `e2ee` | object or `null` | required: as `send.e2ee`, with a kid of its own (the host registers a new engine), so that no frame of the old session and the new one can share a nonce. `null` only when `open_voice` had `null` |

What it does, in this order:

- It is refused, an error that is not fatal starting with `set_profile`, nothing changed and the
  microphone sending on as before: before `voice_opened`, fields that do not parse, a value
  `hello.voice.opus` does not list, an `e2ee` that `open_voice` would refuse or one that is
  `null` when `open_voice`'s was not (or the other way round), a transport that cannot be used,
  or a change already waiting for its `start` (`set_profile: a profile change is waiting for
  start`).
- A new microphone session is opened on the new transport: ICE and DTLS start, and from now on
  `ice_state`, `connected`, `restart_ice` and `ice_restart` with `"transport": "send"` are about
  the new transport. The old session goes on sending.
- `profile_set` answers with the new session's parameters.
- At the next `start`, the new session sends (once its transport is connected) and the old one
  stops and is closed: its transport at the node is the host's to close. The input is reopened
  then if the profile captures another number of channels (`mic_device` follows), a gap of one
  reopen. `stats.mic` counts the new session from then on.

A key change (`key`) while a change waits goes to both sessions.

```json
{"set_profile": {"opus": "hifi",
  "transport": {"id": "c21d9e07", "ice_parameters": {...}, "ice_candidates": [...], "dtls_parameters": {...}},
  "e2ee": {"format": 1, "epoch": 6, "key": "AAECAwQFBgcICQoLDA0ODw==", "kid": 3, "counter": 99120,
           "source": {"tag": 1}}}}
```

### `devices`

Asks for the OS's audio devices. Answered with `devices` within 5 s; from then on every change
of either list is a `devices_changed` message, until the process ends. Allowed after `hello` in
a process with no session, in a preview and in a call; it does not decide the process's kind.
Another `devices` is answered again with the lists as they are. When the OS's lists cannot be
read, or have not come 4.5 s after the request, it is refused, an error that is not fatal
starting with `devices:`; lists that come after such a refusal are sent as `devices_changed`.

```json
{"devices": {}}
```

### `set_devices`

Moves the input, the output or both to another device. In a preview and in a call.

| field | type | |
|---|---|---|
| `input` | object | optional: `device`, `"default"` or a device id |
| `output` | object | optional: `device`, `"default"` or a device id |

Each side named is reopened on its device (on the default while the device is not there, and on
it once it is listed), a gap of one reopen in what is captured or played. Nothing changes at the
node: no new source, no new sink. Each side named is followed by one `mic_device` or
`speaker_device` once it is open again or found lost; when it names the device already in use,
nothing is reopened and that message comes at once. The `"loopback"` echo reference follows the
output. In a preview whose output is not open (no monitor yet), the output is only noted and
opened there when the monitor turns on. Fields that do not parse refuse the request, an error
that is not fatal. No answer.

```json
{"set_devices": {"input": {"device": "alsa_input.usb-Blue_Yeti-00.analog-stereo"}, "output": {"device": "default"}}}
```

### `add_sink`

Receives one remote source's Opus: the node's sink of it, on the sidecar's receive transport. A
microphone, or a stream's sound. Call only.

| field | type | |
|---|---|---|
| `sink` | integer 1 to 2^32 - 1 | required: the sink's LocalId, `CreateSink.new_node` |
| `client` | string | required: the client id of the source's owner. Its keys open the frames |
| `kind` | string | required: `"microphone"` or `"stream_audio"`, the source's kind at the node |
| `stream_key` | string | required with `"stream_audio"`: the stream's key. Absent or `null` with `"microphone"` |
| `rtp_parameters` | object | required: the `Sink` answer's `rtp_parameters`, untouched: Opus 48000/2 on the router's payload type, a mid, one encoding with its SSRC, header extension ids equal to the router's |
| `gain` | number 0 to 2 | optional, 1 when absent: a microphone's, this person's volume (see `set_stream`); a stream's sound's, its own volume (see `set_sink_audio`) |
| `muted` | boolean | optional, `false` when absent: muted for us, as `gain` |

A microphone (`"microphone"`): its frames are opened bound as tag 1, with `client`'s key of the
frame's epoch (any kid of that sender opens). The stream joins the mixer, fading in over 10 ms,
at `gain` times the output volume, silent while `muted` or while deafened; its talking is told
by `remote_talking`.

A stream's sound (`"stream_audio"`): its frames are opened bound as tag 4 with `stream_key`, with
`client`'s keys as a microphone's. The stream joins the mixer, fading in over 10 ms, at `gain`
times the stream bus's gain (`set_stream_bus`) times the output volume, silent while `muted`. It
is the stream's, not the person's: deafen does not silence it, `set_stream` does not reach it,
its talking is never decided and never raises `remote_talking`. Its jitter buffer is its own,
set for a stream's sound and not a voice's, and it is held to the stream's picture when the
sidecar receives that too (see "Sync").

Packets that come before the sidecar has read `add_sink` are dropped, so the host writes it
before `ConfigureSink` resumes the sink. `kind` does not depend on `open_voice.video`: whether a
stream's sound is received here is the host's choice, which follows its picture.

Refused, an error that is not fatal, nothing added: before `voice_opened`
(`add_sink before voice_opened`, without `sink`); and with `sink` set: a `sink` already added and
not removed (as an audio or a video sink), a mid or SSRC another sink has, RTP parameters the
session cannot use, a `client` that is not a client id, a `kind` other than the two, a missing
`stream_key` with `"stream_audio"` or one with `"microphone"`, a `gain` out of range. The host
then closes the sink at the node and may try again with a new sink, as it does for its own
failures; a stream's sound refused is received through the host's own path, with its picture.
No answer.

```json
{"add_sink": {"sink": 41, "client": "1204998712233918464", "kind": "microphone",
  "rtp_parameters": {"mid": "3", "codecs": [{"mimeType": "audio/opus", "payloadType": 100, "clockRate": 48000, "channels": 2, ...}],
                     "headerExtensions": [...], "encodings": [{"ssrc": 30419112}], "rtcp": {...}},
  "gain": 1, "muted": false}}
{"add_sink": {"sink": 58, "client": "1204998712233918464", "kind": "stream_audio", "stream_key": "...",
  "rtp_parameters": {"mid": "7", "codecs": [{"mimeType": "audio/opus", "payloadType": 100, "clockRate": 48000, "channels": 2, ...}],
                     "headerExtensions": [...], "encodings": [{"ssrc": 1180227315}], "rtcp": {...}},
  "gain": 0.8, "muted": false}}
```

### `add_video_sink`

Receives one remote picture: a webcam or a stream (a share), the node's sink of it, on the
sidecar's receive transport. Its pictures are opened, decoded into GPU surfaces and handed out
on the frame channel. Call only, in a call opened with `"video": true`.

| field | type | |
|---|---|---|
| `sink` | integer 1 to 2^32 - 1 | required: the sink's LocalId, `CreateSink.new_node` |
| `client` | string | required: the client id of the source's owner. Its keys open the frames |
| `kind` | string | required: `"webcam"` or `"stream"`, the source's kind at the node |
| `stream_key` | string | required with `"stream"`: the stream's key. Absent or `null` with `"webcam"` |
| `rtp_parameters` | object | required: the `Sink` answer's `rtp_parameters`, untouched: the codec and its RTX on the router's payload types, a mid, one encoding with its SSRC, RTX SSRC and `scalabilityMode` where the node gives one, header extension ids equal to the router's |

What is received:

| codec (`mimeType`, parameters) | taken | |
|---|---|---|
| `video/H264`, `packetization-mode` 1, not High | yes, as `"H264"` | single NAL units, STAP-A and FU-A. A webcam's simulcast reaches the sidecar as one stream whose size changes at a key frame when the node switches layers |
| `video/H264`, `packetization-mode` 1, High (`profile-level-id` `64....`) | yes, as `"H264High"` | as `"H264"` |
| `video/VP9`, `profile-id` 0 or absent | yes, as `"VP9"` | spatial layers (a webcam's `L3T3_KEY`) and temporal layers; each spatial layer's frame opened on its own, the picture decoded from the layers that came. A stream with more than one spatial layer is decoded in software |
| `video/AV1`, `profile` 0 or absent, one spatial layer (`scalabilityMode` absent or `L1T*`) | yes, as `"AV1"` | temporal layers |
| `video/AV1` with more than one spatial layer (`L2*`, `L3*`, `S*`) | refused | |
| `video/VP8` | refused | |
| `video/H265` | refused | the name `"H265"` is kept for it |
| anything else | refused | |

A codec is also refused when `hello.video` does not list it, or lists it with no decoder this
stream can use (a VP9 stream with spatial layers needs `software`): `add_video_sink: VP9 is not
decoded here`.

The frames are opened with `client`'s key of the frame's epoch (any kid of that sender opens),
bound as tag 2 for a webcam, tag 3 with `stream_key` for a stream, with the codec's E2EE rules
(H264 and H264High as H264). A picture any part of which does not open is dropped and counted,
and never reaches a decoder. The sidecar keeps its own packet buffer for the sink: packets in
order of their sequence numbers, NACKs for the missing ones (the node resends them on the RTX
stream), a picture handed to the decoder once its packets are in and every picture before it
was; a picture whose gap is not repaired within its repair window is given up, and pictures
after it wait for a key frame (one is asked for). A missing packet is asked for once its gap has
been open 20 ms (a packet only late by less is never asked for), and asked again, at most four
times, after the round trip and 5 ms but at least 15 ms, each later retry waiting twice the one
before. The round trip is measured from the node's DLRR answer to the sidecar's RRTR (the node
names its own stream's SSRC in it), 100 ms until one came; the sink's first sender report is
answered with a receiver report at once, so the node learns the round trip too. The repair
window, from when later packets came: 20 ms, the first two retry waits, the round trip and 20 ms,
plus 5 ms for each missing packet up to this one (the node resends two every 10 ms), at least 80
and at most 400 ms; an outage whose repair would take longer is given up there and a key frame
asked for. Transport-wide feedback and receiver reports go to the node for the sink as for a
microphone, so the node can choose its layers; in a call opened with video the feedback covers
every packet of the transport that authenticates and carries a transport-wide sequence number,
from the transport's opening, the node's bandwidth probes (on an SSRC of their own) included.

A decoder opens with the first key frame, hardware first: the GPU's decoder when `hello.video`
lists `hardware` for the codec, the stream has one spatial layer, and hardware decoding has not
been disabled for this call, else software. A hardware decoder that fails to open, refuses the
stream, or exports a picture in the wrong surface layout is replaced by software without waiting
for three failures: on a key picture software takes that same picture, and on a non-key picture
the sink asks for a key frame and waits for it (the wrong layout is also remembered on the call's
GPU device, so later sinks of that call start in software); one that fails on three pictures in a
row or takes more than 250 ms over one picture is replaced by software for this sink from the next
key frame (asked for at once), and `video_sink_opened` tells it. A software decoder that fails, or a sink that cannot go on
for any other reason, ends the sink's receiving: `video_sink_failed`. A change of size, from
a layer switch, a resized share or a new key frame of another size, is decoded as it comes,
with no message.

Packets that come before the sidecar has read `add_video_sink` are dropped, so the host writes
it before `ConfigureSink` resumes the sink.

Refused, an error that is not fatal, nothing added, starting with `add_video_sink`: before
`voice_opened` (`add_video_sink before voice_opened`, without `sink`); and with `sink` set: a call
opened with `"video": false` (`add_video_sink: this call receives no video`), a `sink` already
added and not removed (as an audio or a video sink: `add_video_sink: sink 57 is added already`),
a mid, SSRC or RTX SSRC another sink has, a codec refused
above (`add_video_sink: VP8 is not received here`, `add_video_sink: AV1 with spatial layers is not
received here`, `add_video_sink: H265 is not received here`, `add_video_sink: H264 in
packetization-mode 0 is not received here`), a codec `hello.video` has no decoder for
(`add_video_sink: VP9 is not decoded here`), a codec the session did not take from the router
(`add_video_sink: consumer payload type 96 is not a video codec the session took from the
router`), a consumer without RTX (`add_video_sink: consumer has no RTX`), RTP parameters the
session cannot use, a router whose video extension ids do not fit the session's, no GPU device
that opens within 2 s (once an open times out, the call remembers it and refuses later sinks at
once with the same text; a new call tries afresh), a `client` that is not a client id, a `kind` other than the two, a missing
`stream_key` with `"stream"` or one with `"webcam"`. A refusal says only that this sink is not
received here: the host closes the sink at the node and receives that stream, and its sound,
through its own path. No answer.

```json
{"add_video_sink": {"sink": 57, "client": "1204998712233918464", "kind": "stream", "stream_key": "...",
  "rtp_parameters": {"mid": "6",
                     "codecs": [{"mimeType": "video/AV1", "payloadType": 100, "clockRate": 90000, "parameters": {"profile": 0, "level-idx": 13, "tier": 0},
                                 "rtcpFeedback": [{"type": "nack", "parameter": ""}, {"type": "nack", "parameter": "pli"}, {"type": "ccm", "parameter": "fir"},
                                                  {"type": "transport-cc", "parameter": ""}]},
                                {"mimeType": "video/rtx", "payloadType": 101, "clockRate": 90000, "parameters": {"apt": 100}}],
                     "headerExtensions": [...],
                     "encodings": [{"ssrc": 2204811763, "rtx": {"ssrc": 3119920471}, "scalabilityMode": "L1T3"}],
                     "rtcp": {...}}}}
{"add_video_sink": {"sink": 61, "client": "1204998712233918464", "kind": "webcam",
  "rtp_parameters": {"mid": "8", "codecs": [{"mimeType": "video/VP9", "payloadType": 102, ...}, {"mimeType": "video/rtx", "payloadType": 103, ...}],
                     "encodings": [{"ssrc": 991204427, "rtx": {"ssrc": 1550029913}, "scalabilityMode": "L3T3_KEY"}], ...}}}
```

### `remove_sink`

| field | type | |
|---|---|---|
| `sink` | integer 1 to 2^32 - 1 | required; a number outside it is a sink not added |

Stops receiving the sink, of any kind: its counters go and its packets are dropped from now.
An audio sink's stream fades out over 10 ms. A video sink hands out no picture after the request
is read, and its decoder and its surfaces go; a surface the host still holds stays valid for it
until it lets the surface go, and a release for it is no longer needed (see "The frame
channel"). A stream's picture or sound removed undoes their sync group: the other plays on by
its own timing. The host sends it when the node closed the sink (`Closed`), when the source went
or was replaced, after `video_sink_failed`, or when it lets the sink go. A sink not added (or
removed already) is an error that is not fatal with `sink` set. Call only. No answer.

```json
{"remove_sink": {"sink": 41}}
```

### `set_stream`

One person's volume and mute for us, applied to every microphone sink of `client` there is now,
with a 10 ms linear ramp. A stream's sound of that client is not touched: its volume is
`set_sink_audio`'s. Call only.

| field | type | |
|---|---|---|
| `client` | string | required: the client id |
| `gain` | number 0 to 2 | optional: the app's per-user volume (its slider's percent / 100); absent, unchanged |
| `muted` | boolean | optional: absent, unchanged |

It is not kept for sinks added later: `add_sink` carries their own. A client with no sink here
changes nothing and is not an error. A `gain` out of range, or fields that do not parse, refuse
the request, an error that is not fatal. What is played is `gain` times the output volume, or
nothing while muted or deafened; detection for `remote_talking` is before the gain, so a person
turned down or muted is still told. No answer.

```json
{"set_stream": {"client": "1204998712233918464", "gain": 1.5, "muted": false}}
```

### `set_sink_audio`

The volume and mute of one stream's sound, for us (the app's volume per sharer), with a 10 ms
linear ramp. Call only.

| field | type | |
|---|---|---|
| `sink` | integer 1 to 2^32 - 1 | required: a sink added with `"kind": "stream_audio"`; a number outside it is a sink not added |
| `gain` | number 0 to 2 | optional: absent, unchanged |
| `muted` | boolean | optional: absent, unchanged |

What is played is `gain` times the stream bus's gain times the output volume, or nothing while
muted; deafen does not silence it. It changes that sink only. Refused, an error that is not
fatal with `sink` set, nothing changed: a sink not added (`set_sink_audio: sink 57 is not
added`, as `remove_sink` says it), a microphone sink (`set_sink_audio: sink 41 is a microphone`) or
a video sink (`set_sink_audio: sink 57 is a video sink`), a `gain` out of range, fields that do not
parse. No answer.

```json
{"set_sink_audio": {"sink": 58, "gain": 0.5, "muted": false}}
```

### `set_stream_bus`

The gain of the stream bus, which every stream's sound passes through after its own gain and
before the output volume: stream attenuation, which turns watched streams down while someone
talks. When to duck, how far and how fast is the host's (its attenuation settings and the
talking it is told by `remote_talking` and `mic_speaking`); the sidecar moves the gain. Call
only.

| field | type | |
|---|---|---|
| `gain` | number 0 to 1 | required: the bus's gain to reach (1: no attenuation) |
| `ramp_ms` | number 0 to 10000 | required: how long the way there takes |

The gain moves linearly from where it is when the request is read (a ramp under way included)
to `gain` over `ramp_ms`, at least 10 ms. A hold before a release is the host's: it sends the
release when it is due. The bus starts at 1 with `voice_opened`, and keeps its gain whether or
not a stream's sound plays: a stream's sound added later starts at the bus's gain. Microphones
and the monitor do not pass through it. Out of range or fields that do not parse refuse the
request, an error that is not fatal. No answer.

```json
{"set_stream_bus": {"gain": 0.3, "ramp_ms": 150}}
```

### `set_output`

The output volume and deafen. Call only.

| field | type | |
|---|---|---|
| `volume` | number 0 to 2 | optional: a gain on everything played, the monitor included (the app's output volume / 100); absent, unchanged |
| `deafened` | boolean | optional: absent, unchanged |

Changes ramp over 10 ms. The sum of everything played passes a soft limiter (from -3 dBFS), so a
gain above 1 does not clip. Deafened, every microphone sink's stream is silent and microphone
sinks added meanwhile start silent; a stream's sound plays on, as the app plays it while
deafened; the monitor still plays, as Test Mic does; the microphone is not muted by it (a
deafen mutes the microphone in the app, which says so with `set_muted`). The output keeps
running, so the echo reference goes on. Out of range or fields that do not parse refuse the
request, an error that is not fatal. No answer.

```json
{"set_output": {"volume": 0.8, "deafened": false}}
```

### `recv_key`

One sender's key for one epoch, to open its frames. Call only.

| field | type | |
|---|---|---|
| `sender` | string | required: the client id whose frames it opens |
| `format` | integer | required: frame format, 1 |
| `epoch` | integer 0 to 255 | required: the epoch byte of the frame trailer, the epoch number's low 8 bits |
| `key` | string | required: base64 (standard alphabet, padded) of exactly 16 bytes |

Sets `sender`'s key of `epoch`, replacing one held for that sender and epoch. Keys of other
epochs stay, so frames sealed before an epoch change still open. A key is kept whether or not
the sender has a sink, and a sink added later opens with it. The sidecar never removes a key by
itself: a key lives until `recv_key_remove`, and when to retire an epoch is the host's to say.

The host sends, from its encryption group: right after `open_voice`, every key it holds (each
member but itself, each epoch held); at each epoch's entry (a Welcome, an applied Commit, a
group created), that epoch's keys; a member's keys when it joins an epoch.

Refused, an error that is not fatal starting with `recv_key:`, nothing changed: before
`voice_opened`, in a session opened with `"e2ee": null`, a `sender` that is not a client id, an
unknown format, an epoch out of range, a key that is not 16 bytes of base64. No answer.

Keys are never logged, by the sidecar or by the host, and an error never repeats one (see
`error`).

```json
{"recv_key": {"sender": "1204998712233918464", "format": 1, "epoch": 6, "key": "AAECAwQFBgcICQoLDA0ODw=="}}
```

### `recv_key_remove`

Forgets keys: frames they would open are dropped from now (counted as `no_key`). Call only.

| field | type | |
|---|---|---|
| `sender` | string | optional: the client id |
| `epoch` | integer 0 to 255 | optional: the epoch byte |

| given | removed |
|---|---|
| `sender` and `epoch` | that sender's key of that epoch |
| `sender` only | every key of that sender |
| `epoch` only | that epoch's key of every sender |
| neither | every key |

A key not held is not an error. The host sends `{"epoch": n}` when its group retires an epoch
(10 s after the Execute that replaced it) or evicts one, and `{}` when it leaves the group (a
leave, a move, another group). Fields that do not parse refuse the request, an error that is
not fatal. No answer.

```json
{"recv_key_remove": {"epoch": 5}}
{"recv_key_remove": {"sender": "1204998712233918464"}}
{"recv_key_remove": {}}
```

### `restart_ice`

Restarts ICE on one of the two transports with the node's new credentials, from its
`IceRestarted` answer to `RestartIce`, for a path that died while the signalling lives. DTLS,
the sealing, the sinks and the keys stay; packets flow again once ICE connects. Call only.

| field | type | |
|---|---|---|
| `transport` | string | required: `"send"` (the microphone's transport, after `profile_set` the new one) or `"receive"` |
| `ice_parameters` | object | required: `IceRestarted`'s `ice_parameters`, untouched (`usernameFragment`, `password`, `iceLite`) |

It ends in one `ice_restart` message for that transport: `connected`, or `failed` when not
connected within 10 s, or `superseded` when another `restart_ice` for the same transport came
first. Harmless while the path is up. Refused, an error that is not fatal starting with
`restart_ice`: before `voice_opened`, a transport other than the two, `ice_parameters` without
`usernameFragment` or `password`, or saying the node is not ICE-lite. No answer.

```json
{"restart_ice": {"transport": "receive", "ice_parameters": {"usernameFragment": "q3x...", "password": "e9f...", "iceLite": true}}}
```

### `open_voice_preview`

Runs the microphone and its chain with no call: the settings' meter and Test Mic out of a call.
No transport is opened and nothing is sent. Answered with `voice_preview_opened`. Allowed once,
after `hello`, in a process with no session.

| field | type | |
|---|---|---|
| `input` | object | required: `device`, as in `open_voice` |
| `output` | object | optional, `{"device": "default"}` when absent: where the monitor plays |
| `settings` | object | required: as `open_voice.settings` |
| `opus` | string | optional, `"speech"` when absent: the profile the chain is set up for, as `send.opus` (one channel or two, the stages applied). Another profile is another preview: the host closes this one and opens one |
| `monitor` | boolean | optional, `false` when absent: as `set_monitor` |

The input opens as in `open_voice` (a device that is not there opens the default, one that
cannot be opened is `null` and tried again, one still opening after about a second is `null`
and told by `mic_device` once open); `mic_level` and `mic_speaking` come from now on.
The output opens with the first monitor and stays open until the process ends; the monitor
plays at a gain of 1. Echo cancellation has a reference only from what the monitor plays
(`"own"`) or the output device (`"loopback"`, while the output is open).

Failing is fatal, as for `open_voice`: fields that do not parse, a value a `hello.voice` list
does not have, a number out of range, a sidecar without voice. A device that cannot be opened is
not. A second `open_voice_preview`, or one after `voice_opened`, is an error that is not fatal.

```json
{"open_voice_preview": {"input": {"device": "default"},
  "settings": {"echo_cancellation": false, "echo_reference": "own", "noise_suppression": "rnnoise",
               "gain_control": false, "gate": true, "gate_threshold": 15}}}
```

### `set_monitor`

Test Mic: the processed microphone, after the gate, played on the output. In a preview and in a
call.

| field | type | |
|---|---|---|
| `on` | boolean | required |

In a preview it plays at a gain of 1, the output opening with the first `on` (`speaker_device`
follows). In a call it is one more stream of the mixer: the output volume applies, deafen does
not, and nothing is sent while it is on, whatever `muted` says (the app pauses its microphone
for Test Mic); off, sending follows `muted` again. `mic_speaking` goes on either way: whether to
signal speaking during Test Mic is the host's. Fading in and out over 10 ms. No answer.

```json
{"set_monitor": {"on": true}}
```

### `test_fail_video`

A test hook, under `--test-hooks` only, as `test_drop_media` is in a share: makes part of a video
sink fail, so that the host's fallback can be run without a broken decoder. Call only.

| field | type | |
|---|---|---|
| `sink` | integer | required: a video sink added and not failed |
| `part` | string | required: `"hardware"`: the sink's hardware decoder is taken as failed at its next picture, and software takes the sink over from the next key frame (asked for at once), as for a hardware decoder that fails by itself (`video_sink_opened` with `"hardware": false` follows); nothing happens to a sink already in software. `"sink"`: the sink fails, `video_sink_failed` with `"reason": "internal"` within a second, with or without pictures coming |

Refused, an error that is not fatal: without `--test-hooks` (`test_fail_video is refused without
--test-hooks`), before `voice_opened`, a sink that is not a video sink here (`test_fail_video:
sink 58 is not a video sink`) or failed already, fields that do not parse. No answer.

```json
{"test_fail_video": {"sink": 57, "part": "hardware"}}
```

## Voice: sidecar to host

### `voice_opened`

The answer to `open_voice`. The parameters are for the host to forward to the node untouched.

| field | |
|---|---|
| `send` | `dtls_parameters`: for `ConnectTransport` of the send transport, `{"role": "client", "fingerprints": [{"algorithm": "sha-256", "value": "AB:..."}]}`. `rtp_parameters`: for `CreateSource` of the Microphone: mid `"0"`, the router's Opus (`channels` 2, `minptime` 10, `useinbandfec` 1, `sprop-stereo` 1 with `"hifi"` and 0 with `"speech"`, `usedtx` 1 with `"speech"` and 0 with `"hifi"`, `ptime` 20, `transport-cc` feedback when the router has it), the header extensions it sends, one encoding with a random SSRC and the profile's bitrate as `maxBitrate`, and a random CNAME (20 letters and digits) |
| `receive` | `dtls_parameters`: for `ConnectTransport` of the receive transport, of the same shape |
| `input` | the input device open: `{"id", "name"}` as `devices` names it, or `null` when none is open yet: none could be opened, or it was still opening about a second after the request (the sidecar keeps trying, and `mic_device` tells it once open) |
| `output` | the output device open, of the same shape, or `null` |

```json
{"voice_opened": {
  "send": {"dtls_parameters": {"role": "client", "fingerprints": [{"algorithm": "sha-256", "value": "3F:...:9A"}]},
           "rtp_parameters": {"mid": "0", "codecs": [{"mimeType": "audio/opus", "payloadType": 100, "clockRate": 48000, "channels": 2,
                                                      "parameters": {"minptime": 10, "useinbandfec": 1, "sprop-stereo": 0, "usedtx": 1, "ptime": 20},
                                                      "rtcpFeedback": [{"type": "transport-cc"}]}],
                              "headerExtensions": [...], "encodings": [{"ssrc": 1857622013, "maxBitrate": 96000}],
                              "rtcp": {"cname": "Rk2...", "reducedSize": true}}},
  "receive": {"dtls_parameters": {"role": "client", "fingerprints": [{"algorithm": "sha-256", "value": "51:...:0C"}]}},
  "input": {"id": "alsa_input.pci-0000_0c_00.4.analog-stereo", "name": "Starship/Matisse HD Audio Controller Analog Stereo"},
  "output": {"id": "alsa_output.pci-0000_0c_00.4.analog-stereo", "name": "Starship/Matisse HD Audio Controller Analog Stereo"},
  "t_ms": 41.3}}
```

### `voice_preview_opened`

The answer to `open_voice_preview`.

| field | |
|---|---|
| `input` | as in `voice_opened` |
| `output` | as in `voice_opened`; `null` unless the request asked for the monitor |

```json
{"voice_preview_opened": {"input": {"id": "alsa_input.pci-0000_0c_00.4.analog-stereo", "name": "..."}, "output": null, "t_ms": 12.8}}
```

### `devices` and `devices_changed`

`devices` answers the request of that name (one name for the request and its answer, as both
mean the lists); `devices_changed` is the same message, sent when either list changed after the
first `devices`.

| field | |
|---|---|
| `inputs` | the inputs, sorted by name then id: `{"id": string, "name": string, "default": boolean}`. `default` is the OS's default input (Linux: PipeWire's `default.audio.source`; Windows: the console default), on at most one |
| `outputs` | the outputs, the same way |

`name` is the OS's label (PipeWire's `node.description`; Windows' friendly name).

```json
{"devices": {"inputs": [{"id": "alsa_input.usb-Blue_Yeti-00.analog-stereo", "name": "Yeti Stereo Microphone", "default": false},
                        {"id": "alsa_input.pci-0000_0c_00.4.analog-stereo", "name": "Starship/Matisse HD Audio Controller Analog Stereo", "default": true}],
             "outputs": [...], "t_ms": 230.4}}
{"devices_changed": {"inputs": [...], "outputs": [...], "t_ms": 51230.9}}
```

### `mic_level`

The chain's readings, every 40 ms while the input is open (none while it is lost), in a preview
and in a call, muted or not: the settings' meter and its gate marker.

| field | |
|---|---|
| `level` | the smoothed speech-band level at the gate's input (after echo cancellation, noise suppression and gain control), on the speech-level scale, held to 0 to 100: what the gate compares with its threshold, the meter's reading |
| `gate_open` | whether the gate is open; `true` while the gate is off |
| `gate_gain` | the gate's gain now, 0 to 1 (it ramps); 1 while the gate is off |
| `threshold` | the gate's threshold in force, as `settings.gate_threshold` |
| `input_dbfs` | the mean power over the last 40 ms as captured, dBFS; `null` for digital silence |
| `output_dbfs` | the same after the chain and the gate, what is sent (or would be while muted); `null` for digital silence |

With `"hifi"` the readings are of both channels together.

```json
{"mic_level": {"level": 41.7, "gate_open": true, "gate_gain": 1.0, "threshold": 15, "input_dbfs": -38.2, "output_dbfs": -40.9, "t_ms": 5120.0}}
```

### `mic_speaking`

The chain's two decisions on its output, made every 40 ms, sent when either changes, with both.
Both start `false`: no message comes until one turns on. Muted or not, monitor or not. When the
input is lost (`mic_device` `"lost"`) both go `false` at once, sent if either was on, and the
next device's decisions start from `false`.

| field | |
|---|---|
| `sound` | sound on the microphone: on from a wide-band reading of -14.5 on the speech-level scale carried on below 0 (-68 dBFS, under the meter's zero), held 250 ms, as the app decides it. For the person's own ring and `SetSpeaking` (the host masks it while muted or during Test Mic) |
| `talking` | talking, relative to the noise floor (on at the floor plus 10 and at least 12 on the speech-level scale, off 3 below that after 250 ms), as the app decides it. For talking while muted, auto-idle and attenuation "when I speak" |

```json
{"mic_speaking": {"sound": true, "talking": true, "t_ms": 6201.4}}
```

### `mic_device` and `speaker_device`

The input's (`mic_device`) or the output's (`speaker_device`) device in use changed.

| field | |
|---|---|
| `state` | `"open"`: capturing from (playing on) the device named. `"lost"`: no device of that side is open now, and the sidecar is trying to open one again (at once when the device list changes, and otherwise after 250 ms, doubling up to 8 s) |
| `id`, `name` | the device open (`"open"`), or the one lost (`"lost"`), as `devices` names it; `null` when not known |

Sent: when the device in use is lost; when a side opens again, on whichever device (the default
while the chosen one is missing, the chosen one once it is listed again); once for each side a
`set_devices` names; when a side the answer (`voice_opened`, `voice_preview_opened`) said `null`
for opens; when the monitor first opens the output in a preview; with `"default"` in
use, when the OS's default changes (the `id` and `name` are the new default's); when
`set_profile` reopens the input. A chosen device that is lost is followed by `"open"` on the
default within 1 s when there is one; the chosen device, listed again, is taken back within 1 s
with a single `"open"`. While the input is lost, nothing is captured, sent or measured; while
the output is lost, the others' packets are dropped and nothing plays. A lost device is never
fatal.

```json
{"mic_device": {"state": "lost", "id": "alsa_input.usb-Blue_Yeti-00.analog-stereo", "name": "Yeti Stereo Microphone", "t_ms": 90122.1}}
{"speaker_device": {"state": "open", "id": "alsa_output.pci-0000_0c_00.4.analog-stereo", "name": "...", "t_ms": 90410.6}}
```

### `remote_talking`

Whether another person is talking, from their decoded voice before their gain: a person turned
down or muted for us is still told, and deciding whether that counts is the host's. Decided
every 40 ms on each microphone sink's stream as the app decides its own `talking` (relative to
the noise floor, at least 12 on the speech-level scale, 3 of hysteresis, 250 ms hold), and sent
when a client's value changes. A client is talking while any of its microphone sinks is; the
sound of its stream never counts. All start `false`. When a client's last microphone sink is
removed while it was talking, `talking: false` is sent. While the output does not
play (its device lost, or while `set_devices` moves it) nobody is talking: each client talking
when it stopped is sent `talking: false` then, and is decided afresh once it plays again. The
stop is looked for every 20 ms, so an output moved and playing again within that is not told
and its talkers stay as they were. For stream attenuation "when others speak".

| field | |
|---|---|
| `client` | the client id |
| `talking` | boolean |

```json
{"remote_talking": {"client": "1204998712233918464", "talking": true, "t_ms": 7340.0}}
```

### `video_sink_opened`

A video sink's pictures are being decoded: sent when its first picture has been decoded, and
again each time another decoder takes the sink over (a hardware decoder replaced by software).
What it says is what decoded that picture, not what was tried. For the Debug Information
overlay and the log; the host needs to do nothing.

| field | |
|---|---|
| `sink` | as `add_video_sink` gave it |
| `codec` | the stream's codec, `"H264"`, `"H264High"`, `"VP9"` or `"AV1"` |
| `decoder` | the decoder: FFmpeg's decoder's name, and the hardware API in brackets when the GPU decodes (`"h264 (vaapi)"`, `"vp9 (d3d11va)"`, `"vp9"`, `"libdav1d"`) |
| `hardware` | `true` when the GPU decodes, `false` in software |

```json
{"video_sink_opened": {"sink": 57, "codec": "AV1", "decoder": "av1 (vaapi)", "hardware": true, "t_ms": 15231.8}}
{"video_sink_opened": {"sink": 57, "codec": "AV1", "decoder": "libdav1d", "hardware": false, "t_ms": 48810.2}}
```

### `video_sink_failed`

A video sink cannot go on: it hands out no more pictures, its packets are dropped and its
counters stay as they were, until the host removes it. Comes at most once per sink, within 1 s
of the failure. The host receives that stream through its own path, its sound with it, closes
the sink (and the stream's sound's sink) at the node and sends `remove_sink`. Not fatal: the
voices and every other sink go on.

| field | |
|---|---|
| `sink` | as `add_video_sink` gave it |
| `reason` | `"decoder"`: no decoder here can decode the stream any more (software failed, after hardware or on its own). `"stream"`: what comes is not what the sink's codec says, or not what is received here (spatial layers in AV1, another profile, a picture wider or taller than 8192 or over 8192 x 4320 pixels). `"surfaces"`: no GPU surface can be made or handed out for it (the GPU device lost, out of memory). `"internal"`: a thread of the sink ended. Every reason asks the same of the host; it tells what to look into |
| `message` | what went wrong, from the part that failed |

```json
{"video_sink_failed": {"sink": 57, "reason": "decoder", "message": "libdav1d: decode: Invalid data found when processing input", "t_ms": 61230.4}}
```

### `profile_set`

The answer to `set_profile`: the new microphone session, for the host to forward to the node
untouched.

| field | |
|---|---|
| `opus` | the profile, as `set_profile` named it |
| `dtls_parameters` | for `ConnectTransport` of the new send transport |
| `rtp_parameters` | for `CreateSource` of the Microphone with `replaces`, of the shape `voice_opened.send.rtp_parameters` has, for the new profile, with a new SSRC and CNAME (mid `"0"` of the new transport) |

```json
{"profile_set": {"opus": "hifi", "dtls_parameters": {...},
  "rtp_parameters": {"mid": "0", "codecs": [{"mimeType": "audio/opus", "payloadType": 100, "clockRate": 48000, "channels": 2,
                                             "parameters": {"minptime": 10, "useinbandfec": 1, "sprop-stereo": 1, "usedtx": 0, "ptime": 20}, ...}],
                     "encodings": [{"ssrc": 772001934, "maxBitrate": 128000}], ...},
  "t_ms": 300512.2}}
```

### `ice_restart`

How a `restart_ice` ended.

| field | |
|---|---|
| `transport` | `"send"` or `"receive"` |
| `outcome` | `"connected"`: the path is connected again. `"failed"`: not connected within 10 s; the transport goes on as it is, and a fresh session is the host's choice. `"superseded"`: a newer `restart_ice` for that transport replaced it |
| `reason` | with `"failed"` only: why, as a string |

```json
{"ice_restart": {"transport": "receive", "outcome": "connected", "t_ms": 212330.5}}
{"ice_restart": {"transport": "send", "outcome": "failed", "reason": "not connected within 10 s", "t_ms": 222350.1}}
```

### `ice_state` and `connected` in a voice process

As in a share, with one more field, `transport`: `"send"` or `"receive"`, the transport they are
about. Each transport has its own: `connected` comes once per transport (and once more after a
`profile_set`, for the new send transport); `ice_state` with each change of either.

```json
{"ice_state": {"state": "disconnected", "transport": "receive", "t_ms": 204113.0}}
{"connected": {"transport": "send", "t_ms": 58.2}}
```

### `stats` in a voice process

Once a second from `voice_opened` or `voice_preview_opened` on, whatever the transports do.
Counters are totals unless said.

| field | |
|---|---|
| `ms_since_open` | since `open_voice` (or `open_voice_preview`) was read |
| `capture` | the input: `overruns`, 10 ms blocks the capture delivered that were dropped because the chain was behind; `reopens`, times the input was opened again (lost, `set_devices`, a profile change, back to the chosen device) |
| `chain` | `erle_db`: how much the echo canceller takes out, dB (echo return loss enhancement), `null` while echo cancellation is off or has no estimate; `drift_ppm`: the output's clock against the input's, ppm, `null` without a reference |
| `mic` | `null` in a preview and until the send transport first connected. Then the sending session's counters as it reports them once a second, from its `start` on (after a `profile_set`, the new session's, from 0), see below |
| `receive` | `null` in a preview and until the receive transport first connected. Then `ms_since_open`, `dtls_version`, `sinks`: every audio sink (microphones and streams' sound) added and not removed, in the order added, and `video_sinks`: every video sink added and not removed, in the order added (`[]` in a call opened with `"video": false`), see below |
| `speaker` | `null` while no output is open. `lead_ms`: from the mixer's pull to when its first frame reaches the device, as the OS states it, mean over the last second (`null` without a pull in it); `underruns`: times a stream ran dry in speech since the output opened, every stream's, removed ones included |

`mic`:

| field | |
|---|---|
| `opus` | the profile of the session sending, `"speech"` or `"hifi"` |
| `muted` | whether nothing is sent now because of `set_muted` or the monitor |
| `ms_since_open`, `dtls_version` | of the session |
| `paused` | `false`: the session is never paused (mute keeps it running) |
| `frames_encoded` | packets the encoder made |
| `frames_sent` | packets handed to the transport; of those `dtx_frames_sent`, the encoder's DTX packets, and `voice_frames_sent`, the ones flagged as voice |
| `frames_skipped_dtx` | DTX packets not sent: the second and later of a silence |
| `frames_dropped_capture` | packets made while the session was too far behind to take them |
| `frames_dropped_stale` | packets not encoded because they were finished too long after their capture |
| `frames_dropped_encryption` | never sent in the clear |
| `packets_sent`, `bytes_sent` | RTP packets on the socket and their bytes, headers included |
| `bitrate_bps` | those bytes since the last `stats` |
| `encoder_bitrate_bps` | what the encoder is set to |
| `loss_fraction`, `packets_lost`, `jitter_ms`, `rtt_ms` | from the node's receiver reports: the fraction lost in the last one, the packets lost in all, the interarrival jitter, the round trip. `null` before the first |
| `capture_delay_ms_median`, `encode_ms_median` | since the last `stats`: from a packet's capture to the encoder, and its encode time; `null` without packets |

Each of `receive.sinks`:

| field | |
|---|---|
| `sink`, `client`, `kind` | as `add_sink` gave them |
| `stream_key` | as `add_sink` gave it, `null` for a microphone |
| `packets`, `bytes` | RTP packets that came, duplicates left out, and their payload bytes |
| `loss_fraction` | of the last receiver report sent for the sink; `null` before the first |
| `nacks` | NACKs sent for it; always 0 when the consumer's `rtcpFeedback` has no plain `nack` (the node's Opus consumers have none) |
| `decrypt_drops` | packets dropped because they did not open, by reason: `no_key` (no key of the sender for the frame's epoch), `auth` (another key, another source, or a changed frame), `replay` (a counter seen already or older than the window), `no_trailer` (sent in the clear or cut short), `malformed` |
| `lost` | frames whose packet had not come by their play time; of those `fec_recovered`, rebuilt from in-band FEC |
| `concealed_ms` | audio made up for lost or late packets |
| `delay_ms`, `target_delay_ms` | the jitter buffer's delay as of the last frame played, and what it aims for, without the output's latency (what reaches the ear is this plus `speaker.lead_ms`); a stream's sound held to its picture included |
| `jitter_ms` | the packets' lateness the buffer sizes itself on |
| `underruns` | times the stream ran dry in speech |
| `sync_hold_ms` | a stream's sound only: how much of `target_delay_ms` is there to hold it to its picture, as of the last frame played; `null` while it is in no sync group or has no capture times yet, and for a microphone (the voices are never held) |

The playout's figures (`lost` to `sync_hold_ms`) are 0 (`sync_hold_ms` `null`) until the stream
first played.

Each of `receive.video_sinks`:

| field | |
|---|---|
| `sink`, `client`, `kind` | as `add_video_sink` gave them |
| `stream_key` | as `add_video_sink` gave it, `null` for a webcam |
| `codec` | as `video_sink_opened` names it; the sink's codec from its RTP parameters before the first picture |
| `decoder`, `hardware` | as the last `video_sink_opened` said; `null` before it |
| `failed` | `false`, or the `reason` of the sink's `video_sink_failed` |
| `width`, `height` | the visible size of the last picture handed out; `null` before the first |
| `packets`, `bytes` | RTP packets that came, duplicates and retransmissions counted once, and their payload bytes |
| `bitrate_bps` | those bytes since the last `stats` |
| `packets_lost` | packets that never came, after NACKs, within their repair window |
| `loss_fraction` | of the last receiver report sent for the sink; `null` before the first |
| `nacks` | NACKs sent for it |
| `plis` | key frames asked for (PLI) |
| `key_frames` | key frames received and opened |
| `decrypt_drops` | frames (each spatial layer's frame on its own) dropped because they did not open, by the reasons of `receive.sinks` |
| `frames_received` | pictures whose packets all came and whose frames all opened, handed on toward the decoder (into its queue or the sink's backlog before it); not those dropped as `behind` (queue and backlog full), nor those held back while the sink waits for a key picture |
| `frames_decoded` | pictures decoded |
| `frames_presented` | pictures handed to the frame channel at their presentation time; one the channel then could not take (no channel, or the window behind) is counted here and goes back at once |
| `frames_dropped` | pictures that were not handed out, by reason: `incomplete` (packets missing after their repair window, or waiting for a key frame after such a picture), `behind` (the decoder was too far behind to take them), `decode` (the decoder failed on them), `late` (decoded, and a newer picture was due before them, or before the sink's hand-out spacing after the last had passed), `no_surface` (decoded, and all 24 of the sink's surfaces were out, held by the presenter or the host) |
| `received_fps`, `decoded_fps`, `presented_fps` | pictures received, decoded and handed out since the last `stats`, per second |
| `jitter_ms` | the pictures' lateness the sink's own timing sizes itself on; pictures catching up after 250 ms or more without one arriving are left out |
| `buffer_delay_ms` | mean over the pictures handed out since the last `stats`: from the arrival of a picture's first packet to its being handed out, less its decode time; `null` without pictures |
| `decode_ms_median`, `decode_ms_max` | decode time per picture since the last `stats`, an upload into a surface included; `null` without pictures |
| `sync_offset_ms` | median since the last `stats` of the sync offset against the audio (the audio output's latency included): for a stream, how much later a picture was handed out than the moment its sound is heard for its capture instant (without display latency on the picture side); for a webcam, the picture's estimated screen time (hand-out plus 33 ms, an estimate for a 60 Hz display) minus the moment its owner's voice is heard for its capture instant; `null` with no sound to follow or no capture times |
| `surfaces_held` | the sink's surfaces handed out and not released by the host, now (of the sink's 24 surfaces shared with the presenter) |

Counters are totals since `add_video_sink`. A sink paused at the node counts nothing while it is
paused. The request loop waits at most 250 ms for the presenter thread on each `stats` tick (and
on `remove_sink` and `close`); if the presenter does not answer in time, each live sink's row is
written without the presenter's part for that tick (`width`, `height`, `buffer_delay_ms` and
`sync_offset_ms` are `null`, `frames_presented`, `presented_fps` and `jitter_ms` are `0`, and
`frames_dropped.late` counts only pictures dropped before the presenter).

```json
{"stats": {"ms_since_open": 12004,
  "capture": {"overruns": 0, "reopens": 0},
  "chain": {"erle_db": null, "drift_ppm": null},
  "mic": {"opus": "speech", "muted": false, "ms_since_open": 11950, "dtls_version": "DTLS1_2", "paused": false,
          "frames_encoded": 597, "frames_sent": 402, "dtx_frames_sent": 6, "voice_frames_sent": 390, "frames_skipped_dtx": 195,
          "frames_dropped_capture": 0, "frames_dropped_stale": 0, "frames_dropped_encryption": 0,
          "packets_sent": 402, "bytes_sent": 61230, "bitrate_bps": 41120, "encoder_bitrate_bps": 96000,
          "loss_fraction": 0.0, "packets_lost": 0, "jitter_ms": 1.2, "rtt_ms": 18.4,
          "capture_delay_ms_median": 21.3, "encode_ms_median": 0.21},
  "receive": {"ms_since_open": 11960, "dtls_version": "DTLS1_2",
              "sinks": [{"sink": 41, "client": "1204998712233918464", "kind": "microphone", "stream_key": null,
                         "packets": 598, "bytes": 71811, "loss_fraction": 0.0, "nacks": 0,
                         "decrypt_drops": {"no_key": 0, "auth": 0, "replay": 0, "no_trailer": 0, "malformed": 0},
                         "lost": 1, "fec_recovered": 1, "concealed_ms": 0.0, "delay_ms": 42.0, "target_delay_ms": 40.0,
                         "jitter_ms": 3.1, "underruns": 0, "sync_hold_ms": null}],
              "video_sinks": [{"sink": 57, "client": "1204998712233918464", "kind": "stream", "stream_key": "...",
                               "codec": "AV1", "decoder": "av1 (vaapi)", "hardware": true, "failed": false, "width": 1920, "height": 1080,
                               "packets": 52811, "bytes": 61022310, "bitrate_bps": 5120334, "packets_lost": 0, "loss_fraction": 0.0,
                               "nacks": 2, "plis": 1, "key_frames": 1,
                               "decrypt_drops": {"no_key": 0, "auth": 0, "replay": 0, "no_trailer": 0, "malformed": 0},
                               "frames_received": 598, "frames_decoded": 598, "frames_presented": 597,
                               "frames_dropped": {"incomplete": 0, "behind": 0, "decode": 0, "late": 1, "no_surface": 0},
                               "received_fps": 60.0, "decoded_fps": 60.0, "presented_fps": 60.0, "jitter_ms": 4.2,
                               "buffer_delay_ms": 21.7, "decode_ms_median": 2.1, "decode_ms_max": 3.8, "sync_offset_ms": 3.0,
                               "surfaces_held": 2}]},
  "speaker": {"lead_ms": 10.7, "underruns": 0},
  "t_ms": 12045.2}}
```

### `error` and `closed` in a voice process

`error` as in a share, with `sink` on errors about one sink. Not fatal: every refused request
(see "Order, answers and errors"), a request of a share, a second `open_voice` or
`open_voice_preview`, a key, sink or device request that does not fit. Devices that cannot be
opened or are lost are `mic_device` and `speaker_device`, never an `error`; a video sink that
cannot go on is `video_sink_failed`, never an `error`. Fatal: a protocol other than 1, a failed
`open_voice` or `open_voice_preview`, `open_voice` in a sidecar without voice, a microphone or
receive session that fails after it opened (its source included), a thread of the sidecar that
ends without closing (a video sink's own threads excepted: their end is `video_sink_failed`).

`closed`: `close`, `end_of_input`, `error` and `disconnected` (the send or the receive
transport stopped by itself), with the exit statuses of a share.

```json
{"error": {"message": "add_sink: sink 41 has mid 3 or SSRC 30419112 already", "fatal": false, "sink": 41, "t_ms": 8120.6}}
{"error": {"message": "recv_key: key is not base64", "fatal": false, "t_ms": 8122.0}}
{"error": {"message": "open_voice: missing field `gate_threshold`", "fatal": true, "t_ms": 0.4}}
{"error": {"message": "add_video_sink: VP8 is not received here", "fatal": false, "sink": 61, "t_ms": 9310.2}}
{"error": {"message": "set_sink_audio: sink 41 is a microphone", "fatal": false, "sink": 41, "t_ms": 9402.7}}
```

## The frame channel

The transport of pictures from a voice process to the Electron host. It exists because Electron
shows a picture by importing a GPU surface another process made; a host that presents pictures
in the engine's own process (a native UI) takes the same surfaces there and does not use this
channel.

The channel ends in the renderer process of the window that shows the pictures, never in the
Electron main process: the window's preload receives each picture's handles, imports them as
textures and hands the page the pictures (on Linux through the host's frame bridge, a native
module; on Windows with Node's own pipes). The main process only sets the channel up: it tells
the window the pid of its voice process and tells the voice process where to connect. The
windows that use the channel run with `sandbox: false`, so their renderer process can load the
bridge and, on Linux, shares the network and pid namespaces of the main process and the voice
process: the channel's socket lives in the network namespace, and its peer check compares pids.
One channel per window; a pop-out shares its opener's renderer process, and with it the
opener's channel.

### What holds

- A voice process opened with `"video": true` hands out every picture of its video sinks on the
  frame channel, and nowhere else: never on stdout, which is written by the loop that serves the
  voice's requests, so a host slow to take pictures would hold up the voice.
- Every picture is a GPU surface, named by handles the window's process can import: on Linux
  the DMA-BUF planes of the surface, on Windows a shared NT handle of a D3D11 texture. A hardware
  decoder's picture is handed out as the decoder made it (on Windows after one copy on the GPU
  into a texture that can be shared); a software decoder's picture is uploaded into a surface of
  the same kind first. No picture is ever handed out as pixels in memory.
- A picture is handed out at its presentation time (see "Sync"), within 2 ms. The host shows
  each picture as soon as it has it, the newest at the next frame it composites, and keeps no
  timing of its own.
- The channel never blocks the sidecar: a host that falls behind loses pictures, never voice.

### Setting the channel up (Linux)

1. The window listens on an abstract Unix socket of type `SOCK_SEQPACKET` named `pylon-frames-`
   and 32 lowercase hex digits from the kernel's random source (an abstract name has no file and
   goes with its socket).
2. The host writes `frame_channel` with that name to the window's voice process. The Electron
   main process writes it only to the voice process it started for the window that asks, with
   that window's name, so a window can bring no other process's pictures to itself.
3. The voice process connects. The window takes the connection only from its voice process: the
   peer's pid as the kernel recorded it at the connect (`SO_PEERCRED`) must be the pid the window
   was given; any other peer is closed at once and the window goes on listening. Once its voice
   process is connected the window stops listening: a channel has one peer.

### `frame_channel`

Host to sidecar: connect to the window's channel.

| field | type | |
|---|---|---|
| `name` | string | required: on Linux the abstract socket name the window listens on, without the leading zero byte, 1 to 107 printable ASCII characters; on Windows the pipe's name (see "Windows") |
| `secret` | string | Windows only, required there: 32 lowercase hex digits the main process made for this channel and gave the window and the voice process only (see "Windows"). Absent on Linux, where the socket's credentials check the peer |

Only in a sidecar built with the `video` feature, after `hello` (before it: `hello must come
first`). Connected: no answer; the window learns it on its own end. Where the sidecar hands no
picture out (Windows until its transport is in, see "Windows"; `hello` then has no `video`) every
`frame_channel` is refused, an error that is not fatal: `frame_channel: pictures are not handed
out on this system`. Refused otherwise, an error that is not fatal, the channel there was kept: a
body other than the system's (on Linux one `name`, a `secret` included: `frame_channel: the body
is {"name": <the host's socket name>}`; on Windows `name` and `secret`: `frame_channel: the body
is {"name": <the window's pipe name>, "secret": <32 lowercase hex digits>}`), a name that is not one
(`frame_channel: not a frame channel name`), a name nobody listens on, or a listener whose accept
queue does not take the connection within 500 ms (`frame_channel: ` and the system's reason). A `frame_channel` that connects replaces the channel there was, which ends
(see "When a channel ends").

```json
{"frame_channel": {"name": "pylon-frames-5f0c3a9e11d24b7c8a60f3e2d9b41c07"}}
```

### Messages

One message on the socket is one JSON object (UTF-8) of at most 4096 bytes; the socket keeps
the messages' boundaries, so there is no other framing.

From the sidecar, only pictures: `{"picture": {...}}`, with the picture's descriptors beside it
as `SCM_RIGHTS`, one per plane, in plane order (two planes of one buffer come as two
descriptors). From the host, only releases: `{"release": {"frame": <id>}}`, or
`{"release": {"frames": [<id>, ...]}}` for several at once. Any other message is logged and
ignored, and descriptors sent to the sidecar are closed unread.

A picture carries:

| field | |
|---|---|
| `sink` | the video sink, as `add_video_sink` gave it |
| `frame` | the picture's id: an integer, increasing in the process, never used twice. The release names it |
| `width`, `height` | the surface's size (its coded size) |
| `visible` | `{"x", "y", "width", "height"}`: the part of the surface that is the picture (a 1080-line H264 picture is coded 1088 lines high) |
| `format` | `"nv12"`: 8-bit 4:2:0, two planes, the luma and then the interleaved chroma at half the size |
| `color_space` | `{"primaries", "transfer", "matrix", "full_range"}`: the first three as the code points of ITU-T H.273 (1 is BT.709, 2 unspecified, 6 BT.601 525-line), as the stream's bitstream states them, 2 where it states none; `full_range` a boolean, `false` when the stream states none |
| `timestamp_us` | the presentation time, in microseconds since the sidecar started (the clock of `t_ms`), increasing within a sink |
| `handle` | Linux: `{"modifier": "0x" and 16 hex digits, "planes": [{"offset", "stride", "size"}, ...]}`, one plane object per descriptor, in the same order. Windows: `{"nt_handle": <the handle's value in the window's process>}` |
| `test` | only from the synthetic picture source (below) |

```json
{"picture": {"sink": 57, "frame": 812, "width": 1920, "height": 1088,
  "visible": {"x": 0, "y": 0, "width": 1920, "height": 1080}, "format": "nv12",
  "color_space": {"primaries": 1, "transfer": 1, "matrix": 1, "full_range": false},
  "timestamp_us": 41730215,
  "handle": {"modifier": "0x0000000000000000",
             "planes": [{"offset": 0, "stride": 2048, "size": 2228224},
                        {"offset": 2228224, "stride": 2048, "size": 1114112}]}}}
{"release": {"frame": 812}}
{"release": {"frames": [813, 814]}}
```

### The layout and the visible size

On Linux every picture on this channel is LINEAR: `modifier` `0x0000000000000000`. Chromium
imports an NV12 DMA-BUF through GBM and samples its two planes as separate images; with the
tiled layouts AMD's radeonsi driver gives NV12 surfaces, the chroma plane is then read from the
wrong places (the brightness of the picture is right, its colour wrong), and with LINEAR it is
right. The voice process has its hardware decoders write LINEAR surfaces themselves, so the
layout costs no copy. The host imports each picture with the modifier the picture states.

`width` and `height` are the surface's coded size, `visible` the picture in it. A host whose
import takes the coded size as the picture's own size (Electron's does: a 1080-line picture coded
1088 lines high would show its coded lines, stretched) gives the import the visible rectangle's
extent, `visible.x + visible.width` by `visible.y + visible.height`, as the coded size, and the
planes' offsets and strides as they are: the lines below the picture are then never shown.

### Handles and release

- On Linux every descriptor the host receives is its own: it closes each once it has imported the
  picture (an import holds duplicates of its own) or once it drops the picture without
  importing it. A surface's handles come with every picture that uses it; the host keeps no
  import from one picture to the next.
- The host returns each picture exactly once, by its `frame`, when every use of it is over (in
  Electron: when the imported texture's release callback has come, every `VideoFrame` made from
  it closed and the GPU done with it), not before. A picture the host cannot take as it comes
  (behind, or its page going) has its descriptors closed and is released at once.
- Until its release the sidecar never writes into that surface. Each sink has its own pool of
  surfaces: what its decoder keeps for reference, and 24 more shared by the presenter and the
  host. The host may hold any of those 24 (ordinary running holds 1 to 3); a decoded picture is
  dropped (`frames_dropped.no_surface`) only when all 24 are out, until a release or presentation
  frees one. `surfaces_held` in `stats` tells how many the host holds.
- A release of a picture the channel does not hold (unknown, released already, of a sink
  removed, carried by an earlier channel) is ignored.
- After `remove_sink`, after `video_sink_failed` and at `close`, the sidecar waits for no
  release of that sink's pictures. A surface the host still holds stays valid for it: the
  memory lives as long as any process holds a handle to it.
- The sidecar sends without waiting: a picture that finds the socket's buffer full (the host is
  behind) is dropped, and its surface is the sink's again at once.

### When a channel ends

A channel ends when the window closes its end (its page reloads or leaves, the window closes,
the page closes the channel), when the window's renderer process goes, when the voice process
exits, or when a new `frame_channel` replaces it.

- Every picture the channel carried that the host had not released is the sidecar's again at
  once, and the sidecar may write new pictures into those surfaces. Their memory stays valid as
  long as the host holds a handle to it, but not their content: a host ends a channel only when
  it shows none of its pictures any more.
- The host sends nothing on a channel it ended, and releases none of its pictures on another. A
  host whose release of a picture can come after it is gone closes its end first and makes no
  call after: in Electron a reload tears down the page's context and the preload's Node, and
  Electron still runs the release callbacks of textures the page held after that, so the window
  closes its channel as its context is released and its callbacks then send nothing. The end
  returns every picture.
- The sinks and the voice go on. With no channel a picture is dropped and its surface goes back
  at once. A host that wants pictures again sends `frame_channel` with a new name. (The Electron
  host closes a window's voice process when the window's page leaves or its renderer process
  goes.)

### Windows

Designed, not yet built or run. The set-up runs in the same direction as on Linux, with the same
request; what differs is the transport, how a picture's handle reaches the window, and the peer
check. The rest of the channel is the same code on both systems (the picture's message, the
pictures held until released, the releases); each system has its own transport behind one small
face. Until the Windows transport is in and shown to work there, a Windows sidecar says no `video`
in `hello` and refuses `frame_channel` (see `frame_channel`): its pictures stay with the host.

- **The pipe.** The window's preload listens on a named pipe `\\.\pipe\pylon-frames-` and 32
  lowercase hex digits, made with Node's `net` (an unsandboxed preload can; no native module is
  needed on Windows). `frame_channel`'s `name` is that pipe's name. The voice process connects as
  the pipe's client.
- **The peer check: a secret.** The main process makes 32 lowercase hex digits for each channel
  from the system's random source and gives them to the window and to the voice process only (in
  `frame_channel`'s `secret`). The voice process writes `{"secret": "<the 32 hex>"}` as the
  channel's first message. The window closes a connection whose first message is not exactly
  that, and goes on listening; it stops listening once the voice process is connected. A
  stranger that connects first can then neither feed the window nor keep the voice process out.
- **Messages.** As on Linux, one JSON object per message, but as lines: a pipe Node opens is a
  byte stream, so each message ends with `\n` (the objects contain none). No descriptors travel
  beside them.
- **Handles.** Each picture is a D3D11 texture made with `D3D11_RESOURCE_MISC_SHARED_NTHANDLE` on
  the adapter Electron's GPU process composites on (a hardware decoder's picture is copied into
  one on the GPU, the decoder's texture array cannot be shared slice by slice). The voice process
  learns the window's process from the pipe (`GetNamedPipeServerProcessId`), opens it with
  `PROCESS_DUP_HANDLE`, duplicates the texture's shared NT handle into it, and sends the value
  in the window's process as `handle: {"nt_handle"}`. Electron's import duplicates the handle
  again for itself; the window does not close the one it was given (it could not, without
  native code): the voice process closes its copy in the window's process once the picture is
  released (`DuplicateHandle` with `DUPLICATE_CLOSE_SOURCE`), and every copy still open there
  when the channel ends.
- **Ordering the GPU's work.** Proposed: each shared texture also carries a keyed mutex
  (`D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX`), the voice process holding key 0 around its copy into
  it, so Chromium's reads come after the copy across the two devices; without one the voice
  process waits for its copy to finish before each hand-out.
- **The layout and the visible size.** No layout question exists there (an NV12 texture has
  one); the visible size rule is the same.
- Release, the pool, and the end of a channel: as on Linux.

What a live run on a Windows machine must still establish:
- an NV12 shared texture, with and without a keyed mutex, imports and shows the test pattern's
  bars, range patches and frame number right, and the visible size rule holds;
- whether Chromium's import requires, accepts or ignores the keyed mutex;
- the voice process may open the renderer process with `PROCESS_DUP_HANDLE` (a renderer with
  `sandbox: false` runs with the user's own token);
- the main and renderer processes' handle counts stay flat over five minutes (no copy left
  open), and their CPU at 1080p60 and at one 1440p60 with four 720p30;
- on an integrated GPU (Intel UHD 620), whether the GPU process keeps up, and whether a GPU
  process crash or a device removal happens over five minutes;
- the time of the copy into the shared texture per picture.

### The synthetic picture source

Under `--test-hooks` only, a voice process can hand out pictures with no call and no media: a
test pattern drawn on the CPU, uploaded into a pool of NV12 surfaces and handed, as a sink's
decoded pictures are, to a presenter of the sources' own, which hands each out on the frame
channel at its moment on the picture's own timing (no sound to follow), through the same output as
a call's pictures. It runs the hand-out, the channel and the host's import end to end and
measures them. Where no picture is handed out (see `frame_channel`) each request is refused
(`test_video_source: pictures are not handed out on this system`). Its requests come after `hello`; without `--test-hooks` each is refused, an error
that is not fatal (`test_video_source is refused without --test-hooks`).

`test_video_source` starts a source; no answer:

| field | type | |
|---|---|---|
| `sink` | integer | required: the pictures' `sink`; any number no other source and no video sink of the process uses (no video sink is needed; the channel counts a sink's pictures by it) |
| `width`, `height` | integer | required: the picture, 16 to 7680 by 16 to 4320, both even, and large enough for the pattern (below): from 132x42 |
| `fps` | integer | required: 1 to 240 pictures a second |
| `coded_height` | integer | the surfaces' height, even, at least `height`. Default `height` rounded up to a multiple of 16 |
| `surfaces` | integer | the pool, 1 to 64. Default the number of surfaces a video sink has beyond its decoder's own: those it lends the host and those its pictures wait in at the presenter (24) |
| `modifiers` | array | the surfaces' layout: DRM format modifiers the driver may choose from, as numbers or `"0x"` strings. Default `[0]`, LINEAR, the channel's layout |
| `pattern` | string | `"chroma-ramp"`: a still diagnostic picture whose chroma says where it is (Cb a ramp across, Cr a ramp down) in place of the pattern |

Refused, an error that is not fatal: a missing or out-of-range field
(`test_video_source: a 17x9 picture`, `test_video_source: coded_height, fps or surfaces out of
range`), a size the pattern is not drawn right at (`test_video_source: a 64x64 picture is too
small for the pattern`), a `sink` a source has (`test_video_source: sink 901 exists`). The
pattern is drawn right when the 32 cells of the picture's number, each `width / 48` pixels
rounded down to even and at least 4, starting one cell in from the left, end inside the width (so
at least 132 wide), and their two rows, from the line at 55 % of the height, end by the line where
the moving bar's band starts, at 72 % (both lines rounded down to even). So a wider picture needs
more lines: from 42 at up to 287 wide, 64 at 288 to 383, 298 at 1280, 464 at 1920, 606 at 2560,
1876 at 7680; that rounding refuses up to three heights within 8 lines above each of those.

The pattern (BT.709, limited range): 75 % colour bars over the top half, a row of range patches
(black, 100 % white, mid grey), the picture's number as 32 cells (white 1, black 0, most
significant first) with its complement beneath, a white bar that moves 8 pixels a picture, the
last two visible lines green, and the coded lines below the visible picture red. Each picture
carries `test`: `pattern_frame` (the source's own number of the picture: a picture it skipped or
dropped leaves a gap), `fps`, `handed_out_unix_us` (the hand-out on the system clock, in
microseconds since 1970), `surface` (the pool surface's id) and `held` (the source's surfaces the
host held then). A source that falls more than a picture behind skips to the picture due.

`test_video_source_stop` (`{"sink"}`) stops a source; its pictures the host still holds are let
go as at `remove_sink`. Refused: a sink no source has.

`test_video_source_stats` (`{}`) is answered `{"test_video_source_stats": {"sinks": [...],
"channel_open", "held_total", "t_ms"}}`: per source, its `sink`, `width`, `height`, `coded_height`,
`fps`, `surfaces`; totals since it started: `handed_out`, `dropped_no_surface`,
`dropped_behind` (the socket's buffer full), `dropped_closed` (no channel), `late` (pictures
skipped, or that found the presenter's queue full), `released`; `held` (the host's) now and
`held_max` (the most of its surfaces out at once, at the presenter or the host) since the last
`test_video_source_stats`; and
since the last one, `{"p50", "p95", "p99", "max", "count"}` in milliseconds or `null` without
pictures: `release_ms` (hand-out to release), `upload_ms`, `export_ms`, `send_ms`.
`channel_open`: whether a channel is connected; `held_total`: the pictures the host holds.

A call of a source that touches the GPU and does not return within 3 s ends the process (GPU
work that hangs has taken a video engine down).

```json
{"test_video_source": {"sink": 1, "width": 1920, "height": 1080, "coded_height": 1088, "fps": 60}}
{"test_video_source_stats": {}}
{"test_video_source_stats": {"sinks": [{"sink": 1, "width": 1920, "height": 1080, "coded_height": 1088, "fps": 60,
  "surfaces": 24, "handed_out": 3612, "dropped_no_surface": 0, "dropped_behind": 0, "dropped_closed": 0, "late": 0,
  "released": 3609, "held": 3, "held_max": 3, "release_ms": {"p50": 17.5, "p95": 26.2, "p99": 32.6, "max": 34.0, "count": 600},
  "upload_ms": {...}, "export_ms": {...}, "send_ms": {...}}], "channel_open": true, "held_total": 3, "t_ms": 64210.5}}
{"test_video_source_stop": {"sink": 1}}
```
