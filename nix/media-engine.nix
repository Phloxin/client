# The native media engine's sidecar, pylon-media-host, with the `capture` feature (the `screen`
# and `pattern` sources and the hardware encoder). Its inputs are what
# native/media-engine/shell.nix lists. The app finds it at media-engine/pylon-media-host beside
# itself (nix/package.nix copies it there).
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
in
rustPlatform.buildRustPackage {
  pname = "pylon-media-host";
  version = (lib.importTOML ../native/media-engine/pylon-media-host/Cargo.toml).package.version;

  # The workspace sits at native/media-engine and reaches ../../../pylon-e2ee and
  # ../../audio-capture-core from pylon-media, so the source keeps the repository's layout from
  # its root
  src = lib.fileset.toSource {
    root = ../.;
    fileset = lib.fileset.unions [
      ../native/audio-capture-core/Cargo.toml
      ../native/audio-capture-core/src
      ../native/media-engine/Cargo.toml
      ../native/media-engine/Cargo.lock
      ../native/media-engine/pylon-media/Cargo.toml
      ../native/media-engine/pylon-media/src
      ../native/media-engine/pylon-media/examples
      ../native/media-engine/pylon-media/testdata
      ../native/media-engine/pylon-media-host/Cargo.toml
      ../native/media-engine/pylon-media-host/src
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

  buildFeatures = [ "pylon-media-host/capture" ];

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

  # libopus is linked in statically: its licence text goes with the sidecar, from the opusic-sys
  # crate it was built from. No build without it.
  postInstall = ''
    licences=( "$cargoDeps"/opusic-sys-*/opus/COPYING )
    if [ "''${#licences[@]}" -ne 1 ] || [ ! -f "''${licences[0]}" ]; then
      echo "libopus's COPYING not found in the vendored opusic-sys: ''${licences[*]}" >&2
      exit 1
    fi
    install -Dm644 "''${licences[0]}" $out/share/licenses/pylon-media-host/libopus-COPYING
  '';

  passthru = { inherit ffmpeg; };

  meta = {
    description = "Pylon's native media engine sidecar";
    mainProgram = "pylon-media-host";
    platforms = lib.platforms.linux;
  };
}
