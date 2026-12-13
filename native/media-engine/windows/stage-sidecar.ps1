# Builds the Windows sidecar and stages what the installer ships with it into native/media-engine/dist:
# pylon-media-host.exe, FFmpeg's DLLs beside
# it, and the licence texts (FFmpeg's and what is linked into its DLLs, and that of libopus, which
# is linked into the sidecar statically). electron-builder.yml copies that folder to <resources>/media-engine,
# where a packaged app looks for the sidecar (src/main/mediaEngineHost.js). Run by
# `npm run build:media-engine:win`; arguments after `--` reach this script:
#
#   npm run build:media-engine:win -- [-FfmpegDir <prefix>] [-TargetDir <dir>] [-LibclangPath <dir>] [-NoBuild]
#
#   -FfmpegDir     the FFmpeg install prefix of ffmpeg.md (ffmpeg-build.sh); default $env:FFMPEG_DIR
#   -TargetDir     cargo's target directory; default $env:CARGO_TARGET_DIR, else native/media-engine/target
#   -LibclangPath  LLVM's bin, for the bindings; default $env:LIBCLANG_PATH, else C:\Program Files\LLVM\bin
#   -NoBuild       stage the sidecar already in <TargetDir>\release, do not run build-sidecar.ps1
#
# The folder is emptied first, except its tracked .gitkeep. After staging, the sidecar must answer
# `hello` from that folder with no FFmpeg on PATH (Windows looks for DLLs beside the program first)
# and list an audio backend, and neither it nor a DLL beside it may import an Opus DLL, or the
# script fails. Needs MSVC's dumpbin, found with vswhere, for that check.
param(
    [string]$FfmpegDir = $env:FFMPEG_DIR,
    [string]$TargetDir = $env:CARGO_TARGET_DIR,
    [string]$LibclangPath = $env:LIBCLANG_PATH,
    [switch]$NoBuild
)
$ErrorActionPreference = 'Stop'
$engine = Split-Path -Parent $PSScriptRoot
$dist = Join-Path $engine 'dist'
if (-not $FfmpegDir) { throw 'no FFmpeg: pass -FfmpegDir <prefix> or set FFMPEG_DIR (windows\ffmpeg.md)' }
$FfmpegDir = (Resolve-Path $FfmpegDir).Path
if (-not $TargetDir) { $TargetDir = Join-Path $engine 'target' }
if (-not $LibclangPath) { $LibclangPath = 'C:\Program Files\LLVM\bin' }
$release = Join-Path $TargetDir 'release'
$exe = Join-Path $release 'pylon-media-host.exe'

if (-not $NoBuild) {
    # build-sidecar.ps1 throws on a failed build; its own output is cargo's.
    & (Join-Path $PSScriptRoot 'build-sidecar.ps1') -FfmpegDir $FfmpegDir -TargetDir $TargetDir -LibclangPath $LibclangPath
}
if (-not (Test-Path $exe)) { throw "no sidecar at $exe" }
$dlls = @(Get-ChildItem (Join-Path $FfmpegDir 'bin') -Filter *.dll)
if (-not $dlls) { throw "no FFmpeg DLLs in $FfmpegDir\bin" }
$licences = Join-Path $FfmpegDir 'share\licenses'
if (-not (Test-Path (Join-Path $licences 'COPYING.LGPLv2.1'))) {
    throw "no $licences\COPYING.LGPLv2.1 (an FFmpeg prefix from the current ffmpeg-build.sh has it)"
}
# libopus's licence text, from the opusic-sys crate the sidecar was built with: cargo says where
# that crate's source is. Through cmd, with cargo's stderr in a file: PowerShell 5 would turn it
# into errors.
$hostTriple = ((cmd /c 'rustc -vV' | Where-Object { $_ -like 'host: *' }) -replace '^host: ', '')
$metadataErr = [System.IO.Path]::GetTempFileName()
Push-Location $engine
try {
    $metadata = cmd /c "cargo metadata --format-version 1 --locked --features pylon-media-host/capture --filter-platform $hostTriple 2>""$metadataErr"""
    if ($LASTEXITCODE -ne 0) { throw "cargo metadata failed with ${LASTEXITCODE}: $(Get-Content -Raw $metadataErr)" }
} finally {
    Pop-Location
    Remove-Item $metadataErr -ErrorAction SilentlyContinue
}
$opus = @((($metadata -join "`n") | ConvertFrom-Json).packages | Where-Object { $_.name -eq 'opusic-sys' })
if ($opus.Count -ne 1) { throw "$($opus.Count) opusic-sys crates in the build" }
$opusLicence = Join-Path (Split-Path -Parent $opus[0].manifest_path) 'opus\COPYING'
if (-not (Test-Path $opusLicence)) { throw "no libopus licence text at $opusLicence" }

