# Test clips for the decoder

Synthetic test patterns (FFmpeg's `testsrc2`), nothing else. 30 fps, 60 frames, a key frame at
frame 0 and at frame 30, no B-frames, 8-bit 4:2:0. The decode tests in
`src/video/decode/tests.rs` read them.

| File | Contents |
| --- | --- |
| `h264-constrained-baseline-320x180.h264` | H264 Constrained Baseline, Annex B, SPS/PPS before each key frame |
| `h264-high-320x180.h264` | H264 High, same layout |
| `h264-size-change-320x180-to-256x144.h264` | H264 High: 30 frames at 320x180, then 30 at 256x144 (two clips concatenated, the second starts with a key frame and its own SPS/PPS) |
| `vp9-profile0-320x180.ivf` | VP9 profile 0, IVF |
| `av1-profile0-320x180.ivf` | AV1 profile 0 (Main), one layer, IVF |

## How they were made

Made with nixpkgs' `ffmpeg` (9.0.2: libx264, libvpx, libaom) from a shell with
`nix shell nixpkgs#ffmpeg`:

```sh
ff() { ffmpeg -hide_banner -loglevel error -y "$@"; }
src() { echo "-f lavfi -i testsrc2=size=$1:rate=30:duration=$2"; }
H264='-pix_fmt yuv420p -bf 0 -g 30 -x264-params keyint=30:min-keyint=30:scenecut=0:repeat-headers=1:annexb=1 -crf 28 -f h264'

ff $(src 320x180 2) -c:v libx264 -profile:v baseline $H264 h264-constrained-baseline-320x180.h264
ff $(src 320x180 2) -c:v libx264 -profile:v high $H264 h264-high-320x180.h264

ff $(src 320x180 1) -c:v libx264 -profile:v high $H264 part-a.h264
ff $(src 256x144 1) -c:v libx264 -profile:v high $H264 part-b.h264
cat part-a.h264 part-b.h264 > h264-size-change-320x180-to-256x144.h264
rm part-a.h264 part-b.h264

ff $(src 320x180 2) -pix_fmt yuv420p -c:v libvpx-vp9 -profile:v 0 -g 30 -lag-in-frames 0 -auto-alt-ref 0 -crf 40 -b:v 0 -f ivf vp9-profile0-320x180.ivf
ff $(src 320x180 2) -pix_fmt yuv420p -c:v libaom-av1 -cpu-used 8 -g 30 -lag-in-frames 0 -crf 45 -b:v 0 -f ivf av1-profile0-320x180.ivf
```

Checked with `ffprobe`: the profiles, 60 frames each, key frames at frame 0 and 30.

## Clips for the decode stage

The decode stage's tests (`src/video/decode/stage_tests.rs`) read these too.

| File | Contents |
| --- | --- |
| `vp9-profile0-97x55.ivf` | VP9 profile 0, an odd width and height: 30 frames, a key frame at frame 0 |
| `av1-10bit-64x36.ivf` | AV1 Main at 10 bits (`yuv420p10le`), 3 frames: a format no surface holds |
| `h264-coded-8208x64-cropped-8192x64.h264` | H264 High, 1 IDR frame: coded 8208x64 (> 8192 side), SPS-cropped to 8192x64 |
| `h264-coded-8192x4336-cropped-1920x1080.h264` | H264 High, 1 IDR frame: coded 8192x4336 (> 8192x4320 area), SPS-cropped to 1920x1080 |
| `vp9-l3t3-key-layers-1280x720.vp9layers` | A Chromium VP9 webcam with spatial layers (`L3T3_KEY`) as a video node forwards it to one viewer, 18 pictures in three parts of six: a key picture's three layer frames (320x180, 640x360, 1280x720) then spatial layer 2 alone; a later key picture cut to spatial layer 0 then that layer alone (a viewer moved down); a later key picture's three layer frames again then spatial layer 2 alone (the switch up). Chromium's fake camera, nothing else |

`.vp9layers` (little-endian): `PYLNVP9L`, u32 version 1, u32 picture count; per picture: u32 RTP
timestamp, u8 layer frame count; per layer frame: u8 spatial index, u8 temporal index, u8 key (1 or
0, as the sender's transform called the frame), u32 length, the bare VP9 frame. Only the lowest
layer frame of a key picture is a key frame; the upper ones are predicted from the layer below.

Made on 2026-12-17 with the dev shell's FFmpeg (`ffmpeg-pylon` 9.0.2: libvpx, libaom), where
`testsrc2` rounds an odd size down to even, so the odd size comes from the scale filter:

```sh
ff() { ffmpeg -hide_banner -loglevel error -y "$@"; }
ff -f lavfi -i testsrc2=size=98x56:rate=30:duration=1 -vf "format=yuv444p,scale=97:55,format=yuv420p" -c:v libvpx-vp9 -profile:v 0 -g 30 -lag-in-frames 0 -auto-alt-ref 0 -crf 40 -b:v 0 -f ivf vp9-profile0-97x55.ivf
ff -f lavfi -i testsrc2=size=64x36:rate=30:duration=0.1 -pix_fmt yuv420p10le -c:v libaom-av1 -cpu-used 8 -g 30 -lag-in-frames 0 -crf 45 -b:v 0 -f ivf av1-10bit-64x36.ivf
ff -f lavfi -i color=black:s=8208x64 -frames:v 1 -c:v libx264 -preset ultrafast -pix_fmt yuv420p -bsf:v h264_metadata=crop_right=16 h264-coded-8208x64-cropped-8192x64.h264
ff -f lavfi -i color=black:s=8192x4336 -frames:v 1 -c:v libx264 -profile:v high -bf 0 -qp 51 -x264-params cabac=1:deblock=0:no-mbtree=1 -pix_fmt yuv420p -bsf:v h264_metadata=crop_right=6272:crop_bottom=3256,filter_units=remove_types=6 h264-coded-8192x4336-cropped-1920x1080.h264
```

The layered clip comes from Chromium itself, through the probe in `vp9-layers-probe/`: an Electron
page (the dev shell's Electron, 45.3.4) with a loopback pair of peer connections, the fake camera
at 1280x720 and 30 frames a second sent as VP9 `L3T3_KEY` (software libvpx), an encoded-frame
transform on the sender that writes every frame's metadata and bytes out, and one on the receiver
that asks for a key frame at about 2 s and 3.2 s. No sound, no session bus, no window outside
Xvfb, its user data in its own folder:

```sh
P=<a scratch folder with the probe's files>; mkdir -p $P/run $P/userdata; cd $P
env -u WAYLAND_DISPLAY -u DISPLAY -u NIXOS_OZONE_WL XDG_RUNTIME_DIR=$P/run PIPEWIRE_REMOTE=$P/run/none \
  PULSE_SERVER=unix:$P/run/none DBUS_SESSION_BUS_ADDRESS=unix:path=$P/run/no-bus \
  PROBE_OUT=$P/frames.jsonl PROBE_USER_DATA=$P/userdata timeout -k 5 60 \
  nix shell nixpkgs#xvfb-run -c xvfb-run -a -s '-screen 0 1280x720x24' \
  nix develop <worktree> -c bash -c '"$ELECTRON_EXEC_PATH" --no-sandbox --ozone-platform=x11 --disable-gpu --disable-features=VaapiVideoEncoder,VaapiVideoDecoder main.cjs'
python3 assemble.py frames.jsonl vp9-l3t3-key-layers-1280x720.vp9layers 10 60 96 6
```

The run of 2026-12-17 logged 136 pictures; the encoder brought its layers up over the first ten
(picture 3 was the first key picture of three layers, the next ones were irregular), so the parts
start at the key pictures 10, 60 and 96 (the last two the answers to the receiver's requests).
