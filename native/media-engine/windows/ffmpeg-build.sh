#!/bin/bash
# FFmpeg 9.0.2 for the engine on Windows, built in a portable MSYS2 (UCRT64, gcc), with
# ../nvenc-reconfig-no-idr.patch, ../amf-reconfig-no-idr.patch and
# ../ffmpeg-openh264-reconfig.patch applied before the build. How to run it: ffmpeg.md beside this
# script.
#
# Lean: --disable-everything, and only what the engine calls on Windows is enabled again
# (pylon-media/src/video/windows/, video/decode/, jpeg.rs, ffi.rs), and the encoders for AMD's cards
# and in software:
#   - libavcodec, libavutil, and libavfilter with no filter in it (ffmpeg-sys-next links all three:
#     pylon-media's Cargo.toml asks for its avcodec and avfilter features; Windows calls no filter);
#   - the encoders h264_qsv (libvpl, linked statically) and h264_nvenc (ffnvcodec headers, the
#     driver is loaded at run time), h264_amf and av1_amf (AMD's, from the AMF headers; the driver's
#     amfrt64.dll is loaded at run time), libopenh264, the H264 encoder in software for a machine
#     whose GPU does not encode, and mjpeg for the sharer's preview (jpeg.rs);
#   - the D3D11VA hardware context (device.rs, convert.rs) and the QSV one derived from it
#     (encoder.rs), which libvpl brings; no DXVA2 (the QSV context needs only one of the two);
#   - the decoders h264 and vp9 (FFmpeg's own, in software), libdav1d for AV1 in software, and av1,
#     the decoder the AV1 hardware path attaches to, with their parsers h264, vp9 and av1
#     (video/decode/); the hardware decoding of all three through D3D11VA (the hwaccels
#     h264_d3d11va, h264_d3d11va2, vp9_d3d11va, vp9_d3d11va2, av1_d3d11va and av1_d3d11va2, on the
#     same D3D11VA context as the encoders);
#   - w32threads.
# No programs (ffmpeg.exe and ffprobe.exe are not shipped), no libavformat, libavdevice,
# libswscale, libswresample, no network. LGPL only (no --enable-gpl, no --enable-nonfree). Shared
# libraries (dav1d and OpenH264, both BSD 2-clause, are built here from their sources as static
# libraries and linked into avcodec), and MSVC import libraries (.lib, made by dlltool; FFmpeg's
# mingw rules install them next to the DLLs, this script moves them to lib as BtbN's builds have
# them). The result is the engine's FFMPEG_DIR; its bin goes on PATH when the sidecar runs, or its
# DLLs beside it (build-sidecar.ps1). The licence texts of FFmpeg and of what is linked into its
# DLLs go to <prefix>/share/licenses (stage-sidecar.ps1 ships them).
#
#   ffmpeg-build.sh <work directory> <install prefix>
#     both as MSYS2 paths, for example /c/pylon/ffbuild-engine /c/pylon/ffmpeg-9.0.2-engine
#     JOBS=<n> in the environment limits how many compilers run at once (default: one per core)
#     PYLON_FFMPEG_FILES=1 (default) also builds libavformat (custom I/O only, no protocols or
#     network) and libswresample with the container demuxers, audio decoders, VP8 and parsers for
#     chat file playback (set PYLON_FFMPEG_FILES=0 for the lean call-only build).
set -e -o pipefail
here=$(cd "$(dirname "$0")" && pwd)
patch_files=("$here/../nvenc-reconfig-no-idr.patch" "$here/../amf-reconfig-no-idr.patch" "$here/../ffmpeg-openh264-reconfig.patch")
top=${1:?usage: ffmpeg-build.sh <work directory> <install prefix>}
pfx=${2:?usage: ffmpeg-build.sh <work directory> <install prefix>}
mkdir -p "$top"
cd "$top"
openh264=$top/openh264-prefix
jobs=${JOBS:-$(nproc)}
echo "start $(date -Is)"

