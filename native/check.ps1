# One command that says whether the native code is green on Windows: format, clippy and every
# test suite of the three native workspaces. Needs no nix and no git.
#
#   powershell -NoProfile -ExecutionPolicy Bypass -File check.ps1 [-Mode quick|full] [-Root <dir>] [-Archive <tgz>]
#
#   -Mode quick   (default) skips the tests listed in check-slow-tests.txt, which sits next to
#                 this script. There is no change detection here: every workspace runs.
#   -Mode full    runs everything.
#   -Root         the source copy, default C:\Users\Chris\pylon\client-native-voice. Cargo's
#                 target directory is <Root>\target for the tests and <Root>\target-clippy for
#                 clippy, so the two do not invalidate each other's builds.
#   -Archive      a tgz of native/media-engine, native/voice, native/audio-capture-core,
#                 pylon-e2ee and src/renderer/src/assets/soundpacks/tts. Those folders are
#                 removed from the root first so files deleted in the sender do not linger, then
#                 the archive is unpacked over it. The target folders are kept.
#   -FfmpegDir    the install prefix of native/media-engine/windows/ffmpeg-build.sh (FFmpeg with the
#                 decoders: pylon-media's `decode` feature links it and its tests load its DLLs, in
#                 native/media-engine and in native/voice, whose pylon-voice-cli decodes the video it
#                 watches), default C:\Users\Chris\pylon\ffmpeg-9.0.2-engine. Its bin folder goes on
#                 PATH for every step. LIBCLANG_PATH (the bindings) defaults to C:\Program Files\LLVM\bin
#                 when unset.
#
# The js step does not exist here (the copy holds no renderer sources) and says so. Clippy runs
# only when the toolchain has it and is judged like on Linux: any warning not listed in
# check-known-warnings.txt (platform "windows") fails, and so does a listed one that has gone.
# Formatting is checked in native/voice only: the other two workspaces are formatted by hand.
#
# Programs run through cmd with their output in a log file: PowerShell treats a program's
# stderr as an error and would end the script on cargo's progress lines. All steps run even when
# one fails; one table is printed and the exit status is 1 if any step failed.

param(
  [ValidateSet('quick', 'full')][string]$Mode = 'quick',
  [string]$Root = 'C:\Users\Chris\pylon\client-native-voice',
  [string]$Archive = '',
  [string]$FfmpegDir = 'C:\Users\Chris\pylon\ffmpeg-9.0.2-engine'
)
$ErrorActionPreference = 'Continue'
$native = Join-Path $Root 'native'
$logs = Join-Path $env:TEMP 'native-check'
Remove-Item -Recurse -Force $logs -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $logs | Out-Null
$known = Join-Path $PSScriptRoot 'check-known-warnings.txt'
$slow = Join-Path $PSScriptRoot 'check-slow-tests.txt'
$started = Get-Date
$rows = @()
$failed = $false
$script:note = ''

if ($Archive -ne '') {
  foreach ($d in 'native\voice', 'native\media-engine', 'native\audio-capture-core', 'pylon-e2ee', 'src\renderer\src\assets\soundpacks\tts') {
    Remove-Item -Recurse -Force (Join-Path $Root $d) -ErrorAction SilentlyContinue
  }
  New-Item -ItemType Directory -Force $Root | Out-Null
  cmd /c "tar -xzf `"$Archive`" -C `"$Root`" > `"$logs\unpack.log`" 2>&1"
  if ($LASTEXITCODE -ne 0) {
    Get-Content "$logs\unpack.log" -Tail 25
    Write-Host "RESULT: FAIL (unpacking $Archive)"
    exit 1
  }
}

$skipArgs = ''
if ($Mode -eq 'quick' -and (Test-Path $slow)) {
  foreach ($line in Get-Content $slow) {
    $name = ($line -replace '#.*', '').Trim()
    if ($name -ne '') { $skipArgs += " --skip $name" }
  }
}

