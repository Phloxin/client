# Verifies packaged Windows artifacts (NSIS setup.exe, latest.yml) and optional
# staged app directory produced by stage-windows.ps1.
#
# Usage:
#   powershell -NoProfile -ExecutionPolicy Bypass -File native\packaging\verify-windows.ps1 -DistDir <dir> [-StageDir <dir>] [-CefDir <dir>]
param(
    [Parameter(Mandatory = $true)]
    [string]$DistDir,
    [string]$StageDir = '',
    [string]$CefDir = ''
)

$ErrorActionPreference = 'Stop'

$here = Split-Path -Parent $MyInvocation.MyCommand.Path
$repo = (Resolve-Path (Join-Path $here '..\..')).Path
$DistDir = (Resolve-Path $DistDir).Path

# Read expected version from native\client\pylon-client\Cargo.toml.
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

# Read expected CEF version from native\web\Cargo.lock.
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

Write-Host '== 1. Verify latest.yml and NSIS installer SHA-512 =='
$setupName = "pylon-$version-setup.exe"
$setupPath = Join-Path $DistDir $setupName
$ymlPath = Join-Path $DistDir 'latest.yml'

if (-not (Test-Path $setupPath)) { throw "FAIL: missing installer $setupPath" }
if (-not (Test-Path $ymlPath)) { throw "FAIL: missing $ymlPath" }

$ymlLines = Get-Content $ymlPath
$ymlVersion = ($ymlLines | Where-Object { $_ -match '^version:\s*(.+)$' } | Select-Object -First 1) -replace '^version:\s*', ''
$ymlVersion = $ymlVersion.Trim().Trim("'").Trim('"')
if ($ymlVersion -ne $version) {
    throw "FAIL: latest.yml version mismatch (want $version, got $ymlVersion)"
}

$ymlSha = ''
$ymlSize = -1
$inEntry = $false
foreach ($line in $ymlLines) {
    if ($line -match '^\s*-\s+url:\s*(\S+)') {
        $inEntry = ($Matches[1].Trim("'").Trim('"') -eq $setupName)
        continue
    }
    if ($inEntry -and $line -match '^\s+sha512:\s*(\S+)') { $ymlSha = $Matches[1].Trim("'").Trim('"') }
    if ($inEntry -and $line -match '^\s+size:\s*(\d+)') { $ymlSize = [long]$Matches[1] }
}
if (-not $ymlSha) { throw "FAIL: $setupName not found in latest.yml" }

$actualSize = (Get-Item $setupPath).Length
if ($ymlSize -ne $actualSize) {
    throw "FAIL: size mismatch for $setupName (latest.yml=$ymlSize actual=$actualSize)"
}

$sha512 = [System.Security.Cryptography.SHA512]::Create()
$stream = [System.IO.File]::OpenRead($setupPath)
try {
    $actualSha = [Convert]::ToBase64String($sha512.ComputeHash($stream))
} finally {
    $stream.Dispose()
    $sha512.Dispose()
}
if ($ymlSha -ne $actualSha) {
    throw "FAIL: SHA-512 mismatch for $setupName"
}
Write-Host "  OK $setupName ($actualSize bytes, SHA-512 verified)"