deps() {
  # libvpl's dispatcher is C++: link it, libstdc++ and winpthreads statically, from a directory
  # that holds only static archives, so nothing but the FFmpeg DLLs is needed at run time. A
  # static libpthread.a first on the library path keeps avcodec from importing
  # libwinpthread-1.dll (the posix-thread gcc driver adds -lpthread).
  mkdir -p deps/lib/pkgconfig deps/include
  cp /ucrt64/lib/libvpl.a /ucrt64/lib/libstdc++.a /ucrt64/lib/libwinpthread.a /ucrt64/lib/libpthread.a deps/lib/
  # pkgconf on Windows rewrites the prefix to the .pc file's own place, so the headers go there too.
  cp -r /ucrt64/include/vpl deps/include/
  cat > deps/lib/pkgconfig/vpl.pc <<PC
prefix=$top/deps
libdir=$top/deps/lib
includedir=$top/deps/include
Name: vpl
Description: libvpl 2.17 (MSYS2), static
Version: 2.17
Libs: -L\${libdir} -lvpl -lstdc++ -lwinpthread -lole32 -lgdi32 -luuid
Cflags: -I\${includedir} -I\${includedir}/vpl
PC
}

# dav1d, built from its source with MSYS2's meson and ninja as a static library, in a prefix of its own
# that FFmpeg's configure finds through pkg-config: it goes into avcodec's DLL, so no dav1d DLL ships.
dav1d() {
  [ -f dav1d-1.5.3.tar.xz ] || curl -sSL -o dav1d-1.5.3.tar.xz https://downloads.videolan.org/pub/videolan/dav1d/1.5.3/dav1d-1.5.3.tar.xz
  echo "732010aa5ef461fa93355ed2c6c5fedb48ddc4b74e697eaabe8907eaeb943011  dav1d-1.5.3.tar.xz" | sha256sum -c
  rm -rf dav1d-src dav1d-build dav1d-prefix
  mkdir dav1d-src && tar -xJf dav1d-1.5.3.tar.xz -C dav1d-src --strip-components=1
  meson setup dav1d-build dav1d-src --prefix="$top/dav1d-prefix" --libdir=lib --buildtype=release \
    --default-library=static -Denable_tools=false -Denable_tests=false -Denable_examples=false
  ninja -C dav1d-build -j"$jobs" install
}

# OpenH264, built from its source with its own Makefile as a static library, in a prefix of its own.
# Never MSYS2's openh264 package: that one is built by meson, whose Windows build leaves the AVX2
# assembly out, and it encodes three to four times slower. STATIC_LDFLAGS is what its pkg-config file
# tells FFmpeg to link with it: the C++ runtime, found as an archive in deps/lib.
openh264() {
  [ -f openh264-2.7.0.tar.gz ] || curl -sSL -o openh264-2.7.0.tar.gz https://github.com/cisco/openh264/archive/refs/tags/v2.7.0.tar.gz
  echo "5178775c8b440073e70920e97d195efff721c0e56d0a78cc82c919e95d54924d  openh264-2.7.0.tar.gz" | sha256sum -c
  rm -rf openh264-src openh264-prefix
  mkdir openh264-src && tar -xzf openh264-2.7.0.tar.gz -C openh264-src --strip-components=1
  make -C openh264-src -j"$jobs" OS=mingw_nt ARCH=x86_64 BUILDTYPE=Release USE_ASM=Yes HAVE_AVX2=Yes \
    PREFIX="$openh264" STATIC_LDFLAGS='-lstdc++ -lwinpthread' install-static
}

