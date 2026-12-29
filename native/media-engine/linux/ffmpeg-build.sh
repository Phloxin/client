#!/bin/bash
# FFmpeg 9.0.2 for the engine's sidecar in the Linux AppImage and deb (the Nix package takes
# nixpkgs' FFmpeg instead, nix/ffmpeg-pylon.nix), with ../ffmpeg-vaapi-rate-change.patch,
# ../nvenc-reconfig-no-idr.patch and ../ffmpeg-openh264-reconfig.patch applied before the build.
# The Linux twin of windows/ffmpeg-build.sh; the GitHub workflows run it on ubuntu-latest and cache
# the prefix.
#
# Lean: --disable-everything, and only what the engine calls on Linux is enabled again
# (pylon-media/src/video/linux/, video/decode/, jpeg.rs, ffi.rs), and the codecs for NVIDIA's cards,
# for webcams and in software:
#   - libavcodec, libavutil and libavfilter (ffmpeg-sys-next links all three: pylon-media's
#     Cargo.toml asks for its avcodec and avfilter features);
#   - the encoders h264_vaapi and av1_vaapi (encoder.rs, mod.rs), and mjpeg for the sharer's
#     preview (jpeg.rs); libopenh264, the H264 encoder in software for a machine whose GPU does not
#     encode; h264_nvenc, NVIDIA's;
#   - the filter scale_vaapi, the colour conversion and scaling of both graphs (encoder.rs,
#     preview.rs); buffer and buffersink, the graphs' ends, are always built;
#   - the decoders h264 and vp9 (FFmpeg's own, in software), libdav1d for AV1 in software, and av1,
#     the decoder the AV1 hardware path attaches to, with their parsers h264, vp9 and av1
#     (video/decode/); the hardware decoding of all three through VA-API (the hwaccels h264_vaapi,
#     vp9_vaapi and av1_vaapi, on the same VA-API context as the encoders), and of h264 and vp9
#     through NVIDIA's NVDEC (the hwaccels h264_nvdec and vp9_nvdec); and mjpeg, which webcams send;
#   - VA-API and libdrm: the VAAPI and DRM hardware contexts and the DRM PRIME frames the
#     captured DMA-BUFs are mapped from (ffi.rs, encoder.rs, va.rs);
#   - pthreads, and the x86 assembly (nasm).
# No programs, no libavformat, libavdevice, libswscale, libswresample, no network. LGPL only (no
# --enable-gpl, no --enable-nonfree). Shared libraries. libva, libdrm and glibc are linked from
# the build machine and come from the user's system at run time. dav1d (BSD 2-clause) is built
# here from its source as a static library and linked into libavcodec, so the system needs no
# libdav1d. OpenH264 (BSD 2-clause) is built here the same way, with its own Makefile, whose x86-64
# build has the AVX2 assembly, and so is linked in with the C++ runtime it needs (libstdc++, static:
# no C++ library is needed at run time). Nothing else is linked in. NVENC and NVDEC need only
# nv-codec-headers (MIT), fetched here: the NVIDIA driver is opened at run time, where there is one.
# The headers are of the 12.1 series, not the newest: a build with 13.x headers refuses to encode on
# a driver older than 570, and the 12.1 ones work from 530 on.
# The result is the engine's FFMPEG_DIR (stage-sidecar.sh); FFmpeg's licence text goes to
# <prefix>/share/licenses.
#
#   ffmpeg-build.sh <work directory> <install prefix>
#     PYLON_FFMPEG_FILES=1 (default) also builds libavformat (custom I/O only, no protocols or
#     network) and libswresample with the container demuxers, audio decoders, VP8 and parsers for
#     chat file playback (set PYLON_FFMPEG_FILES=0 for the lean call-only build).
#
# Needs a C and a C++ compiler (with the static libstdc++), make, nasm, meson and ninja (dav1d's
# build), pkg-config, curl, xz, and libva's and libdrm's development files (on Ubuntu:
# build-essential nasm meson ninja-build pkg-config curl xz-utils libva-dev libdrm-dev).
set -e -o pipefail
here=$(cd "$(dirname "$0")" && pwd)
patch_files=("$here/../ffmpeg-vaapi-rate-change.patch" "$here/../nvenc-reconfig-no-idr.patch" "$here/../ffmpeg-openh264-reconfig.patch")
top=${1:?usage: ffmpeg-build.sh <work directory> <install prefix>}
pfx=${2:?usage: ffmpeg-build.sh <work directory> <install prefix>}
mkdir -p "$top" "$(dirname "$pfx")"
top=$(cd "$top" && pwd)
pfx=$(cd "$(dirname "$pfx")" && pwd)/$(basename "$pfx")
cd "$top"
echo "start $(date -Is)"

