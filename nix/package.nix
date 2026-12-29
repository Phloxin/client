# Native Pylon desktop client package for NixOS / Nix.
#
# Builds `pylon-client` (linked against our patched LGPL FFmpeg) and `pylon-web-helper`,
# fetches the pinned prebuilt CEF minimal archive matching `native/web/Cargo.lock`, patches
# ELF RUNPATHs so neither the client nor the helper relies on wrapper `LD_LIBRARY_PATH`
# pollution, and installs `bin/pylon`, desktop entry (`app.pylon.client.desktop`), icon,
# and third-party licence texts.
{
  lib,
  stdenv,
  fetchurl,
  fetchFromGitHub,
  rustPlatform,
  callPackage,
  autoPatchelfHook,
  makeWrapper,
  makeDesktopItem,
  copyDesktopItems,
  patchelf,
  pkg-config,
  cmake,
  # Media, graphics, Wayland, and font dependencies for pylon-client
  libva,
  libdrm,
  pipewire,
  libglvnd,
  fontconfig,
  freetype,
  libxkbcommon,
  wayland,
  vulkan-loader,
  # CEF runtime dependencies (libcef.so NEEDED + dlopen)
  glib,
  nss,
  nspr,
  atk,
  at-spi2-atk,
  at-spi2-core,
  cups,
  dbus,
  expat,
  libgbm,
  pango,
  cairo,
  alsa-lib,
  libGL,
  udev,
  libxcb,
  libx11,
  libxcomposite,
  libxdamage,
  libxext,
  libxfixes,
  libxrandr,
  libxshmfence,
  libpulseaudio,
  # Submodule sources (flakes fetched as github: tarballs omit git submodules)
  pylonE2eeSrc,
  str0mSrc,
  gpuiSrc ? fetchFromGitHub {
    owner = "Phloxin";
    repo = "gpui";
    rev = "f5236de0ed0e8239377fbd0725a7bdd47004c264";
    hash = "sha256-Xog1i/6UemlyhuXwrR26goa0V4uy1oR64/ge/Y3rDm4=";
  },
  preferScreenshareCodec ? null,
  # disableHardwareEncode: true turns VA-API video encoding off entirely
  disableHardwareEncode ? false,
}:

let
  clientVersion = (lib.importTOML ../native/client/pylon-client/Cargo.toml).package.version;

  # Parse pinned CEF version from native/web/Cargo.lock (`cef-dll-sys` version after `+`).
  webLock = lib.importTOML ../native/web/Cargo.lock;
  cefDllSysPkg = lib.findFirst (p: p.name == "cef-dll-sys") (throw "pylon: cef-dll-sys is missing from native/web/Cargo.lock") webLock.package;
  lockCefVersion =
    let
      parts = lib.splitString "+" cefDllSysPkg.version;
    in
    if builtins.length parts >= 2 then
      builtins.elemAt parts 1
    else
      throw "pylon: cef-dll-sys version lacks '+<cef_version>': ${cefDllSysPkg.version}";

  # Pinned Spotify CEF minimal binary archives matching native/web/Cargo.lock.
  cefVersion = "158.0.7";
  cefFullVersion = "${cefVersion}+g8900448+chromium-158.0.8127.108";
  cefArchives = {
    x86_64-linux = {
      cefArch = "linux64";
      osArch = "cef_linux_x86_64";
      sha1 = "8254a68ce46a6eff19c76ad964dcab5f5d50b02d";
      hash = "sha256-wwANHEBdCD7MhgeQihwhGh6gacIIoSneMtH99GI4EIU=";
    };
    aarch64-linux = {
      cefArch = "linuxarm64";
      osArch = "cef_linux_aarch64";
      sha1 = "3631929f252895b585ed044fa4c3ee26d1d6727d";
      hash = "sha256-25j/ziLcdtXK3Epco98LhhoXUV1ZfQURLHlmURNS5AU=";
    };
  };
  cefTarget =
    cefArchives.${stdenv.hostPlatform.system}
      or (throw "pylon: unsupported Linux architecture for CEF: ${stdenv.hostPlatform.system}");
  cefArchiveName = "cef_binary_${cefFullVersion}_${cefTarget.cefArch}_minimal.tar.bz2";
  cefSrc = fetchurl {
    url = "https://cef-builds.spotifycdn.com/${cefArchiveName}";
    inherit (cefTarget) hash;
  };

  cefRuntimeLibs = [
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
    libglvnd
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
    fontconfig
    freetype
  ];

  # Prebuilt CEF archive unpacked into the layout expected by `cef-dll-sys` (`CEF_PATH`),
  # with ELF RUNPATHs patched for NixOS and `chrome-sandbox` removed.
  cefDir = stdenv.mkDerivation {
    pname = "pylon-cef";
    version = cefVersion;
    src = cefSrc;

    nativeBuildInputs = [
      autoPatchelfHook
    ];
    buildInputs = cefRuntimeLibs;
    # Keep $ORIGIN and dlopen runtime libs (Vulkan, VA-API, Wayland, GL, PipeWire/Pulse)
    # on libcef.so and sibling CEF shared libraries via appendRunpaths (autoPatchelfHook
    # applies runtimeDependencies only to executables, whereas appendRunpaths applies to
    # shared libraries too) so the helper never needs LD_LIBRARY_PATH in its environment.
    runtimeDependencies = cefRuntimeLibs;
    appendRunpaths = [ "$ORIGIN" ] ++ map (pkg: "${lib.getLib pkg}/lib") cefRuntimeLibs;

    dontConfigure = true;
    dontBuild = true;
    dontStrip = true;

    installPhase = ''
      runHook preInstall

      dest="$out/${cefVersion}/${cefTarget.osArch}"
      mkdir -p "$dest"

      cp -r Release/* "$dest/"
      cp -r Resources/* "$dest/"
      cp -r CMakeLists.txt cmake include libcef_dll CREDITS.html "$dest/"

      # Never ship chrome-sandbox; Pylon uses unprivileged user namespaces.
      rm -f "$dest/chrome-sandbox"

      cat >"$dest/archive.json" <<'EOF'
      {
        "type": "minimal",
        "name": "${cefArchiveName}",
        "sha1": "${cefTarget.sha1}"
      }
      EOF

      runHook postInstall
    '';

    postFixup = ''
      dest="$out/${cefVersion}/${cefTarget.osArch}"
      # Strip ~1.2 GB of debug symbols from Spotify's prebuilt CEF shared libraries.
      for so in "$dest"/libcef.so "$dest"/libvk_swiftshader.so "$dest"/libvulkan.so.1; do
        if [ -f "$so" ]; then
          strip --strip-unneeded "$so"
        fi
      done
    '';
  };

  ffmpeg = callPackage ./ffmpeg-pylon.nix { };
  dav1d =
    lib.findFirst (p: (p.pname or "") == "dav1d")
      (throw "pylon: ffmpeg-pylon links no dav1d, whose licence text must be shipped")
      ffmpeg.buildInputs;

  # Shared path dependencies referenced by both native/web and native/client workspaces.
  sharedWorkspaceFiles = [
    ../native/audio-capture-core/Cargo.toml
    ../native/audio-capture-core/src
    ../native/activities/Cargo.toml
    ../native/activities/pylon-activities-api
    ../native/activities/pylon-activities-bundles
    ../native/activities/pylon-activities-core
    ../native/media-engine/Cargo.toml
    ../native/media-engine/pylon-media
    ../native/media-engine/pylon-video-count
    ../native/media-engine/pylon-video-output
    ../native/voice/Cargo.toml
    ../native/voice/pylon-call-api
    ../native/voice/pylon-call-core
    ../native/voice/pylon-chat-api
    ../native/voice/pylon-chat-core
    ../native/voice/pylon-voice-audio
    ../native/voice/pylon-voice-capture
    ../native/voice/pylon-voice-cli
    ../native/voice/pylon-voice-e2ee
    ../native/voice/pylon-voice-playout
    ../native/voice/pylon-voice-signal
  ];

  # Off-screen CEF helper binary (`pylon-web-helper`).
  webHelper = rustPlatform.buildRustPackage {
    pname = "pylon-web-helper";
    version = (lib.importTOML ../native/web/pylon-web-helper/Cargo.toml).package.version;

    src = lib.fileset.toSource {
      root = ../.;
      fileset = lib.fileset.unions (
        sharedWorkspaceFiles
        ++ [
          ../native/web/Cargo.toml
          ../native/web/Cargo.lock
          ../native/web/pylon-web-ipc
          ../native/web/pylon-web-host
          ../native/web/pylon-web-helper
        ]
      );
    };
    sourceRoot = "source/native/web";

    postUnpack = ''
      chmod u+w source source/native source/native/media-engine
      mkdir -p source/native/media-engine/vendor
      cp -r ${str0mSrc} source/native/media-engine/vendor/str0m
      cp -r ${pylonE2eeSrc} source/pylon-e2ee
      chmod -R u+w source/native/media-engine/vendor source/pylon-e2ee
    '';

    cargoLock.lockFile = ../native/web/Cargo.lock;
    cargoBuildFlags = [
      "-p"
      "pylon-web-helper"
      "--bin"
      "pylon-web-helper"
    ];

    CEF_PATH = "${cefDir}";
    CEF_RUNTIME_LIBS = lib.makeLibraryPath cefRuntimeLibs;

    # Keep aws-lc-sys (pulled in by download-cef/ureq build-dep) building vendored AWS-LC.
    dontCargoUseSystemLibs = true;

    nativeBuildInputs = [
      pkg-config
      cmake
      patchelf
    ];
    dontUseCmakeConfigure = true;
    buildInputs = cefRuntimeLibs;

    doCheck = false;

    postFixup = ''
      # $ORIGIN is already linked via build.rs; append Nix store runtime libs so libcef.so
      # and its dlopen dependencies resolve without LD_LIBRARY_PATH.
      patchelf --add-rpath ${lib.makeLibraryPath cefRuntimeLibs} "$out/bin/pylon-web-helper"
    '';
  };

  clientRuntimeLibs = [
    ffmpeg
    libva
    libdrm
    pipewire
    libglvnd
    fontconfig
    freetype
    libxkbcommon
    wayland
    vulkan-loader
  ];

  # Native GPUI client binary (`pylon-client`).
  pylonClient = rustPlatform.buildRustPackage {
    pname = "pylon-client";
    version = clientVersion;

    src = lib.fileset.toSource {
      root = ../.;
      fileset = lib.fileset.unions (
        sharedWorkspaceFiles
        ++ [
          ../build/icon.ico
          ../native/client/Cargo.toml
          ../native/client/Cargo.lock
          ../native/client/pylon-client
          ../native/client/pylon-client-host
          ../native/client/pylon-client-state
          ../native/client/pylon-emoji
          ../native/client/pylon-global-keys
          ../native/client/pylon-highlight
          ../native/client/pylon-markdown
          ../native/client/pylon-native-viewer
          ../native/client/pylon-ui
          ../native/client/pylon-video-layer
          ../native/web/Cargo.lock
          ../native/web/pylon-web-host
          ../native/web/pylon-web-ipc
        ]
      );
    };
    sourceRoot = "source/native/client";

    postUnpack = ''
      chmod u+w source source/native source/native/client source/native/media-engine
      mkdir -p source/native/client/vendor source/native/media-engine/vendor
      cp -r ${gpuiSrc} source/native/client/vendor/gpui
      cp -r ${str0mSrc} source/native/media-engine/vendor/str0m
      cp -r ${pylonE2eeSrc} source/pylon-e2ee
      chmod -R u+w source/native/client/vendor source/native/media-engine/vendor source/pylon-e2ee
    '';

    cargoLock = {
      lockFile = ../native/client/Cargo.lock;
      outputHashes = {
        "zed-font-kit-0.14.1-zed" = "sha256-KXygi0olNQi5yM8eaJVykNDtbPMDjT+cWPBF8UrtXR4=";
      };
    };

    cargoBuildFlags = [
      "-p"
      "pylon-client"
      "--bin"
      "pylon-client"
    ];

    # Keep aws-lc-sys building its vendored AWS-LC rather than nixpkgs' system lib.
    dontCargoUseSystemLibs = true;

    nativeBuildInputs = [
      pkg-config
      rustPlatform.bindgenHook
      cmake
      patchelf
    ];
    dontUseCmakeConfigure = true;

    buildInputs = clientRuntimeLibs ++ [ ffmpeg.dev ];

    doCheck = false;

    postInstall = ''
      install_licence() {
        local found=( $2 )
        if [ "''${#found[@]}" -ne 1 ] || [ ! -f "''${found[0]}" ]; then
          echo "$1 not found in vendored crates: ''${found[*]}" >&2
          exit 1
        fi
        install -Dm644 "''${found[0]}" "$out/share/licenses/pylon/$1"
      }
      install_licence libopus-COPYING "$cargoDeps/opusic-sys-*/opus/COPYING"
      install_licence sonora-LICENSE "$cargoDeps/sonora-[0-9]*/LICENSE"
      install_licence nnnoiseless-COPYING "$cargoDeps/nnnoiseless-[0-9]*/COPYING"
    '';

    postFixup = ''
      # Bake dlopen'd graphics/Wayland/font libraries into RUNPATH so no LD_LIBRARY_PATH
      # wrapper is needed (and external browsers spawned via xdg-open stay unpolluted).
      patchelf --add-rpath ${lib.makeLibraryPath clientRuntimeLibs} "$out/bin/pylon-client"
    '';
  };

  screenshareCodecs = [
    "H264"
    "AV1"
    "VP9"
  ];
  wrapperEnv =
    lib.optionals (preferScreenshareCodec != null) [
      "--set-default"
      "PREFER_SCREENSHARE_CODEC"
      preferScreenshareCodec
    ]
    ++ lib.optionals disableHardwareEncode [
      "--set-default"
      "VOIP_NO_HW_ENCODE"
      "1"
    ];