# Runs a command line through cmd with its output in $log; returns its exit code.
function Invoke-Logged([string]$Line, [string]$Log) {
  cmd /c "$Line > `"$Log`" 2>&1"
  return $LASTEXITCODE
}

# A step's body returns 0 (PASS), 1 (FAIL) or 2 (SKIP) and may set $script:note.
function Step([string]$Name, [scriptblock]$Body) {
  Write-Host ">> $Name"
  $script:note = ''
  $t0 = Get-Date
  $rc = & $Body
  $secs = ((Get-Date) - $t0).TotalSeconds
  $status = 'PASS'
  if ($rc -eq 2) { $status = 'SKIP' } elseif ($rc -ne 0) { $status = 'FAIL'; $script:failed = $true }
  if ($status -eq 'FAIL') {
    $log = Join-Path $logs (($Name -replace '[: ]', '_') + '.log')
    Write-Host "---- $Name failed, last lines of $log"
    if (Test-Path $log) { Get-Content $log -Tail 25 }
  }
  $script:rows += ('{0,-28} {1,-5} {2,6:N1}s  {3}' -f $Name, $status, $secs, $script:note)
}

function Logfile([string]$Name) { Join-Path $logs (($Name -replace '[: ]', '_') + '.log') }

$env:CARGO_TARGET_DIR = Join-Path $Root 'target'

# pylon-media's `decode` feature, in both workspaces that build it (native/media-engine and
# native/voice): ffmpeg-sys-next takes the headers and import libraries from FFMPEG_DIR, bindgen
# needs libclang, and the test programs load FFmpeg's DLLs from PATH. Set once for every step.
$env:FFMPEG_DIR = $FfmpegDir
if (-not $env:LIBCLANG_PATH) { $env:LIBCLANG_PATH = 'C:\Program Files\LLVM\bin' }
$env:PATH = (Join-Path $FfmpegDir 'bin') + ';' + $env:PATH

# ---- fmt -------------------------------------------------------------------------------

Step 'fmt:voice' {
  cmd /c "cargo fmt --version > nul 2>&1"
  if ($LASTEXITCODE -ne 0) { $script:note = 'rustfmt is not installed on this machine'; return 2 }
  return (Invoke-Logged "cd /d `"$native\voice`" && cargo fmt --check" (Logfile 'fmt:voice'))
}

# ---- clippy ----------------------------------------------------------------------------

cmd /c "cargo clippy --version > nul 2>&1"
$haveClippy = ($LASTEXITCODE -eq 0)

