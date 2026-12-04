# pylon-media-host control protocol, version 1

`pylon-media-host` is the sidecar around the `pylon-media` engine. A host program (the probe
or the Electron main process) starts it and drives one sending session with JSON
lines.

```
pylon-media-host [--insecure-plain] [--test-hooks]
```

- `--insecure-plain`: allows `open` with `"e2ee": null` (media in the clear). Without it such an
  `open` is a fatal error.
- `--test-hooks`: allows the `synthetic` source and `test_drop_media`. Without it they are
  refused.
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
  else. Logs go to stderr.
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
transport. Answered with `opened`. All five fields are required (`e2ee` may be `null` but must
be present).

A second `open` is an error that is not fatal. An `open` that fails for any reason (fields that
do not parse, parameters the engine cannot use, a refused `null` or `synthetic`, a file that
cannot be read) is a fatal error.

| field | type | |
|---|---|---|
| `router_rtp_capabilities` | object | the router's RTP capabilities, as the node sends them (mediasoup's camelCase) |
| `transport` | object | the send transport's parameters, untouched: `id`, `ice_parameters`, `ice_candidates`, `dtls_parameters` (camelCase inside) |
| `e2ee` | object or `null` | frame encryption, see below. `null` is refused without `--insecure-plain` |
| `source` | object | where frames come from, see below |
| `video` | object | `start_bitrate`, `max_bitrate`, integers 1 to 1000000000, and `codec` (optional): `"H264"` (the default, Constrained Baseline), `"H264High"` (an addition, H264 High) or `"AV1"`, anything else is a fatal error. See "H264High" and "AV1" below. `degrade` (optional, an addition): `"rate"` (the default) or `"size"`, what gives way first on a tight link, see below; anything else is a fatal error |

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
output over 1.15 times the target for 1 s at the lowest bitrate it is asked for). One step up
when the target has been at least 1.25 times what the size above needs, or the share's maximum
bitrate (`max_bitrate`, or the last `set_max_bitrate`) if that is less, for 5 s at the full frame
rate. A size that needs more than the maximum is never stepped up to. At most one step every 5 s. A new size is taken up as a resized window's is (300 ms, then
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
the rate the next step up needs (the step up's threshold above, so at most the maximum):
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

```json
{"open": {
  "router_rtp_capabilities": {"codecs": [...], "headerExtensions": [...]},
  "transport": {"id": "5ab0b66c", "ice_parameters": {...}, "ice_candidates": [...], "dtls_parameters": {...}},
  "e2ee": {"format": 1, "epoch": 0, "key": "AAECAwQFBgcICQoLDA0ODw==", "kid": 1, "counter": 12345,
           "source": {"tag": 3, "stream_key": "probe-stream"}},
  "source": {"file": {"path": "/tmp/testsrc2-720p30.h264", "fps": 30}},
  "video": {"start_bitrate": 1500000, "max_bitrate": 8000000}}}
```

### `start`

Hands the source to the engine. Media flows once the transport is connected. After a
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

```json
{"hello": {"protocol": 1, "engine": "0.1.0", "codecs": ["H264"], "sources": ["file"], "t_ms": 0.05}}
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

Both values are for the host to forward to the node untouched.

| field | |
|---|---|
| `dtls_parameters` | for `ConnectTransport`: `{"role": "client", "fingerprints": [{"algorithm": "sha-256", "value": "AB:..."}]}` |
| `rtp_parameters` | for `CreateSource`: mid `"0"`, the session's codec (H264, H264High as `video/H264` with the High entry's parameters, or AV1) and RTX with the router's payload types, the three header extensions (four with AV1: the Dependency Descriptor), one encoding with a random SSRC and RTX SSRC, and str0m's random CNAME |

```json
{"opened": {
  "dtls_parameters": {"role": "client", "fingerprints": [{"algorithm": "sha-256", "value": "3F:...:9A"}]},
  "rtp_parameters": {"mid": "0", "codecs": [...], "headerExtensions": [...],
                     "encodings": [{"ssrc": 4074920211, "rtx": {"ssrc": 1292475779}}],
                     "rtcp": {"cname": "Qx3...", "reducedSize": true}},
  "t_ms": 30.75}}
```

### `codec_set`

An addition. The answer to `set_codec`: the new stream, for the host to forward to the node
untouched, replacing the source of the stream before.

| field | |
|---|---|
| `codec` | the codec, as `set_codec` named it |
| `rtp_parameters` | for `CreateSource`, exactly of the shape `opened` carries: the stream's mid (`"1"` after the first change, one more after each), the codec's router entry and its RTX, the header extensions, one encoding with new random SSRCs, a new CNAME |

```json
{"codec_set": {"codec": "H264",
  "rtp_parameters": {"mid": "1", "codecs": [...], "headerExtensions": [...],
                     "encodings": [{"ssrc": 2214011879, "rtx": {"ssrc": 3790232144}}],
                     "rtcp": {"cname": "Lm0...", "reducedSize": true}},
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

`state`: `new`, `checking`, `connected`, `completed` or `disconnected`.

```json
{"ice_state": {"state": "checking", "t_ms": 30.8}}
```

### `connected`

ICE and DTLS are done, SRTP is ready.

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

Once a second after `connected`. Counters are totals since `open`, across codec changes.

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

```json
{"stats": {"ms_since_open": 2019, "frames_sent": 60, "key_frames_sent": 1,
  "frames_dropped_source": 0, "frames_dropped_encryption": 0, "media_packets_sent": 1694,
  "media_bytes_sent": 1890224, "rtx_packets_sent": 6, "queued_packets": 0,
  "bandwidth_estimate_bps": 8253766, "target_bitrate_bps": 7428389, "rtt_ms": 0.37,
  "loss_fraction": 0.0, "nacks": 0, "plis": 0, "firs": 0, "dtls_version": "DTLS1_2",
  "t_ms": 2042.5}}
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

Not fatal: a line that is not JSON, an unknown message, a request with fields that do not
parse (other than `open`), a request out of order, a refused `test_drop_media`, a second
`open`, a second `capture` or one after `open`, a refused `preview` and a preview that stopped, a
refused `set_codec`. An encoder that did not open is `encoder_failed`, not an `error`. Fatal: a protocol other than 1, any failed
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
is waited for. A release build aborts on a panic in any thread.