New-Item -ItemType Directory -Force $dist | Out-Null
Get-ChildItem $dist -Force | Where-Object { $_.Name -ne '.gitkeep' } | Remove-Item -Recurse -Force
Copy-Item $exe $dist
# The DLLs from the FFmpeg prefix, not from the target directory: what the sidecar was linked against.
foreach ($dll in $dlls) { Copy-Item $dll.FullName $dist }
$licenceDir = Join-Path $dist 'licenses'
New-Item -ItemType Directory -Force $licenceDir | Out-Null
Copy-Item (Join-Path $licences '*') $licenceDir
Copy-Item $opusLicence (Join-Path $licenceDir 'libopus-COPYING')
Copy-Item (Join-Path $PSScriptRoot 'FFMPEG-NOTICE.txt') $dist

# The check: hello from the staged folder, with no FFmpeg directory on PATH.
# Through cmd: the sidecar logs to stderr, which PowerShell 5 turns into errors.
$ErrorActionPreference = 'Continue'
$saved = $env:PATH
try {
    $env:PATH = (($env:PATH -split ';') | Where-Object {
        $_ -and -not (Test-Path -Path (Join-Path $_ 'avcodec-*.dll') -ErrorAction SilentlyContinue)
    }) -join ';'
    $staged = Join-Path $dist 'pylon-media-host.exe'
    $answer = cmd /c "echo {""hello"":{""protocol"":1}}| ""$staged"" 2>nul"
    $code = $LASTEXITCODE
} finally {
    $env:PATH = $saved
}
$hello = @($answer) | Where-Object { $_ -like '{"hello"*' } | Select-Object -First 1
if (-not $hello) { throw "the staged sidecar did not answer hello (exit $code): $answer" }
# A sidecar built with `capture` names the OS audio capture it has.
if ($hello -notmatch '"audio_backends": *\[ *"') { throw "the staged sidecar lists no audio backend: $hello" }
# libopus is in the sidecar itself, and our FFmpeg has no Opus: neither the sidecar nor a DLL beside
# it may import an Opus DLL. dumpbin is MSVC's, which the build used.
$vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
$dumpbin = @(& $vswhere -latest -products * -find 'VC\Tools\MSVC\**\bin\Hostx64\x64\dumpbin.exe') | Select-Object -First 1
if (-not $dumpbin) { throw "no dumpbin.exe (MSVC) found by $vswhere" }
foreach ($binary in Get-ChildItem $dist | Where-Object { $_.Extension -in '.exe', '.dll' }) {
    $imports = & $dumpbin /nologo /dependents $binary.FullName
    if ($LASTEXITCODE -ne 0) { throw "dumpbin failed on $($binary.Name): $imports" }
    $opusImport = @($imports) -match '^\s+\S*opus\S*\.dll\s*$'
    if ($opusImport) { throw "$($binary.Name) imports $($opusImport -join ', ')" }
}

"staged in ${dist}:"
Get-ChildItem $dist -Recurse -File | Where-Object { $_.Name -ne '.gitkeep' } | ForEach-Object {
    "  $($_.FullName.Substring($dist.Length + 1))  $($_.Length)"
}
"hello: $hello"