# clippy <step name> <workspace dir name> <cargo arguments>
function Clippy([string]$Name, [string]$Ws, [string]$CargoArgs) {
  Step $Name {
    if (-not $haveClippy) { $script:note = 'clippy is not installed on this machine'; return 2 }
    $json = Join-Path $logs "clippy-$Ws.json"
    $line = "cd /d `"$native\$Ws`" && set CARGO_TARGET_DIR=$Root\target-clippy&& cargo clippy $CargoArgs --all-targets --no-deps --message-format=json"
    $cargoRc = Invoke-Logged $line $json
    # Same judgement as on Linux: a warning is identified by file and lint, counted once per
    # source position because a library and its test build report the same one.
    $seen = @{}
    foreach ($l in Get-Content $json) {
      if ($l -notmatch '"reason":"compiler-message"') { continue }
      if ($l -notmatch '"level":"(warning|error)"') { continue }
      $m = ($l | ConvertFrom-Json).message
      if ($m.level -ne 'warning' -and $m.level -ne 'error') { continue }
      $span = $m.spans | Where-Object { $_.is_primary } | Select-Object -First 1
      if ($null -eq $span) { continue }
      $lint = if ($m.code) { $m.code.code } elseif ($m.level -eq 'error') { 'error' } else { 'rustc' }
      $file = $span.file_name -replace '\\', '/'
      $seen["$file|$($span.line_start)|$($span.column_start)|$lint"] = $m.rendered
    }
    $have = @{}
    foreach ($k in $seen.Keys) {
      $p = $k -split '\|'
      $key = "$($p[0])|$($p[3])"
      $have[$key] = 1 + [int]$have[$key]
    }
    $want = @{}
    foreach ($line2 in Get-Content $known) {
      $f = (($line2 -replace '#.*', '').Trim()) -split '\s+'
      if ($f.Count -eq 5 -and $f[0] -eq 'windows' -and $f[1] -eq $Ws) { $want["$($f[2])|$($f[3])"] = [int]$f[4] }
    }
    $bad = $false
    $out = Logfile $Name
    foreach ($key in $have.Keys) {
      $listed = [int]$want[$key]
      if ($have[$key] -gt $listed) {
        $bad = $true
        "NEW   $key : $($have[$key]) found, $listed listed" | Out-File -Append -Encoding ascii $out
        foreach ($k in $seen.Keys) {
          $p = $k -split '\|'
          if ("$($p[0])|$($p[3])" -eq $key) { $seen[$k] | Out-File -Append -Encoding ascii $out }
        }
      }
    }
    foreach ($key in $want.Keys) {
      if ([int]$have[$key] -lt $want[$key]) {
        $bad = $true
        "GONE  $key : $([int]$have[$key]) found, $($want[$key]) listed: update check-known-warnings.txt" | Out-File -Append -Encoding ascii $out
      }
    }
    if ($cargoRc -ne 0 -and $seen.Count -eq 0) { $bad = $true; 'cargo clippy failed without a diagnostic of its own' | Out-File -Append -Encoding ascii $out }
    $total = ($have.Values | Measure-Object -Sum).Sum
    $script:note = "$([int]$total) diagnostics"
    if ($bad) { return 1 }
    return 0
  }
}

Clippy 'clippy:voice' 'voice' '--workspace'
Clippy 'clippy:media-engine' 'media-engine' '-p pylon-media --features audio,decode -p pylon-media-host --features pylon-media-host/video -p pylon-video-output -p pylon-video-count'
Clippy 'clippy:audio-capture-core' 'audio-capture-core' ''

# ---- tests -----------------------------------------------------------------------------

# Tests <step name> <workspace dir name> <cargo arguments>: sums the "test result" lines of
# every test binary, doc tests included.
function Tests([string]$Name, [string]$Ws, [string]$CargoArgs) {
  Step $Name {
    $log = Logfile $Name
    $rc = Invoke-Logged "cd /d `"$native\$Ws`" && cargo test $CargoArgs -- $skipArgs" $log
    $p = 0; $f = 0; $g = 0; $o = 0
    foreach ($m in Select-String -Path $log -Pattern '^test result: .*') {
      if ($m.Line -match '(\d+) passed; (\d+) failed; (\d+) ignored; \d+ measured; (\d+) filtered out') {
        $p += [int]$Matches[1]; $f += [int]$Matches[2]; $g += [int]$Matches[3]; $o += [int]$Matches[4]
      }
    }
    $script:note = "$p passed, $f failed, $g ignored, $o filtered out"
    return $rc
  }
}

Tests 'test:voice' 'voice' ''
Tests 'test:media-engine' 'media-engine' '-p pylon-media --features audio,decode -p pylon-media-host --features pylon-media-host/video -p pylon-video-output -p pylon-video-count'
Tests 'test:audio-capture-core' 'audio-capture-core' ''

# ---- js --------------------------------------------------------------------------------

Step 'js' {
  $script:note = 'the renderer sources are not on this machine'
  return 2
}

# ---- summary ---------------------------------------------------------------------------

Write-Host ''
Write-Host "native check: $Mode (Windows)"
Write-Host ('{0,-28} {1,-5} {2,7}  {3}' -f 'STEP', 'RESULT', 'TIME', 'DETAIL')
$rows | ForEach-Object { Write-Host $_ }
$wall = ((Get-Date) - $started).TotalSeconds
$tail = ''
if ($Mode -eq 'quick' -and $skipArgs -ne '') { $tail = ', slow tests skipped (check-slow-tests.txt; run full for them)' }
Write-Host ("wall time {0:N0} s{1}" -f $wall, $tail)
if ($failed) { Write-Host "RESULT: FAIL (logs in $logs)"; exit 1 }
Write-Host 'RESULT: PASS'
exit 0
