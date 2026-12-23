# Clips of the decode stage's tests

Synthetic test patterns (FFmpeg's `testsrc2`), nothing else: six pictures each at 30 fps, 8-bit
4:2:0, a key frame first and no other. `stage_tests/size_changes.rs` puts them one after another, to
change the size; `stage_tests/nvidia.rs` takes the one of an odd size alone.

| File | Contents |
| --- | --- |
| `h264-<size>.h264` | H264 High, Annex B, SPS/PPS before the key frame |
| `vp9-<size>.ivf` | VP9 profile 0 |
| `vp9-321x181.ivf` | VP9 profile 0, of an odd width and height |
| `av1-<size>.ivf` | AV1 Main, a sequence header of that size |
| `av1-1280x720-then-1920x1080-in-one-sequence.ivf` | AV1 Main, a sequence header of 1920x1080: a 1280x720 key frame, then five 1920x1080 frames predicted from it |
| `av1-1920x1080-then-1280x720-in-one-sequence.ivf` | the same header: a 1920x1080 key frame, then five 1280x720 frames |

Made with the dev shell's FFmpeg (`ffmpeg-pylon` 9.0.2: libx264, libvpx, libaom) and, for the last
two, `aomenc` 3.15.2 (`nixpkgs#libaom.bin`):

```sh
ff() { ffmpeg -hide_banner -loglevel error -y "$@"; }
for s in 1280x720 1920x1080; do
  src="-f lavfi -i testsrc2=size=$s:rate=30:duration=0.2 -pix_fmt yuv420p"
  ff $src -c:v libx264 -profile:v high -bf 0 -g 30 -x264-params keyint=30:min-keyint=30:scenecut=0:repeat-headers=1:annexb=1 -crf 40 -f h264 h264-$s.h264
  ff $src -c:v libvpx-vp9 -profile:v 0 -g 30 -lag-in-frames 0 -auto-alt-ref 0 -crf 55 -b:v 0 -f ivf vp9-$s.ivf
  ff $src -c:v libaom-av1 -cpu-used 8 -g 30 -lag-in-frames 0 -crf 58 -b:v 0 -f ivf av1-$s.ivf
done
ff -f lavfi -i "testsrc2=size=640x360:rate=30,format=yuv420p,scale=321:181" -frames:v 6 -c:v libvpx-vp9 -deadline realtime -cpu-used 6 -lag-in-frames 0 -b:v 1M -g 30 -fflags +bitexact -flags:v +bitexact vp9-321x181.ivf
ff $src -f yuv4mpegpipe src.y4m
aom() { aomenc --ivf --rt --cpu-used=8 --kf-max-dist=30 --lag-in-frames=0 --end-usage=q --cq-level=58 --passes=1 --resize-mode=1 "$@" src.y4m; }
aom --resize-denominator=8 --resize-kf-denominator=12 -o av1-1280x720-then-1920x1080-in-one-sequence.ivf
aom --resize-denominator=12 --resize-kf-denominator=8 -o av1-1920x1080-then-1280x720-in-one-sequence.ivf
```
