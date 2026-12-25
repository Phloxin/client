# One command that says whether the native code is green on Windows: format, clippy and every
# test suite of the four native workspaces. Needs no nix and no git.
#
#   powershell -NoProfile -ExecutionPolicy Bypass -File check.ps1 [-Mode quick|full] [-Root <dir>] [-Archive <tgz>] [-Select <all|csv>]
#
#   -Mode quick   (default) skips the tests listed in check-slow-tests.txt, which sits next to
#                 this script.
#   -Mode full    runs everything.
#   -Select       'all' (default) or a comma-separated list of tokens from:
#                 fmt:voice, fmt:client, voice, media-engine, audio-capture-core, client.
#                 Untouched steps are marked SKIP (matching native/check.sh quick).
#   -Root         the source copy, default C:\Users\Chris\pylon\client-native-voice. Cargo's
#                 target directory is <Root>\target for the tests and <Root>\target-clippy for
#                 clippy, so the two do not invalidate each other's builds.
#   -Archive      a tgz of native/media-engine, native/voice, native/audio-capture-core,
#                 native/client, pylon-e2ee, src/renderer/src/assets/soundpacks/tts and resources/tray. Unpacked
#                 to a temp staging folder and synced incrementally by exact byte comparison so
#                 unchanged files keep their mtimes (Cargo skips re-fingerprinting them),
#                 changed files get a fresh UTC timestamp, and removed files are deleted. The
#                 target folders are kept.
#   -FfmpegDir    the install prefix of native/media-engine/windows/ffmpeg-build.sh (FFmpeg with the
#                 decoders: pylon-media's `decode` feature links it and its tests load its DLLs),
#                 default C:\Users\Chris\pylon\ffmpeg-9.0.2-files. Its bin folder goes on PATH
#                 for every step. LIBCLANG_PATH defaults to C:\Program Files\LLVM\bin when unset.
#
# The media engine is built as it is shipped, like check.sh builds it: pylon-media with `audio`,
# `decode`, `encode` and `capture`, the sidecar with `capture`, `voice` and `video`. FFmpeg's
# encoders come from -FfmpegDir, the libopus of `audio` is built with CMake. No test run here
# captures a screen or the desktop's sound; the tests that drive the GPU or the desktop are
# #[ignore]. Every example of pylon-media is built: those for Linux alone have a main here that
# says so. The sidecar's unit tests run a
# second time without `encode` and `capture` (test:media-engine:bare-host): the refusals such a
# build answers with exist only there.
#
# The js step does not exist here (the copy holds no renderer sources) and says so. Clippy runs
# only when the toolchain has it and is judged like on Linux: any warning not listed in
# check-known-warnings.txt (platform "windows") fails, and so does a listed one that has gone.
#
# Programs run through cmd with their output in a log file: PowerShell treats a program's
# stderr as an error and would end the script on cargo's progress lines. All steps run even when
# one fails; one table is printed and the exit status is 1 if any step failed.