if ($StageDir) {
    $StageDir = (Resolve-Path $StageDir).Path
    Write-Host "== 2. Inspect staged Windows app directory ($StageDir) =="

    $required = @(
        'pylon.exe',
        "cef\$cefVersion\pylon_web_helper.exe",
        "cef\$cefVersion\pylon_web_helper.dll",
        "cef\$cefVersion\libcef.dll",
        "cef\$cefVersion\CREDITS.html",
        "cef\$cefVersion\locales\en-US.pak",
        'THIRD-PARTY-NOTICES.txt',
        'FFMPEG-NOTICE.txt',
        'licenses\COPYING.LGPLv2.1',
        'licenses\libopus-COPYING'
    )
    foreach ($rel in $required) {
        $p = Join-Path $StageDir $rel
        if (-not (Test-Path $p)) { throw "FAIL: missing staged file $rel" }
    }

    $sandbox = Get-ChildItem $StageDir -Recurse -Filter 'chrome-sandbox*' -ErrorAction SilentlyContinue
    if ($sandbox) { throw 'FAIL: chrome-sandbox found in staged Windows tree' }

    $locales = @(Get-ChildItem (Join-Path $StageDir "cef\$cefVersion\locales") -File)
    if ($locales.Count -ne 1 -or $locales[0].Name -ne 'en-US.pak') {
        throw "FAIL: expected only en-US.pak in locales, found: $($locales.Name -join ', ')"
    }

    if ($CefDir) {
        $bootstrapExe = Join-Path $CefDir 'bootstrap.exe'
        if (Test-Path $bootstrapExe) {
            $helperHash = (Get-FileHash -Algorithm SHA256 (Join-Path $StageDir "cef\$cefVersion\pylon_web_helper.exe")).Hash
            $bootHash = (Get-FileHash -Algorithm SHA256 $bootstrapExe).Hash
            if ($helperHash -ne $bootHash) {
                throw "FAIL: pylon_web_helper.exe SHA-256 ($helperHash) != bootstrap.exe ($bootHash)"
            }
            Write-Host '  OK pylon_web_helper.exe matches bootstrap.exe SHA-256'
        }
    }

    Write-Host '== 3. Check DLL imports via dumpbin (no Opus DLL, FFmpeg & CEF present) =='
    $vswhere = Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe'
    $dumpbin = ''
    if (Test-Path $vswhere) {
        $dumpbin = @(& $vswhere -latest -products * -find 'VC\Tools\MSVC\**\bin\Hostx64\x64\dumpbin.exe') | Select-Object -First 1
    }
    if (-not $dumpbin) {
        $cmd = Get-Command dumpbin.exe -ErrorAction SilentlyContinue
        if ($cmd) { $dumpbin = $cmd.Source }
    }
    if (-not $dumpbin) { throw 'FAIL: dumpbin.exe not found via vswhere or PATH' }

    $binaries = @(Get-ChildItem $StageDir -File | Where-Object { $_.Extension -in '.exe', '.dll' }) +
                @(Get-ChildItem (Join-Path $StageDir "cef\$cefVersion") -File | Where-Object { $_.Name -in 'pylon_web_helper.exe', 'pylon_web_helper.dll' })
    foreach ($bin in $binaries) {
        $imports = & $dumpbin /nologo /dependents $bin.FullName
        if ($LASTEXITCODE -ne 0) { throw "FAIL: dumpbin failed on $($bin.FullName)" }
        $opus = @($imports) -match '^\s+\S*opus\S*\.dll\s*$'
        if ($opus) { throw "FAIL: $($bin.Name) imports Opus DLL: $($opus -join ', ')" }
        if ($bin.Name -eq 'pylon.exe') {
            foreach ($ff in 'avcodec-', 'avfilter-', 'avutil-', 'avformat-', 'swresample-') {
                if (-not (@($imports) -match "^\s+${ff}\d+\.dll\s*$")) {
                    throw "FAIL: pylon.exe does not import ${ff}*.dll"
                }
            }
        }
        if ($bin.Name -eq 'pylon_web_helper.dll') {
            if (-not (@($imports) -match '^\s+libcef\.dll\s*$')) {
                throw 'FAIL: pylon_web_helper.dll does not import libcef.dll'
            }
        }
    }
    Write-Host '  OK dumpbin import checks passed (no Opus DLL, FFmpeg & CEF imports verified)'

    Write-Host '== 4. Smoke-run staged pylon.exe --help without FFmpeg on PATH =='
    $savedPath = $env:PATH
    try {
        $env:PATH = (($env:PATH -split ';') | Where-Object {
            $_ -and -not (Test-Path -Path (Join-Path $_ 'avcodec-*.dll') -ErrorAction SilentlyContinue)
        }) -join ';'
        $stagedExe = Join-Path $StageDir 'pylon.exe'
        cmd /c """$stagedExe"" --help >nul 2>&1"
        if ($LASTEXITCODE -ne 0) {
            throw "FAIL: staged pylon.exe --help exited with code $LASTEXITCODE"
        }
    } finally {
        $env:PATH = $savedPath
    }
    Write-Host '  OK staged pylon.exe --help succeeded'
}

Write-Host 'ALL WINDOWS PACKAGING CHECKS PASSED'