[ -f ffmpeg-9.0.2.tar.xz ] || curl -sSL -o ffmpeg-9.0.2.tar.xz https://ffmpeg.org/releases/ffmpeg-9.0.2.tar.xz
echo "8c3850283eb25fa026482078a04051e0be17347b09ef81a0849bec15a96e002e  ffmpeg-9.0.2.tar.xz" | sha256sum -c
rm -rf src build deps
mkdir src && tar -xJf ffmpeg-9.0.2.tar.xz -C src --strip-components=1
for patch_file in "${patch_files[@]}"; do
  (cd src && patch -p1 < "$patch_file")
done
deps
dav1d
openh264
mkdir build && cd build
files=${PYLON_FFMPEG_FILES:-1}
decoders=h264,vp9,av1,libdav1d
parsers=h264,vp9,av1
extra_flags=(--disable-avformat --disable-swresample)
if [ "$files" = "1" ]; then
  decoders="$decoders,aac,mp3,flac,vorbis,opus,vp8,pcm_s16le,pcm_s24le,pcm_f32le"
  parsers="$parsers,aac,mpegaudio,flac,vorbis,opus,vp8"
  extra_flags=(--disable-protocols --enable-demuxer=mov,matroska,ogg,mp3,flac,wav,aac)
fi
export PKG_CONFIG_PATH=$top/dav1d-prefix/lib/pkgconfig:$openh264/lib/pkgconfig:$top/deps/lib/pkgconfig:/ucrt64/lib/pkgconfig
t0=$(date +%s)
../src/configure --prefix="$pfx" \
  --enable-shared --disable-static --disable-doc --disable-autodetect \
  --disable-everything --disable-programs \
  "${extra_flags[@]}" --disable-avdevice --disable-swscale --disable-network \
  --enable-w32threads --enable-d3d11va \
  --enable-libvpl --enable-ffnvcodec --enable-nvenc --enable-libdav1d \
  --enable-amf --enable-libopenh264 \
  --enable-encoder=h264_qsv,h264_nvenc,h264_amf,av1_amf,libopenh264,mjpeg \
  --enable-decoder="$decoders" --enable-parser="$parsers" \
  --enable-hwaccel=h264_d3d11va,h264_d3d11va2,vp9_d3d11va,vp9_d3d11va2,av1_d3d11va,av1_d3d11va2 \
  "--extra-ldflags=-static-libgcc -L$top/deps/lib" | tee configure.out
echo "configure took $(( $(date +%s) - t0 )) s"
# The encoders, decoders, parsers and hwaccels: configure's lists of them, one entry per name.
enabled() { awk -v section="Enabled $1:" '$0 == section { in_list = 1; next } in_list && /^$/ { exit } in_list' configure.out | tr -s ' \t' '\n\n' | grep -qx "$2"; }
for want in h264_qsv h264_nvenc h264_amf av1_amf libopenh264 mjpeg; do
  enabled encoders "$want" || { echo "configure did not enable the encoder $want" >&2; exit 1; }
done
for want in h264 vp9 av1 libdav1d; do
  enabled decoders "$want" || { echo "configure did not enable the decoder $want" >&2; exit 1; }
done
for want in h264 vp9 av1; do
  enabled parsers "$want" || { echo "configure did not enable the parser $want" >&2; exit 1; }
done
if [ "$files" = "1" ]; then
  for want in mov matroska ogg mp3 flac wav aac; do
    enabled demuxers "$want" || { echo "configure did not enable the demuxer $want" >&2; exit 1; }
  done
  for want in aac mp3 flac vorbis opus vp8 pcm_s16le pcm_s24le pcm_f32le; do
    enabled decoders "$want" || { echo "configure did not enable the decoder $want" >&2; exit 1; }
  done
  for want in aac mpegaudio flac vorbis opus vp8; do
    enabled parsers "$want" || { echo "configure did not enable the parser $want" >&2; exit 1; }
  done
fi
for want in h264_d3d11va h264_d3d11va2 vp9_d3d11va vp9_d3d11va2 av1_d3d11va av1_d3d11va2; do
  enabled hwaccels "$want" || { echo "configure did not enable the hwaccel $want" >&2; exit 1; }
