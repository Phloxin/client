# Stages the native Windows client, LGPL FFmpeg DLLs, CEF helper/runtime,
# and licence texts into a fresh directory ready for `electron-builder --prepackaged`,
# and optionally builds the NSIS installer + `latest.yml`.
#
# Usage:
#   powershell -NoProfile -ExecutionPolicy Bypass -File native\packaging\stage-windows.ps1 [options]
param(
    [string]$OutDir = '',
    [string]$FfmpegDir = $env:FFMPEG_DIR,
    [string]$CefDir = '',
    [string]$ClientBin = '',
    [string]$HelperDir = '',
    [string]$ElectronBuilder = '',
    [string]$Compression = '',
    [switch]$Build
)

$ErrorActionPreference = 'Stop'

$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$repo = (Resolve-Path (Join-Path $here '..\..')).Path

if (-not $OutDir) { $OutDir = Join-Path $here 'out\windows' }
if (-not $ClientBin) { $ClientBin = Join-Path $repo 'native\client\target\release\pylon-client.exe' }
if (-not $HelperDir) { $HelperDir = Join-Path $repo 'native\web\target\release' }

# Read package version strictly from native\client\pylon-client\Cargo.toml.
$clientCargoPath = Join-Path $repo 'native\client\pylon-client\Cargo.toml'
$inPkg = $false
$version = ''
foreach ($line in Get-Content $clientCargoPath) {
    if ($line -match '^\[package\]') { $inPkg = $true; continue }
    if ($line -match '^\[') { $inPkg = $false; continue }
    if ($inPkg -and $line -match '^\s*version\s*=\s*"([^"]+)"') {
        $version = $Matches[1]
        break
    }
}
if (-not $version) { throw "Failed to read version from $clientCargoPath" }

# Read pinned CEF version from native\web\Cargo.lock (`cef-dll-sys` version after `+`).
$webLockPath = Join-Path $repo 'native\web\Cargo.lock'
$inLockPkg = $false
$isCef = $false
$cefVersion = ''
foreach ($line in Get-Content $webLockPath) {
    $trimmed = $line.Trim()
    if ($trimmed -eq '[[package]]') { $inLockPkg = $true; $isCef = $false; continue }
    if ($inLockPkg -and $trimmed -eq 'name = "cef-dll-sys"') { $isCef = $true; continue }
    if ($isCef -and $trimmed -match '^version\s*=\s*"[^+]+\+([^"]+)"$') {
        $cefVersion = $Matches[1]
        break
    }
}
if (-not $cefVersion) { throw "Failed to read cef-dll-sys version from $webLockPath" }

if (-not $FfmpegDir) { throw 'Missing FFmpeg prefix: pass -FfmpegDir <prefix> or set FFMPEG_DIR' }
$FfmpegDir = (Resolve-Path $FfmpegDir).Path

if (-not $CefDir) {
    $candidate = Join-Path $repo "native\web\cef\$cefVersion\cef_windows_x86_64"
    if (Test-Path $candidate) { $CefDir = $candidate } else { $CefDir = $HelperDir }
}
$CefDir = (Resolve-Path $CefDir).Path

if (-not (Test-Path $ClientBin)) { throw "Missing client binary: $ClientBin" }
$helperExe = Join-Path $HelperDir 'pylon_web_helper.exe'
$helperDll = Join-Path $HelperDir 'pylon_web_helper.dll'
if (-not (Test-Path $helperExe)) { throw "Missing helper executable: $helperExe" }
if (-not (Test-Path $helperDll)) { throw "Missing helper DLL: $helperDll" }

$ffmpegBin = Join-Path $FfmpegDir 'bin'
$ffmpegDlls = @(Get-ChildItem $ffmpegBin -Filter '*.dll' -File -ErrorAction Stop)
if ($ffmpegDlls.Count -eq 0) { throw "No FFmpeg DLLs found in $ffmpegBin" }
$ffmpegLicences = Join-Path $FfmpegDir 'share\licenses'
if (-not (Test-Path (Join-Path $ffmpegLicences 'COPYING.LGPLv2.1'))) {
    throw "Missing $ffmpegLicences\COPYING.LGPLv2.1"
}

