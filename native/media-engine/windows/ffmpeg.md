# FFmpeg for the engine on Windows

The `encode` feature on Windows links FFmpeg 9.0.2 built by `ffmpeg-build.sh` (this directory)
with three patches, all for a bitrate or frame rate change on the open encoder that brings no key
frame:

- `../nvenc-reconfig-no-idr.patch`: h264_nvenc's `reconfig_idr`, which the engine sets to 0.
- `../amf-reconfig-no-idr.patch`: h264_amf and av1_amf take a changed `bit_rate`, `rc_max_rate`,
  `rc_buffer_size` and `framerate` (FFmpeg itself sets them only when the encoder opens).
- `../ffmpeg-openh264-reconfig.patch`: the same for libopenh264 (`bit_rate`, `rc_max_rate`,
  `framerate`), and its `scene_change_detect` option, which 0 keeps from adding key frames of its
  own. The Linux builds carry this one too.

Quick Sync needs no patch.

The build is lean: `--disable-everything` and
only what the engine calls on Windows: libavcodec, libavutil and an empty libavfilter (the
bindings link all three), the encoders `h264_qsv`, `h264_nvenc`, `h264_amf`, `av1_amf`,
`libopenh264` (H264 in software) and `mjpeg` (the preview), the
D3D11VA and QSV hardware contexts, and for the `decode` feature the decoders `h264`, `vp9`, `av1`
and `libdav1d` (dav1d, built from its source as a static library) with the D3D11VA hardware
decoding of the three. No programs, no libavformat, libswscale, libswresample or
libavdevice. LGPL only. The script's header lists why each piece is there. Its prefix holds
`bin` (the three DLLs), `include`, `lib` (MSVC import libraries) and `share/licenses` (FFmpeg's
`COPYING.LGPLv2.1` and the licences of dav1d, OpenH264, libvpl, winpthreads, nv-codec-headers and
the AMF headers).

OpenH264 2.7.0 is built from its source, with its own Makefile, as a static library. MSYS2's
`mingw-w64-ucrt-x86_64-openh264` package must not take its place: it is built without the AVX2
assembly and encodes three to four times slower. The script counts the AVX2 instructions of
OpenH264 in the linked `avcodec` DLL and fails without them. That MSYS2 may have the package
installed does no harm: the script's own build comes first on the search path.

1. A portable MSYS2 with the UCRT64 packages, in
   a directory of your choice, `<msys64>` below (gcc, binutils, make, diffutils, patch, tar, xz,
   curl, pkgconf, nasm, meson, ninja, libvpl, ffnvcodec-headers, amf-headers). The GitHub
   workflows use the `msys2/setup-msys2` action with the same packages.
2. Copy this directory and the three patches to the machine, keeping `windows/` beside the patches.
3. Run the script in UCRT64 (a full build took about 19 minutes on a 4-core
   laptop; the lean one is much shorter). It takes the work directory
   and the install prefix as arguments, both as MSYS2 paths (`/c/...`). `<work>` and `<prefix>`
   below stand for them, for example `/c/pylon/ffbuild-engine` and
   `/c/pylon/ffmpeg-9.0.2-engine`:
   ```
   set MSYSTEM=UCRT64
   set CHERE_INVOKING=1
   set MSYS2_PATH_TYPE=minimal
   <msys64>\usr\bin\bash.exe -l <path>/windows/ffmpeg-build.sh <work> <prefix>
   ```
   From ssh, start it as a scheduled task so a dropped
   connection does not end it. On the test laptop (4 cores) the whole run, dav1d and OpenH264
   included, took about 9 minutes with `JOBS=4` (the number of compilers at once; without it, one
   per logical core); the work directory keeps the downloaded tarballs, so a second run does not
   fetch them again. The test laptop's prefix is `C:\Users\Chris\pylon\ffmpeg-9.0.2-files`,
   the default of `-FfmpegDir` in `native/check.ps1`, which links and loads it for the `decode`
   and `files` features. A MSYS2 without meson, ninja and the AMF headers gets them with
   `pacman -S --needed mingw-w64-ucrt-x86_64-meson mingw-w64-ucrt-x86_64-ninja mingw-w64-ucrt-x86_64-amf-headers`.
4. Build the sidecar against it, from `native/media-engine` in an MSVC developer environment:
   ```
   set FFMPEG_DIR=<the install prefix as a Windows path, for example C:\pylon\ffmpeg-9.0.2-engine>
   set LIBCLANG_PATH=C:\Program Files\LLVM\bin
   cargo build --release --features pylon-media-host/encode
   ```
   The `capture` feature (step 5) also needs CMake (3.16 or later) on `PATH`: its `audio` builds the
   libopus that the `opusic-sys` crate carries and links it into `pylon-media-host.exe` statically.
5. The sidecar needs the prefix's `bin` on `PATH` when it runs, or FFmpeg's DLLs beside it.
   `build-sidecar.ps1` (this directory) builds it with `capture` and copies the DLLs beside
   `pylon-media-host.exe`, so it runs with no `PATH` change:
   ```
   powershell -NoProfile -ExecutionPolicy Bypass -File windows\build-sidecar.ps1 -FfmpegDir <prefix> -TargetDir <dir>
   ```
6. For the installer, `stage-sidecar.ps1` (this directory, run by `npm run build:media-engine:win`
   from the client's root) runs `build-sidecar.ps1` and stages `pylon-media-host.exe`, the DLLs,
   `licenses\` (with libopus's `COPYING` from that crate as `libopus-COPYING`) and
   `FFMPEG-NOTICE.txt` into `native/media-engine/dist`, then checks that the staged sidecar answers
   `hello` with no FFmpeg on `PATH` and lists an audio backend, and that nothing staged imports an
   Opus DLL. `electron-builder.yml` ships that
   folder as `resources\media-engine`, where a packaged app looks for the sidecar:
   ```
   set FFMPEG_DIR=<prefix>
   npm run build:media-engine:win
   npm run build:win
   ```
   Without it the installer is built without a sidecar, and the setting's row stays hidden.

## File playback support (`PYLON_FFMPEG_FILES`, enabled by default)

The `files` feature of `pylon-media` (enabled by default in `pylon-client`) reads chat audio and
video attachments through `libavformat` (custom I/O only, with `--disable-protocols` and
`--disable-network`) and `libswresample`. `ffmpeg-build.sh` builds these by default
(`PYLON_FFMPEG_FILES=1`). To build a lean call-only prefix without them, set `PYLON_FFMPEG_FILES=0`:

```
set PYLON_FFMPEG_FILES=0
<msys64>\usr\bin\bash.exe -l <path>/windows/ffmpeg-build.sh /c/pylon/ffbuild-engine /c/pylon/ffmpeg-9.0.2-engine
```

In addition to the call-only codecs, the default build enables the `mov`, `matroska`, `ogg`, `mp3`,
`flac`, `wav` and `aac` demuxers; the `aac`, `mp3`, `flac`, `vorbis`, `opus`, `vp8`, `pcm_s16le`,
`pcm_s24le` and `pcm_f32le` decoders; and the `aac`, `mpegaudio`, `flac`, `vorbis`, `opus` and
`vp8` parsers.