done
t1=$(date +%s)
make -j"$jobs"
t2=$(date +%s); echo "make took $((t2 - t1)) s"

# The AVX2 code of OpenH264 is in the library that was just linked, not only in the archive: the
# instructions on ymm registers inside the functions the archive defines, counted in the linked
# library before `make install` strips its symbols. A build without the assembly has none, and
# encodes three to four times slower. (FFmpeg has AVX2 code of its own, which is not counted.)
nm "$openh264/lib/libopenh264.a" 2>/dev/null | awk '$2 ~ /^[Tt]$/ { print $3 }' | sort -u > openh264-functions.txt
ymm=$(objdump -d --no-show-raw-insn libavcodec/avcodec-*.dll | awk '
  NR == FNR { ours[$1] = 1; next }
  /^[0-9a-f]+ <.*>:$/ { name = $2; gsub(/^<|>:$/, "", name); in_ours = (name in ours); next }
  in_ours && /%ymm/ { count++ }
  END { print count + 0 }' openh264-functions.txt -)
echo "ymm instructions of OpenH264 in the linked libavcodec: $ymm"
[ "$ymm" -ge 3000 ] || { echo "OpenH264's AVX2 code is missing from libavcodec" >&2; exit 1; }
rm -rf "$pfx"
make install
mv "$pfx"/bin/*.lib "$pfx"/lib/
# Licence texts: FFmpeg's LGPL, and those of the code linked statically into its DLLs (libvpl's
# dispatcher, MIT; winpthreads, MIT and BSD; dav1d and OpenH264, BSD 2-clause) and of the NVENC and
# AMF headers compiled in (MIT). libstdc++ and libgcc are under the GPL with the GCC Runtime Library
# Exception, which lets what they are linked into keep its own licence.
lic=$pfx/share/licenses
mkdir -p "$lic"
cp ../src/COPYING.LGPLv2.1 "$lic/"
cp ../dav1d-src/COPYING "$lic/dav1d-COPYING"
cp ../openh264-src/LICENSE "$lic/openh264-LICENSE"
for p in libvpl winpthreads ffnvcodec-headers amf-headers; do
  for f in /ucrt64/share/licenses/$p/*; do [ -f "$f" ] && cp "$f" "$lic/$p-$(basename "$f")"; done
done
grep -E '^(Enabled|External|Hardware)' -A12 configure.out > "$pfx/share/configure-summary.txt" || true
echo "install took $(( $(date +%s) - t2 )) s"

echo "--- installed $pfx"
ls -l "$pfx" "$pfx/bin" "$pfx/lib" "$lic"
echo "--- DLLs each file imports"
for f in "$pfx"/bin/*.dll; do
  echo "$(basename "$f"): $(objdump -p "$f" | sed -n 's/^\s*DLL Name: //p' | grep -v -i -E '^(api-ms-win-crt-|kernel32|advapi32|user32|gdi32|ole32|oleaut32|shell32|shlwapi|ws2_32|bcrypt|avicap32)' | tr '\n' ' ')"
done
echo "(system DLLs and the UCRT left out of that list)"
echo "--- buildconf (no ffmpeg.exe: from configure's output and the DLLs)"
grep -A3 -E '^Enabled (decoders|parsers|encoders)' configure.out || true
grep -A3 -E '^Enabled hwaccels|^External libraries providing hardware' configure.out || true
# The patches are in: a text each adds is in avcodec's DLL.
echo "avcodec strings scene_change_detect: $(grep -c -a 'enable scene change detection' "$pfx"/bin/avcodec-*.dll || true)"
echo "avcodec strings of the AMF rate change: $(grep -c -a 'the encoder refused a rate control change' "$pfx"/bin/avcodec-*.dll || true)"
echo "avcodec strings reconfig_idr: $(grep -c -a reconfig_idr "$pfx"/bin/avcodec-*.dll || true)"
echo "done $(date -Is)"