# Verify pylon_web_helper.exe matches CEF's bootstrap.exe when available.
$bootstrapExe = Join-Path $CefDir 'bootstrap.exe'
if (Test-Path $bootstrapExe) {
    $helperHash = (Get-FileHash -Algorithm SHA256 $helperExe).Hash
    $bootHash = (Get-FileHash -Algorithm SHA256 $bootstrapExe).Hash
    if ($helperHash -ne $bootHash) {
        throw "pylon_web_helper.exe SHA-256 ($helperHash) does not match bootstrap.exe ($bootHash)"
    }
}

# Locate licence texts for static Rust crates bundled into pylon-client.
$hostTriple = ((cmd /c 'rustc -vV' | Where-Object { $_ -like 'host: *' }) -replace '^host: ', '').Trim()
$metadataErr = [System.IO.Path]::GetTempFileName()
Push-Location (Join-Path $repo 'native\client')
try {
    $metadata = cmd /c "cargo metadata --format-version 1 --locked --filter-platform $hostTriple 2>""$metadataErr"""
    if ($LASTEXITCODE -ne 0) { throw "cargo metadata failed (${LASTEXITCODE}): $(Get-Content -Raw $metadataErr)" }
} finally {
    Pop-Location
    Remove-Item $metadataErr -ErrorAction SilentlyContinue
}
$packages = @((($metadata -join "`n") | ConvertFrom-Json).packages)
function Get-CrateLicence([string]$Crate, [string]$RelPath) {
    $found = @($packages | Where-Object { $_.name -eq $Crate })
    if ($found.Count -ne 1) { throw "Expected 1 $Crate crate in metadata, found $($found.Count)" }
    $path = Join-Path (Split-Path -Parent $found[0].manifest_path) $RelPath
    if (-not (Test-Path $path)) { throw "Missing crate licence file: $path" }
    $path
}
$opusLicence = Get-CrateLicence 'opusic-sys' 'opus\COPYING'
$sonoraLicence = Get-CrateLicence 'sonora' 'LICENSE'
$nnnoiselessLicence = Get-CrateLicence 'nnnoiseless' 'COPYING'

# Start from a completely fresh staging directory.
if (Test-Path $OutDir) { Remove-Item $OutDir -Recurse -Force }
$appDir = Join-Path $OutDir 'app'
$cefStage = Join-Path $appDir "cef\$cefVersion"
New-Item -ItemType Directory -Force (Join-Path $cefStage 'locales') | Out-Null
New-Item -ItemType Directory -Force (Join-Path $appDir 'resources') | Out-Null
New-Item -ItemType Directory -Force (Join-Path $appDir 'licenses') | Out-Null
New-Item -ItemType Directory -Force (Join-Path $OutDir 'build') | Out-Null

# 1. Main executable (must be named pylon.exe for shortcuts, pins, and startup entry).
Copy-Item $ClientBin (Join-Path $appDir 'pylon.exe')

# 2. Bundled LGPL FFmpeg DLLs.
foreach ($dll in $ffmpegDlls) {
    Copy-Item $dll.FullName (Join-Path $appDir $dll.Name)
}
foreach ($reqPrefix in 'avcodec-', 'avfilter-', 'avutil-', 'avformat-', 'swresample-') {
    if (-not (Get-ChildItem $appDir -Filter "${reqPrefix}*.dll" -File)) {
        throw "Missing required FFmpeg DLL matching ${reqPrefix}*.dll in $appDir"
    }
}

# 3. CEF helper and runtime files (en-US.pak locale only; no chrome-sandbox).
Copy-Item $helperExe (Join-Path $cefStage 'pylon_web_helper.exe')
Copy-Item $helperDll (Join-Path $cefStage 'pylon_web_helper.dll')

