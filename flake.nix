{
  description = "Pylon desktop client";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

    # Source for the E2EE worker's WASM. Flakes fetched as github: tarballs
    # don't include git submodules, so this pins the same commit as the
    # pylon-e2ee submodule. Bump the rev whenever the submodule moves.
    pylon-e2ee = {
      url = "github:Phloxin/pylon-e2ee-v1/9667e27cea554e3fa3d98de37b688d632af6ff1f";
      flake = false;
    };

    # Our str0m fork for the native media engine's sidecar, the same commit as the
    # native/media-engine/vendor/str0m submodule (flakes don't carry git submodules,
    # as above). Bump the rev whenever the submodule moves.
    str0m = {
      url = "github:Phloxin/str0m/ee2d300570589b4fe79083e5d8aa43f370ec4cfa";
      flake = false;
    };

    # Pinned Rust 1.100.1 for the dev shell without moving nixpkgs (Electron 45 and FFmpeg stay fixed).
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      pylon-e2ee,
      str0m,
      rust-overlay,
    }:
    let
      systems = [
        "x86_64-linux"
        "aarch64-linux"
      ];
      forAllSystems =
        f: nixpkgs.lib.genAttrs systems (system: f nixpkgs.legacyPackages.${system});
      mkRustPlatform =
        pkgs:
        let
          rustOverlayPkgs = import nixpkgs {
            inherit (pkgs.stdenv.hostPlatform) system;
            overlays = [ rust-overlay.overlays.default ];
          };
          toolchain = rustOverlayPkgs.rust-bin.stable."1.100.1".minimal;
        in
        pkgs.makeRustPlatform {
          cargo = toolchain;
          rustc = toolchain;
        };
    in
    {
      packages = forAllSystems (pkgs: rec {
        pylon = pkgs.callPackage ./nix/package.nix {
          rustPlatform = mkRustPlatform pkgs;
          pylonE2eeSrc = pylon-e2ee;
          str0mSrc = str0m;
        };
        default = pylon;
      });

      overlays.default = final: prev: {
        pylon = final.callPackage ./nix/package.nix {
          rustPlatform = mkRustPlatform final;
          pylonE2eeSrc = pylon-e2ee;
          str0mSrc = str0m;
        };
      };

      devShells = forAllSystems (
        pkgs:
        let
          # Matches devDependencies electron ^45.5.0. Keep the two in sync.
          #
          # Chromium dlopens libva.so.2 at runtime for VAAPI. Without it the GPU
          # process silently falls back to software WebRTC codecs, which drops
          # the hardware H.264 profiles (notably High, 64001f) from the
          # advertised RTP capabilities — mediasoup then fails to consume High-
          # profile H.264 producers with "No compatible media codecs".
          electron = pkgs.symlinkJoin {
            name = "electron-vaapi-${pkgs.electron_45.version}";
            paths = [ pkgs.electron_45 ];
            nativeBuildInputs = [ pkgs.makeWrapper ];
            postBuild = ''
              wrapProgram "$out/bin/electron" \
                --prefix LD_LIBRARY_PATH : ${pkgs.lib.makeLibraryPath [ pkgs.libva ]}
            '';
            inherit (pkgs.electron_45) version;
          };

          # The binary npm downloads into node_modules/electron/dist is a
          # generic-glibc ELF that cannot run on NixOS. node_modules/electron
          # resolves ELECTRON_OVERRIDE_DIST_PATH + "/electron" instead, so hand it
          # a dist directory whose `electron` entry is the *wrapped* nixpkgs
          # binary — the wrapper exports the GTK/GIO gsettings-schema paths the
          # bare binary needs for native dialogs.
          electronDist = pkgs.runCommand "electron-${electron.version}-dist" { } ''
            mkdir -p "$out"
            ln -s ${electron}/libexec/electron/* "$out"/
            rm "$out/electron"
            ln -s ${electron}/bin/electron "$out/electron"
          '';

          # The FFmpeg the app links (software decoders: its own h264 and vp9, libdav1d for
          # AV1), so native/media-engine's `decode` feature builds and its tests run in this
          # shell. ffmpeg-sys-next finds it through pkg-config (the .dev output).
          ffmpeg = import ./nix/ffmpeg-pylon.nix { inherit (pkgs) ffmpeg-headless; };

          # What CEF's prebuilt libcef.so (native/web's helper) links and loads. In a variable of its
          # own: nothing else in this shell is to find these.
          cefRuntimeLibs = pkgs.lib.makeLibraryPath (
            with pkgs;
            [
              glib
              nss
              nspr
              atk
              at-spi2-atk
              at-spi2-core
              cups
              dbus
              libdrm
              expat
              libxkbcommon
              libgbm
              pango
              cairo
              alsa-lib
              libGL
              udev
              libxcb
              libx11
              libxcomposite
              libxdamage
              libxext
              libxfixes
              libxrandr
              libxshmfence
              stdenv.cc.cc.lib
              libva
              vulkan-loader
              wayland
              pipewire
              libpulseaudio
            ]
          );

          rustOverlayPkgs = import nixpkgs {
            inherit (pkgs.stdenv.hostPlatform) system;
            overlays = [ rust-overlay.overlays.default ];
          };
          rustToolchain = rustOverlayPkgs.rust-bin.stable."1.100.1".default.override {
            extensions = [
              "rust-src"
              "clippy"
              "rustfmt"
            ];
          };
        in
        {
          default = pkgs.mkShell {
            nativeBuildInputs = with pkgs; [
              nodejs_22 # package.json engines: >=22.12 <25
              electron # dev/build tooling that shells out to `electron`
              pkg-config

              # native/audio-capture (Rust napi module, PipeWire capture)
              rustToolchain
              rustPlatform.bindgenHook # LIBCLANG_PATH for pipewire-sys / libspa-sys
              cmake # native/media-engine's `audio` feature builds the libopus opusic-sys carries

              # node-gyp, for when uiohook-napi compiles instead of using a prebuild
              python3
              gnumake
            ];

            buildInputs = with pkgs; [
              pipewire # libpipewire-0.3 + libspa headers for native/audio-capture
              ffmpeg # libavcodec for native/media-engine's `decode` feature
              ffmpeg.dev
              libva # native/media-engine's `decode` asks the VA driver which codecs it decodes
              libglvnd # libEGL, linked by native/media-engine's `capture` (the DMA-BUF modifiers the GPU takes)
              fontconfig # GPUI 0.3 Linux text & font discovery
              freetype # GPUI 0.3 Linux glyph rasterization
              libxkbcommon # GPUI 0.3 Wayland keyboard handling
              wayland # GPUI 0.3 + pylon-video-layer Wayland client
              vulkan-loader # GPUI 0.3 wgpu Vulkan backend
              libx11 # uiohook-napi links -lX11 -lXtst -lXrandr -lXt
              libxtst
              libxrandr
              libxt
            ];

            # electron-vite (dev/preview) resolves the binary itself and only
            # honours ELECTRON_EXEC_PATH; the rest of the tooling (electron-builder,
            # electron-rebuild, anything doing require('electron')) goes through
            # node_modules/electron, which honours ELECTRON_OVERRIDE_DIST_PATH.
            ELECTRON_EXEC_PATH = "${electron}/bin/electron";
            ELECTRON_OVERRIDE_DIST_PATH = "${electronDist}";

            CEF_RUNTIME_LIBS = cefRuntimeLibs;

            shellHook = ''
              export LD_LIBRARY_PATH="${pkgs.lib.makeLibraryPath (with pkgs; [ wayland libxkbcommon vulkan-loader fontconfig freetype ])}''${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
              echo "pylon dev shell — node $(node --version), electron ${electron.version}"
            '';
          };
        }
      );
    };
}