[ -f ffmpeg-9.0.2.tar.xz ] || curl -sSL -o ffmpeg-9.0.2.tar.xz https://ffmpeg.org/releases/ffmpeg-9.0.2.tar.xz
echo "8c3850283eb25fa026482078a04051e0be17347b09ef81a0849bec15a96e002e  ffmpeg-9.0.2.tar.xz" | sha256sum -c
rm -rf src build
mkdir src && tar -xJf ffmpeg-9.0.2.tar.xz -C src --strip-components=1
for patch_file in "${patch_files[@]}"; do
  (cd src && patch -p1 < "$patch_file")
done

# dav1d, static and position independent, in a prefix of its own that only FFmpeg's configure sees.
[ -f dav1d-1.5.3.tar.xz ] || curl -sSL -o dav1d-1.5.3.tar.xz https://downloads.videolan.org/pub/videolan/dav1d/1.5.3/dav1d-1.5.3.tar.xz
echo "732010aa5ef461fa93355ed2c6c5fedb48ddc4b74e697eaabe8907eaeb943011  dav1d-1.5.3.tar.xz" | sha256sum -c
rm -rf dav1d-src dav1d-build dav1d-prefix
mkdir dav1d-src && tar -xJf dav1d-1.5.3.tar.xz -C dav1d-src --strip-components=1
meson setup dav1d-build dav1d-src --prefix="$top/dav1d-prefix" --libdir=lib --buildtype=release \
  --default-library=static -Db_staticpic=true -Denable_tools=false -Denable_tests=false -Denable_examples=false
ninja -C dav1d-build install

# OpenH264, a static library (its Makefile compiles it position independent). STATIC_LDFLAGS is what
# its pkg-config file tells FFmpeg to link with it: the C++ runtime as an archive.
[ -f openh264-2.7.0.tar.gz ] || curl -sSL -o openh264-2.7.0.tar.gz https://github.com/cisco/openh264/archive/refs/tags/v2.7.0.tar.gz
echo "5178775c8b440073e70920e97d195efff721c0e56d0a78cc82c919e95d54924d  openh264-2.7.0.tar.gz" | sha256sum -c
rm -rf openh264-src openh264-prefix
mkdir openh264-src && tar -xzf openh264-2.7.0.tar.gz -C openh264-src --strip-components=1
openh264=$top/openh264-prefix
make -C openh264-src -j"$(nproc)" BUILDTYPE=Release USE_ASM=Yes HAVE_AVX2=Yes PREFIX="$openh264" \
  STATIC_LDFLAGS='-l:libstdc++.a -lm' install-static

# NVIDIA's encoder and decoder interfaces, headers only.
[ -f nv-codec-headers-12.1.14.0.tar.gz ] || curl -sSL -o nv-codec-headers-12.1.14.0.tar.gz https://github.com/FFmpeg/nv-codec-headers/releases/download/n12.1.14.0/nv-codec-headers-12.1.14.0.tar.gz
echo "62b30ab37e4e9be0d0c5b37b8fee4b094e38e570984d56e1135a6b6c2c164c9f  nv-codec-headers-12.1.14.0.tar.gz" | sha256sum -c
rm -rf nv-codec-headers-src nv-codec-headers-prefix
mkdir nv-codec-headers-src && tar -xzf nv-codec-headers-12.1.14.0.tar.gz -C nv-codec-headers-src --strip-components=1
make -C nv-codec-headers-src PREFIX="$top/nv-codec-headers-prefix" install

export PKG_CONFIG_PATH=$top/dav1d-prefix/lib/pkgconfig:$openh264/lib/pkgconfig:$top/nv-codec-headers-prefix/lib/pkgconfig${PKG_CONFIG_PATH:+:$PKG_CONFIG_PATH}
mkdir build && cd build
files=${PYLON_FFMPEG_FILES:-1}
decoders=h264,vp9,av1,libdav1d,mjpeg
parsers=h264,vp9,av1
extra_flags=(--disable-avformat --disable-swresample)
if [ "$files" = "1" ]; then
  decoders="$decoders,aac,mp3,flac,vorbis,opus,vp8,pcm_s16le,pcm_s24le,pcm_f32le"
  parsers="$parsers,aac,mpegaudio,flac,vorbis,opus,vp8"
  extra_flags=(--disable-protocols --enable-demuxer=mov,matroska,ogg,mp3,flac,wav,aac)
fi
t0=$(date +%s)
../src/configure --prefix="$pfx" \
  --enable-shared --disable-static --disable-doc --disable-autodetect \
  --disable-everything --disable-programs \
  "${extra_flags[@]}" --disable-avdevice --disable-swscale --disable-network \
  --enable-pthreads --enable-vaapi --enable-libdrm --enable-libdav1d \
  --enable-libopenh264 --enable-ffnvcodec --enable-nvenc --enable-nvdec \
  --enable-encoder=h264_vaapi,av1_vaapi,mjpeg,libopenh264,h264_nvenc \
  --enable-decoder="$decoders" --enable-parser="$parsers" \
  --enable-hwaccel=h264_vaapi,vp9_vaapi,av1_vaapi,h264_nvdec,vp9_nvdec \
  --enable-filter=scale_vaapi --extra-ldflags=-static-libgcc | tee configure.out