in
assert lib.assertMsg (lockCefVersion == cefVersion)
  "pylon: nix/package.nix pins CEF ${cefVersion}, but native/web/Cargo.lock pins ${lockCefVersion}";
assert lib.assertMsg
  (preferScreenshareCodec == null || builtins.elem preferScreenshareCodec screenshareCodecs)
  "pylon: preferScreenshareCodec must be one of ${lib.concatStringsSep ", " screenshareCodecs} or null, got \"${toString preferScreenshareCodec}\"";
stdenv.mkDerivation {
  pname = "pylon";
  version = clientVersion;

  dontUnpack = true;
  dontConfigure = true;
  dontBuild = true;
  dontStrip = true;
  dontPatchELF = true;

  nativeBuildInputs = [
    copyDesktopItems
    makeWrapper
  ];

  installPhase = ''
    runHook preInstall

    appDir="$out/libexec/pylon"
    cefOut="$appDir/cef/${cefVersion}"
    mkdir -p "$out/bin" "$cefOut/locales" "$appDir/licenses"

    install -Dm755 "${pylonClient}/bin/pylon-client" "$appDir/pylon"

    # Helper and pinned CEF runtime beside it so discover_helper finds <exe_dir>/cef/<ver>/pylon-web-helper.
    install -Dm755 "${webHelper}/bin/pylon-web-helper" "$cefOut/pylon-web-helper"
    cefSrcDir="${cefDir}/${cefVersion}/${cefTarget.osArch}"
    for item in \
      libcef.so \
      libvk_swiftshader.so \
      libvulkan.so.1 \
      vk_swiftshader_icd.json \
      icudtl.dat \
      resources.pak \
      chrome_100_percent.pak \
      chrome_200_percent.pak \
      v8_context_snapshot.bin \
      CREDITS.html
    do
      cp -a "$cefSrcDir/$item" "$cefOut/$item"
    done
    install -Dm644 "$cefSrcDir/locales/en-US.pak" "$cefOut/locales/en-US.pak"

    # Third-party notices and static dependency licences.
    install -Dm644 "${../THIRD-PARTY-NOTICES.txt}" "$appDir/THIRD-PARTY-NOTICES.txt"
    install -Dm644 "${../native/client/THIRD-PARTY-NOTICES.txt}" "$appDir/licenses/NATIVE-CLIENT-NOTICES.txt"
    install -m644 "${pylonClient}/share/licenses/pylon/"* "$appDir/licenses/"
    install -Dm644 "${dav1d.src}/COPYING" "$appDir/licenses/dav1d-COPYING"
    install -Dm644 "${ffmpeg.out}/share/licenses/openh264-LICENSE" "$appDir/licenses/openh264-LICENSE"

    # Icon and bin/pylon entry point.
    for size in 16x16 24x24 32x32 48x48 64x64 128x128 256x256 512x512; do
      install -Dm644 "${../build/icons}/$size.png" "$out/share/icons/hicolor/$size/apps/app.pylon.client.png"
    done

    ${if wrapperEnv == [ ] then ''
      ln -s ../libexec/pylon/pylon "$out/bin/pylon"
    '' else ''
      makeWrapper "$appDir/pylon" "$out/bin/pylon" ${lib.escapeShellArgs wrapperEnv}
    ''}

    runHook postInstall
  '';

  desktopItems = [
    (makeDesktopItem {
      name = "app.pylon.client";
      desktopName = "Pylon";
      comment = "A desktop client for voice, video/screen-share, and text chat.";
      exec = "pylon %u";
      icon = "app.pylon.client";
      startupWMClass = "app.pylon.client";
      mimeTypes = [ "x-scheme-handler/pylon" ];
      categories = [
        "Network"
        "InstantMessaging"
        "Chat"
      ];
    })
  ];

  passthru = {
    inherit
      ffmpeg
      cefDir
      webHelper
      pylonClient
      ;
  };

  meta = {
    description = "A desktop client for voice, video/screen-share, and text chat.";
    homepage = "https://github.com/Phloxin/client";
    mainProgram = "pylon";
    platforms = [
      "x86_64-linux"
      "aarch64-linux"
    ];
  };
}