$cefRuntimeFiles = @(
    'chrome_100_percent.pak',
    'chrome_200_percent.pak',
    'chrome_elf.dll',
    'CREDITS.html',
    'd3dcompiler_47.dll',
    'dxcompiler.dll',
    'icudtl.dat',
    'libcef.dll',
    'resources.pak',
    'v8_context_snapshot.bin',
    'vk_swiftshader.dll',
    'vk_swiftshader_icd.json',
    'vulkan-1.dll'
)
foreach ($item in $cefRuntimeFiles) {
    $src = Join-Path $CefDir $item
    if (-not (Test-Path $src)) { throw "Missing CEF runtime file: $src" }
    Copy-Item $src (Join-Path $cefStage $item)
}
$optionalDxil = Join-Path $CefDir 'dxil.dll'
if (Test-Path $optionalDxil) {
    Copy-Item $optionalDxil (Join-Path $cefStage 'dxil.dll')
}
$enUsPak = Join-Path $CefDir 'locales\en-US.pak'
if (-not (Test-Path $enUsPak)) { throw "Missing CEF locale: $enUsPak" }
Copy-Item $enUsPak (Join-Path $cefStage 'locales\en-US.pak')

# 4. Licences and third-party notices.
Copy-Item (Join-Path $repo 'THIRD-PARTY-NOTICES.txt') (Join-Path $appDir 'THIRD-PARTY-NOTICES.txt')
Copy-Item (Join-Path $repo 'native\client\THIRD-PARTY-NOTICES.txt') (Join-Path $appDir 'licenses\NATIVE-CLIENT-NOTICES.txt')
Copy-Item (Join-Path $repo 'native\media-engine\windows\FFMPEG-NOTICE.txt') (Join-Path $appDir 'FFMPEG-NOTICE.txt')
Copy-Item (Join-Path $ffmpegLicences '*') (Join-Path $appDir 'licenses')
Copy-Item $opusLicence (Join-Path $appDir 'licenses\libopus-COPYING')
Copy-Item $sonoraLicence (Join-Path $appDir 'licenses\sonora-LICENSE')
Copy-Item $nnnoiselessLicence (Join-Path $appDir 'licenses\nnnoiseless-COPYING')

# 5. Minimal electron-builder project metadata and packaging resources.
$pkgJson = @{
    name        = 'pylon'
    version     = $version
    description = 'A desktop client for voice, video/screen-share, and text chat.'
    main        = 'index.js'
    author      = 'Phloxin'
    homepage    = 'https://github.com/Phloxin/client'
} | ConvertTo-Json -Depth 4
[IO.File]::WriteAllText((Join-Path $OutDir 'package.json'), $pkgJson)
[IO.File]::WriteAllText((Join-Path $OutDir 'index.js'), '')
Copy-Item (Join-Path $repo 'build\icon.ico') (Join-Path $OutDir 'build\icon.ico')
Copy-Item (Join-Path $repo 'build\icon.png') (Join-Path $OutDir 'build\icon.png')
Copy-Item (Join-Path $here 'nsis-hooks.nsh') (Join-Path $OutDir 'nsis-hooks.nsh')
Copy-Item (Join-Path $here 'electron-builder-native.yml') (Join-Path $OutDir 'electron-builder-native.yml')

Write-Host "Staged Windows native app v$version (CEF $cefVersion) into $OutDir"

if ($Build) {
    if (-not $ElectronBuilder) {
        $repoEb = Join-Path $repo 'node_modules\electron-builder\cli.js'
        if (Test-Path $repoEb) { $ElectronBuilder = $repoEb }
    }
    $ebArgs = @(
        '--win', 'nsis',
        '--x64',
        '--prepackaged', $appDir,
        '--projectDir', $OutDir,
        '--config', (Join-Path $OutDir 'electron-builder-native.yml'),
        '--publish', 'never'
    )
    if ($Compression) {
        $ebArgs += "-c.compression=$Compression"
    }

    if ($ElectronBuilder -and $ElectronBuilder.EndsWith('.js')) {
        & node $ElectronBuilder @ebArgs
    } elseif ($ElectronBuilder) {
        & $ElectronBuilder @ebArgs
    } else {
        & electron-builder @ebArgs
    }
    if ($LASTEXITCODE -ne 0) { throw "electron-builder failed with exit code $LASTEXITCODE" }

    Get-ChildItem (Join-Path $OutDir 'dist') -File | ForEach-Object {
        Write-Host ("  {0}  {1}" -f $_.Name, $_.Length)
    }
}