param(
  [ValidateSet('quick', 'full')][string]$Mode = 'quick',
  [string]$Root = 'C:\Users\Chris\pylon\client-native-voice',
  [string]$Archive = '',
  [string]$FfmpegDir = 'C:\Users\Chris\pylon\ffmpeg-9.0.2-files',
  [string]$Select = 'all'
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
$script:skippedLines = @()

$selectAll = ($Select -eq '' -or $Select -eq 'all')
$selectedSet = New-Object 'System.Collections.Generic.HashSet[string]' ([System.StringComparer]::OrdinalIgnoreCase)
if (-not $selectAll) {
  foreach ($tok in ($Select -split ',')) {
    $t = $tok.Trim()
    if ($t -ne '') { [void]$selectedSet.Add($t) }
  }
}
function Is-Selected([string]$Token) {
  if ($selectAll) { return $true }
  return $selectedSet.Contains($Token)
}

if ($Archive -ne '') {
  $stage = Join-Path $logs 'stage'
  New-Item -ItemType Directory -Force $stage | Out-Null
  New-Item -ItemType Directory -Force $Root | Out-Null
  cmd /c "tar -xzf `"$Archive`" -C `"$stage`" > `"$logs\unpack.log`" 2>&1"
  if ($LASTEXITCODE -ne 0) {
    Get-Content "$logs\unpack.log" -Tail 25
    Write-Host "RESULT: FAIL (unpacking $Archive)"
    exit 1
  }

  Add-Type -TypeDefinition @"
using System;
using System.IO;
using System.Collections.Generic;

public static class PylonTreeSync {
    public class Stats {
        public int Updated { get; set; }
        public int Deleted { get; set; }
        public int Unchanged { get; set; }
    }

    private static bool BytesEqual(string a, string b) {
        var fa = new FileInfo(a);
        var fb = new FileInfo(b);
        if (fa.Length != fb.Length) return false;
        const int BufSize = 65536;
        byte[] ba = new byte[BufSize];
        byte[] bb = new byte[BufSize];
        using (var sa = File.OpenRead(a))
        using (var sb = File.OpenRead(b)) {
            while (true) {
                int ra = sa.Read(ba, 0, BufSize);
                int rb = sb.Read(bb, 0, BufSize);
                if (ra != rb) return false;
                if (ra == 0) return true;
                for (int i = 0; i < ra; i++) {
                    if (ba[i] != bb[i]) return false;
                }
            }
        }
    }

    private static void SyncDir(string srcDir, string dstDir, DateTime nowUtc, Stats stats) {
        Directory.CreateDirectory(dstDir);

        var srcFiles = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        foreach (string srcFile in Directory.GetFiles(srcDir)) {
            if ((File.GetAttributes(srcFile) & FileAttributes.ReparsePoint) != 0) continue;
            string name = Path.GetFileName(srcFile);
            srcFiles.Add(name);
            string dstFile = Path.Combine(dstDir, name);
            if (!File.Exists(dstFile) || !BytesEqual(srcFile, dstFile)) {
                File.Copy(srcFile, dstFile, true);
                File.SetLastWriteTimeUtc(dstFile, nowUtc);
                stats.Updated++;
            } else {
                stats.Unchanged++;
            }
        }

        foreach (string dstFile in Directory.GetFiles(dstDir)) {
            string name = Path.GetFileName(dstFile);
            if (!srcFiles.Contains(name)) {
                File.SetAttributes(dstFile, FileAttributes.Normal);
                File.Delete(dstFile);
                stats.Deleted++;
            }
        }

        var srcDirs = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
        foreach (string sub in Directory.GetDirectories(srcDir)) {
            if ((File.GetAttributes(sub) & FileAttributes.ReparsePoint) != 0) continue;
            string name = Path.GetFileName(sub);
            if (name.Equals("target", StringComparison.OrdinalIgnoreCase)) continue;
            srcDirs.Add(name);
            SyncDir(sub, Path.Combine(dstDir, name), nowUtc, stats);
        }

        foreach (string sub in Directory.GetDirectories(dstDir)) {
            string name = Path.GetFileName(sub);
            if (name.Equals("target", StringComparison.OrdinalIgnoreCase)) continue;
            if (!srcDirs.Contains(name)) {
                if ((File.GetAttributes(sub) & FileAttributes.ReparsePoint) != 0) {
                    Directory.Delete(sub, false);
                } else {
                    Directory.Delete(sub, true);
                }
                stats.Deleted++;
            }
        }
    }

    public static Stats SyncRoots(string stageRoot, string dstRoot, string[] relRoots) {
        var stats = new Stats();
        DateTime nowUtc = DateTime.UtcNow;
        foreach (string rel in relRoots) {
            string s = Path.Combine(stageRoot, rel);
            string d = Path.Combine(dstRoot, rel);
            if (Directory.Exists(s)) {
                SyncDir(s, d, nowUtc, stats);
            } else if (Directory.Exists(d)) {
                Directory.Delete(d, true);
                stats.Deleted++;
            }
        }
        return stats;
    }
}
"@

  $syncRoots = @(
    'native\voice',
    'native\media-engine',
    'native\audio-capture-core',
    'native\client',
    'pylon-e2ee',
    'src\renderer\src\assets\soundpacks\tts',
    'resources\tray'
  )
  $tSync = Get-Date
  try {
    $syncStats = [PylonTreeSync]::SyncRoots($stage, $Root, $syncRoots)
  } catch {
    Write-Host "RESULT: FAIL (syncing sources: $_)"
    exit 1
  }
  $syncSecs = ((Get-Date) - $tSync).TotalSeconds
  Write-Host ("synced sources in {0:N1}s ({1} updated, {2} deleted, {3} unchanged)" -f $syncSecs, $syncStats.Updated, $syncStats.Deleted, $syncStats.Unchanged)
  Remove-Item -Recurse -Force $stage -ErrorAction SilentlyContinue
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

# What failed in a test step. Such a log ends with the results of the test binaries that ran after
# the failing one, so the lines are picked out instead: each failed test, its output up to the
# blank line that follows its panic message (40 lines of at most 10 tests), and cargo's errors.
# Returns $false when the log names no failed test.
function Show-FailedTests([string]$Log) {
  $found = $false; $block = $false; $blocks = 0; $lines = 0; $panicked = $false
  foreach ($line in Get-Content $Log) {
    if ($line -cmatch '^---- .* stdout ----$') { $block = $blocks -lt 10; $blocks++; $lines = 0; $panicked = $false; $found = $true }
    if ($line -ceq 'failures:') { $block = $false }
    if ($block) {
      Write-Host $line
      $lines++
      if ($lines -ge 40 -or ($panicked -and $line -eq '')) { $block = $false }
      if ($line -cmatch 'panicked at ') { $panicked = $true }
      continue
    }
    if ($line -cmatch '^test .* \.\.\. FAILED$') { Write-Host $line; $found = $true; continue }
    if ($line -cmatch '^error:') { Write-Host $line }
  }
  return $found
}

# A step's body returns 0 (PASS), 1 (FAIL) or 2 (SKIP) and may set $script:note.
function Step([string]$Name, [bool]$Selected, [scriptblock]$Body) {
  if (-not $Selected) {
    $script:rows += ('{0,-28} {1,-5} {2,7}  {3}' -f $Name, 'SKIP', '-', 'not touched by the change')
    return
  }
  Write-Host ">> $Name"
  $script:note = ''
  $script:skippedLines = @()
  $t0 = Get-Date
  $rc = & $Body
  $secs = ((Get-Date) - $t0).TotalSeconds
  $status = 'PASS'
  if ($rc -eq 2) { $status = 'SKIP' } elseif ($rc -ne 0) { $status = 'FAIL'; $script:failed = $true }
  if ($status -eq 'FAIL') {
    $log = Join-Path $logs (($Name -replace '[: ]', '_') + '.log')
    Write-Host "---- $Name failed, log in $log"
    if (Test-Path $log) {
      # A test step that names no failed test (a build that failed, a test binary that died) says
      # why at its end.
      if ($Name -notlike 'test:*' -or -not (Show-FailedTests $log)) {
        Write-Host "---- $Name, last lines of the log"
        Get-Content $log -Tail 25
      }
    }
  } elseif ($status -eq 'PASS' -and $script:skippedLines.Count -gt 0) {
    Write-Host "---- $Name skipped:"
    foreach ($s in $script:skippedLines) { Write-Host "  $s" }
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

Step 'fmt:voice' (Is-Selected 'fmt:voice') {
  cmd /c "cargo fmt --version > nul 2>&1"
  if ($LASTEXITCODE -ne 0) { $script:note = 'rustfmt is not installed on this machine'; return 2 }
  return (Invoke-Logged "cd /d `"$native\voice`" && cargo fmt --check" (Logfile 'fmt:voice'))
}

Step 'fmt:client' (Is-Selected 'fmt:client') {
  cmd /c "cargo fmt --version > nul 2>&1"
  if ($LASTEXITCODE -ne 0) { $script:note = 'rustfmt is not installed on this machine'; return 2 }
  return (Invoke-Logged "cd /d `"$native\client`" && cargo fmt --check" (Logfile 'fmt:client'))
}

# ---- clippy ----------------------------------------------------------------------------

cmd /c "cargo clippy --version > nul 2>&1"
$haveClippy = ($LASTEXITCODE -eq 0)

# clippy <step name> <workspace dir name> <cargo arguments> [<cargo target selection>]
function Clippy([string]$Name, [string]$Ws, [string]$CargoArgs, [string]$Targets = '--all-targets') {
  Step $Name (Is-Selected $Ws) {
    if (-not $haveClippy) { $script:note = 'clippy is not installed on this machine'; return 2 }
    $json = Join-Path $logs "clippy-$Ws.json"
    $line = "cd /d `"$native\$Ws`" && set CARGO_TARGET_DIR=$Root\target-clippy&& cargo clippy $CargoArgs $Targets --no-deps --message-format=json"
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

$engine = '-p pylon-media --features audio,decode,encode,capture,files -p pylon-media-host --features pylon-media-host/capture,pylon-media-host/voice,pylon-media-host/video -p pylon-video-output -p pylon-video-count'
# Every target: the examples that are for Linux alone compile to an empty main here.
$engineTargets = '--all-targets'

Clippy 'clippy:voice' 'voice' '--workspace'
Clippy 'clippy:media-engine' 'media-engine' $engine $engineTargets
Clippy 'clippy:audio-capture-core' 'audio-capture-core' ''
Clippy 'clippy:client' 'client' '--workspace'

# ---- tests -----------------------------------------------------------------------------

# Tests <step name> <workspace dir name> <cargo arguments>: sums the "test result" lines of
# every test binary, doc tests included.
function Tests([string]$Name, [string]$Ws, [string]$CargoArgs) {
  Step $Name (Is-Selected $Ws) {
    $log = Logfile $Name
    # Without --no-fail-fast cargo stops at the first failing test binary: the ones after it do
    # not run, and the sums below miss them.
    $rc = Invoke-Logged "cd /d `"$native\$Ws`" && cargo test --no-fail-fast $CargoArgs -- $skipArgs" $log
    $p = 0; $f = 0; $g = 0; $o = 0
    foreach ($m in Select-String -Path $log -Pattern '^test result: .*') {
      if ($m.Line -match '(\d+) passed; (\d+) failed; (\d+) ignored; \d+ measured; (\d+) filtered out') {
        $p += [int]$Matches[1]; $f += [int]$Matches[2]; $g += [int]$Matches[3]; $o += [int]$Matches[4]
      }
    }
    $script:note = "$p passed, $f failed, $g ignored, $o filtered out"
    $skipMatches = @(Select-String -Path $log -Pattern '^skipped:' -CaseSensitive | ForEach-Object { $_.Line.TrimEnd("`r") })
    if ($skipMatches.Count -gt 0) {
      $script:note += ", $($skipMatches.Count) skipped"
      $script:skippedLines = @($skipMatches | Select-Object -Unique)
    }
    return $rc
  }
}

# Every target: the relay example has tests of its own, which plain cargo test only builds.
Tests 'test:voice' 'voice' '--all-targets'
Tests 'test:media-engine' 'media-engine' "$engine $engineTargets"
# The sidecar without `encode` and `capture`: what such a build refuses.
Tests 'test:media-engine:bare-host' 'media-engine' '-p pylon-media-host --features pylon-media-host/video --bins'
Tests 'test:audio-capture-core' 'audio-capture-core' ''
Tests 'test:client' 'client' '--workspace'

# ---- js --------------------------------------------------------------------------------

Step 'js' $true {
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