echo "configure took $(( $(date +%s) - t0 )) s"
# Each piece the engine needs, or the build is not the one it links against.
for want in 'h264_vaapi' 'av1_vaapi' 'mjpeg' 'scale_vaapi' 'vaapi' 'libdrm'; do
  grep -q -w "$want" configure.out || { echo "configure did not enable $want" >&2; exit 1; }
done
# The encoders, decoders and hwaccels: configure's lists of them, one entry per name.
enabled() { awk -v section="Enabled $1:" '$0 == section { in_list = 1; next } in_list && /^$/ { exit } in_list' configure.out | tr -s ' \t' '\n\n' | grep -qx "$2"; }
for want in h264_vaapi av1_vaapi mjpeg libopenh264 h264_nvenc; do
  enabled encoders "$want" || { echo "configure did not enable the encoder $want" >&2; exit 1; }
done
for want in h264 vp9 av1 libdav1d mjpeg; do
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
for want in h264_vaapi vp9_vaapi av1_vaapi h264_nvdec vp9_nvdec; do
  enabled hwaccels "$want" || { echo "configure did not enable the hwaccel $want" >&2; exit 1; }
done
t1=$(date +%s)
make -j"$(nproc)"
t2=$(date +%s); echo "make took $((t2 - t1)) s"

# The AVX2 code of OpenH264 is in the library that was just linked, not only in the archive: the
# instructions on ymm registers inside the functions the archive defines, counted in the linked
# library before `make install` strips its symbols. A build without the assembly has none, and
# encodes three to four times slower. (FFmpeg has AVX2 code of its own, which is not counted.)
nm "$openh264/lib/libopenh264.a" 2>/dev/null | awk '$2 ~ /^[Tt]$/ { print $3 }' | sort -u > openh264-functions.txt
ymm=$(objdump -d --no-show-raw-insn libavcodec/libavcodec.so | awk '
  NR == FNR { ours[$1] = 1; next }
  /^[0-9a-f]+ <.*>:$/ { name = $2; gsub(/^<|>:$/, "", name); in_ours = (name in ours); next }
  in_ours && /%ymm/ { count++ }
  END { print count + 0 }' openh264-functions.txt -)
echo "ymm instructions of OpenH264 in the linked libavcodec: $ymm"
[ "$ymm" -ge 3000 ] || { echo "OpenH264's AVX2 code is missing from libavcodec" >&2; exit 1; }
rm -rf "$pfx"
make install
lic=$pfx/share/licenses
mkdir -p "$lic"
cp ../src/COPYING.LGPLv2.1 "$lic/"
cp ../dav1d-src/COPYING "$lic/dav1d-COPYING"
cp ../openh264-src/LICENSE "$lic/openh264-LICENSE"
# nv-codec-headers has no licence file: each header opens with its licence, the first comment of the
# file.
sed '/\*\//q' "$top/nv-codec-headers-prefix/include/ffnvcodec/nvEncodeAPI.h" > "$lic/nv-codec-headers-LICENSE"
# libstdc++ and libgcc are under the GPL with the GCC Runtime Library Exception, which lets what they
# are linked into keep its own licence.
grep -E '^(Enabled|External|Hardware|License|Libraries)' -A12 configure.out > "$pfx/share/configure-summary.txt" || true
echo "install took $(( $(date +%s) - t2 )) s"

echo "--- installed $pfx"
ls -l "$pfx" "$pfx/lib" "$lic"
echo "--- what each library needs"
for f in "$pfx"/lib/lib*.so.*; do
  [ -L "$f" ] && continue
  echo "$(basename "$f"): $(objdump -p "$f" | sed -n 's/^\s*NEEDED\s*//p' | tr '\n' ' ')"
done
echo "--- buildconf"
grep -A3 -E '^(Enabled decoders|Enabled parsers|Enabled hwaccels|Enabled encoders|Enabled filters|External libraries providing hardware|License)' configure.out || true
# The patches are in: the help text of an option each adds is in libavcodec.
echo "libavcodec has the patch's filler option: $(grep -c -a 'Pad constant-bitrate output with filler data' "$pfx"/lib/libavcodec.so.*.*.* || true)"
echo "libavcodec has the patch's reconfig_idr option: $(grep -c -a 'Reset the encoder and force an IDR' "$pfx"/lib/libavcodec.so.*.*.* || true)"
echo "libavcodec has the patch's scene_change_detect option: $(grep -c -a 'enable scene change detection' "$pfx"/lib/libavcodec.so.*.*.* || true)"
echo "done $(date -Is)"
