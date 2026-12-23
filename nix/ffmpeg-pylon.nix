# Our FFmpeg: nixpkgs' ffmpeg-headless with ffmpeg-vaapi-rate-change.patch (a changed bit_rate,
# rc_buffer_size or framerate reaches the open VA-API encoder, and a `filler` option),
# nvenc-reconfig-no-idr.patch (a `reconfig_idr` option on `h264_nvenc` so bitrate and framerate
# changes reconfigure the open encoder without resetting it or forcing an IDR), and OpenH264, the
# H264 encoder in software, patched by ffmpeg-openh264-reconfig.patch (a changed bit_rate,
# rc_max_rate or framerate reaches the open libopenh264 encoder, and a `scene_change_detect` option).
# What the media engine's `encode`, `capture` and `decode` features link. One definition for the
# engine's dev shell (native/media-engine/shell.nix) and the client's package
# (nix/media-engine.nix).
#
# Built without Opus, like the lean FFmpeg the AppImage, deb and Windows installer ship: the engine
# links its own libopus statically, and a libavcodec that loads a shared libopus as well would have
# its Opus references bound to the engine's copy.
#
# The mjpeg decoder, NVIDIA's NVDEC (h264_nvdec, vp9_nvdec) and NVENC (h264_nvenc) are in nixpkgs'
# ffmpeg-headless as it is; the lean builds enable each by name.
{ ffmpeg-headless }:
let
  # nixpkgs' package (an older release, built by meson as a shared library) made into what the lean
  # builds link: the same release, built by OpenH264's own Makefile with its AVX2 assembly, as a
  # static library, so that it is inside libavcodec and no libopenh264 is loaded at run time. On
  # another processor than x86 the Makefile does not look at HAVE_AVX2.
  staticOpenh264 =
    openh264:
    openh264.overrideAttrs (old: {
      version = "2.7.0";
      src = old.src.override { hash = "sha256-Elcd//UfC928mFXBwYN3L/+XegZ5aXoa/he/2Qw7YaQ="; };
      # nixpkgs' patch is for meson on FreeBSD.
      patches = [ ];
      outputs = [ "out" ];
      # Of nixpkgs' tools only the assembler: meson, ninja and pkg-config would take over the phases.
      nativeBuildInputs = builtins.filter (p: (p.pname or "") == "nasm") old.nativeBuildInputs;
      buildInputs = [ ];
      enableParallelBuilding = true;
      makeFlags = [
        "PREFIX=${placeholder "out"}"
        "BUILDTYPE=Release"
        "USE_ASM=Yes"
        "HAVE_AVX2=Yes"
      ];
      # What its pkg-config file tells FFmpeg to link with it (makeFlags would split it at the space).
      preBuild = ''
        makeFlagsArray+=("STATIC_LDFLAGS=-lstdc++ -lm")
      '';
      buildFlags = [ "libopenh264.a" ];
      installTargets = [ "install-static" ];
      postInstall = ''
        install -Dm644 LICENSE "$out/share/licenses/openh264/LICENSE"
      '';
    });
in
(ffmpeg-headless.override (nixpkgs: {
  withOpus = false;
  withOpenh264 = true;
  openh264 = staticOpenh264 nixpkgs.openh264;
})).overrideAttrs
  (old: {
    pname = "ffmpeg-pylon";
    patches = (old.patches or [ ]) ++ [
      ../native/media-engine/ffmpeg-vaapi-rate-change.patch
      ../native/media-engine/nvenc-reconfig-no-idr.patch
      ../native/media-engine/ffmpeg-openh264-reconfig.patch
    ];
    doCheck = false;
    # The AVX2 code of OpenH264 is in the library that was just linked, not only in the archive: the
    # instructions on ymm registers inside the functions the archive defines, counted before the
    # symbols are stripped. A build without the assembly has none, and encodes three to four times
    # slower. (FFmpeg has AVX2 code of its own, which is not counted.)
    postBuild = (old.postBuild or "") + ''
      if [ "$(uname -m)" = x86_64 ]; then
        nm "$(pkg-config --variable=libdir openh264)/libopenh264.a" 2>/dev/null |
          awk '$2 ~ /^[Tt]$/ { print $3 }' | sort -u > openh264-functions.txt
        ymm=$(objdump -d --no-show-raw-insn libavcodec/libavcodec.so | awk '
          NR == FNR { ours[$1] = 1; next }
          /^[0-9a-f]+ <.*>:$/ { name = $2; gsub(/^<|>:$/, "", name); in_ours = (name in ours); next }
          in_ours && /%ymm/ { count++ }
          END { print count + 0 }' openh264-functions.txt -)
        echo "ymm instructions of OpenH264 in the linked libavcodec: $ymm"
        [ "$ymm" -ge 3000 ] || { echo "OpenH264's AVX2 code is missing from libavcodec" >&2; exit 1; }
      fi
    '';
    postInstall = (old.postInstall or "") + ''
      install -Dm644 "$(pkg-config --variable=prefix openh264)/share/licenses/openh264/LICENSE" \
        "$out/share/licenses/openh264-LICENSE"
    '';
  })
