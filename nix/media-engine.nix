# The native media engine's sidecar, pylon-media-host, with the `capture` feature (the `screen`
# and `pattern` sources and the hardware encoder), the `voice` feature (a call's microphone and
# playout) and the `video` feature (received pictures decoded and handed out on the frame
# channel). Its inputs are what native/media-engine/shell.nix lists. The app finds it at
# media-engine/pylon-media-host beside itself (nix/package.nix copies it there).
{
  lib,
  rustPlatform,
  callPackage,
  pkg-config,
  libva,
  libdrm,
  pipewire,
  libglvnd,
  cmake,
  # The flake's pylon-e2ee and str0m inputs, standing in for the two submodules
  pylonE2eeSrc,
  str0mSrc,
}:

let
  ffmpeg = callPackage ./ffmpeg-pylon.nix { };
  # The dav1d this FFmpeg links for AV1 in software, found among its inputs so that its licence
  # text is the one of the build that is shipped. No build without it.
  dav1d =
    lib.findFirst (p: (p.pname or "") == "dav1d")
      (throw "pylon: the FFmpeg for the media engine links no dav1d, whose licence text is shipped")
      ffmpeg.buildInputs;
in
rustPlatform.buildRustPackage {
  pname = "pylon-media-host";
  version = (lib.importTOML ../native/media-engine/pylon-media-host/Cargo.toml).package.version;

  # The workspace sits at native/media-engine and reaches ../../../pylon-e2ee and
  # ../../audio-capture-core from pylon-media, and ../../voice/pylon-voice-audio from the host
  # (feature `voice`, with the two voice crates that one uses), so the source keeps the
  # repository's layout from its root
  src = lib.fileset.toSource {
    root = ../.;
    # Every crate of the workspace and every path dependency: cargo cannot load the workspace
    # without them. The library's examples are listed because its manifest names them; test
    # data is not, as no test is built here.
    fileset = lib.fileset.unions [
      ../native/audio-capture-core/Cargo.toml
      ../native/audio-capture-core/src
      ../native/media-engine/Cargo.toml
      ../native/media-engine/Cargo.lock
      ../native/media-engine/pylon-media/Cargo.toml
      ../native/media-engine/pylon-media/src
      ../native/media-engine/pylon-media/examples
      ../native/media-engine/pylon-media-host/Cargo.toml
      ../native/media-engine/pylon-media-host/src
      ../native/media-engine/pylon-video-output/Cargo.toml
      ../native/media-engine/pylon-video-output/src
      ../native/media-engine/pylon-video-count/Cargo.toml
      ../native/media-engine/pylon-video-count/src
      ../native/voice/pylon-voice-audio/Cargo.toml
      ../native/voice/pylon-voice-audio/src
      ../native/voice/pylon-voice-capture/Cargo.toml
      ../native/voice/pylon-voice-capture/src
      ../native/voice/pylon-voice-playout/Cargo.toml
      ../native/voice/pylon-voice-playout/src
    ];
  };
  sourceRoot = "source/native/media-engine";

  # Put the two submodules where the workspace expects them
  postUnpack = ''
    chmod u+w source source/native/media-engine
    mkdir -p source/native/media-engine/vendor
    cp -r ${str0mSrc} source/native/media-engine/vendor/str0m
    cp -r ${pylonE2eeSrc} source/pylon-e2ee
    chmod -R u+w source/native/media-engine/vendor source/pylon-e2ee
  '';

  cargoLock.lockFile = ../native/media-engine/Cargo.lock;

  buildFeatures = [
    "pylon-media-host/capture"
    "pylon-media-host/voice"
    "pylon-media-host/video"
  ];

  # nixpkgs 26.11's cargoSetupHook exports AWS_LC_SYS_USE_SYSTEM=1, which makes aws-lc-sys
  # refuse to build the AWS-LC it vendors. Keep the vendored one, the build str0m's crypto
  # is tested against. Older nixpkgs ignore the attribute.
  dontCargoUseSystemLibs = true;

  nativeBuildInputs = [
    pkg-config
    rustPlatform.bindgenHook # libclang for ffmpeg-sys-next and the pipewire crates
    cmake # opusic-sys builds the libopus it carries with it, linked statically
  ];
  # cmake is for that build script only: the package itself is not a CMake project
  dontUseCmakeConfigure = true;
  buildInputs = [
    ffmpeg
    libva
    libdrm
    pipewire
    libglvnd
  ];

  # The tests open the GPU's encoder
  doCheck = false;

  # libopus and the microphone's echo canceller and noise suppressor (sonora, nnnoiseless) are
  # linked in statically: their licence texts go with the sidecar, from the crates they were built
  # from. Sonora's six crates carry one identical text; the top-level crate's is shipped.
  # dav1d is linked into libavcodec: its text is the COPYING of its source, the file the staged
  # builds take from the release they build. OpenH264 is linked into libavcodec too: its text is
  # the one our FFmpeg installs from the source it built. No build without them.
  postInstall = ''
    install_licence() { # <name shipped> <glob of the file in the vendored crates>
      local found=( $2 )
      if [ "''${#found[@]}" -ne 1 ] || [ ! -f "''${found[0]}" ]; then
        echo "$1 not found in the vendored crates: ''${found[*]}" >&2
        exit 1
      fi
      install -Dm644 "''${found[0]}" "$out/share/licenses/pylon-media-host/$1"
    }
    install_licence libopus-COPYING "$cargoDeps/opusic-sys-*/opus/COPYING"
    install_licence sonora-LICENSE "$cargoDeps/sonora-[0-9]*/LICENSE"
    install_licence nnnoiseless-COPYING "$cargoDeps/nnnoiseless-[0-9]*/COPYING"
    install_licence dav1d-COPYING "${dav1d.src}/COPYING"
    install_licence openh264-LICENSE "${ffmpeg.out}/share/licenses/openh264-LICENSE"
  '';

  # The sidecar loads libEGL when a capture starts and does not depend on it, so the fix-up, which
  # drops from the run path every folder of a library the program does not depend on, would leave
  # it unfindable: every capture would then go through memory, with only a line in the log.
  postFixup = ''
    patchelf --add-rpath ${lib.getLib libglvnd}/lib $out/bin/pylon-media-host
  '';

  passthru = { inherit ffmpeg; };

  meta = {
    description = "Pylon's native media engine sidecar";
    mainProgram = "pylon-media-host";
    platforms = lib.platforms.linux;
  };
}
