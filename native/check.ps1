# One command that says whether the native code is green on Windows: format, clippy and every
# test suite of the native workspaces. Needs no nix and no git.
#
#   powershell -NoProfile -ExecutionPolicy Bypass -File check.ps1 [-Mode quick|full] [-Root <dir>] [-Archive <tgz>] [-Select <all|csv>]
#
#   -Mode quick   (default) skips the tests listed in check-slow-tests.txt, which sits next to
#                 this script.
#   -Mode full    runs everything.
#   -Select       'all' (default) or a comma-separated list of tokens from:
#                 fmt:voice, fmt:client, fmt:activities, fmt:web, voice, media-engine,
#                 audio-capture-core, client, activities (its JS tests included), web (the
#                 tests with the browser engine included).
#                 Untouched steps are marked SKIP (matching native/check.sh quick).
#   -Root         the source copy, default C:\pylon\client-native-voice. Cargo's
#                 target directory is <Root>\target for the tests and <Root>\target-clippy for
#                 clippy, so the two do not invalidate each other's builds.
#   -Archive      a tgz of native/media-engine, native/voice, native/audio-capture-core,
#                 native/client, native/activities, native/web, pylon-e2ee, resources/tray and the
#                 folders of src/renderer/src that tests read ($syncRoots below). Unpacked to a
#                 temp staging folder and synced incrementally by exact byte comparison so
#                 unchanged files keep their mtimes (Cargo skips re-fingerprinting them),
#                 changed files get a fresh UTC timestamp, and removed files are deleted. The
#                 target folders are kept.
#   -FfmpegDir    the install prefix of native/media-engine/windows/ffmpeg-build.sh (FFmpeg with the
#                 decoders: pylon-media's `decode` feature links it and its tests load its DLLs),
#                 default C:\pylon\ffmpeg-9.0.2-files. Its bin folder goes on PATH
#                 for every step. LIBCLANG_PATH defaults to C:\Program Files\LLVM\bin when unset.
#
#   -CefDir       where cef-dll-sys finds the browser engine's files for native/web's helper, as
#                 <CefDir>\<version>\cef_windows_x86_64, default C:\pylon\cef. Without
#                 them clippy:web:helper and test:web:engine are SKIP and say "skipped:". It
#                 fetches them itself (180 MB), checked against the published sum, when
#                 pylon-web-helper is built with CEF_PATH set to that folder. No test there opens
#                 a window or an output for sound.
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
# The js step does not exist here (the copy holds only the renderer files that Rust tests read)
# and says so; js:activities does, when the machine has node. native/activities is built as its lock says (--locked) and
# without its feature `live`, whose tests need a running server and an account. Clippy runs
# only when the toolchain has it and is judged like on Linux: any warning not listed in
# check-known-warnings.txt (platform "windows") fails, and so does a listed one that has gone.
#
# Programs run through cmd with their output in a log file: PowerShell treats a program's
# stderr as an error and would end the script on cargo's progress lines. All steps run even when
# one fails; one table is printed and the exit status is 1 if any step failed.

param(
  [ValidateSet('quick', 'full')][string]$Mode = 'quick',
  [string]$Root = 'C:\pylon\client-native-voice',
  [string]$Archive = '',
  [string]$FfmpegDir = 'C:\pylon\ffmpeg-9.0.2-files',
  [string]$CefDir = 'C:\pylon\cef',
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
    'native\activities',
    'native\web',
    'pylon-e2ee',
    'src\renderer\src\assets\soundpacks\tts',
    'src\renderer\src\assets\soundpacks\default',
    'src\renderer\src\activities\ui',
    'src\renderer\src\lib\activities',
    'src\renderer\src\styles',
    'resources\tray',
    'build'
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

# The slow tests by the workspace whose comment they stand under ("# native/voice: ..."). Each step
# is given its own only: cmd takes a line of 8191 characters, and all the names together fill it.
$skipsOf = @{}
if ($Mode -eq 'quick' -and (Test-Path $slow)) {
  $under = 'any'
  foreach ($line in Get-Content $slow) {
    if ($line -match '^#\s*native/([a-z-]+)(:|\s*$)') { $under = $Matches[1] }
    $name = ($line -replace '#.*', '').Trim()
    if ($name -ne '') { $skipsOf[$under] = "$($skipsOf[$under]) --skip $name" }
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
  } elseif ($script:skippedLines.Count -gt 0) {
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

Step 'fmt:activities' (Is-Selected 'fmt:activities') {
  cmd /c "cargo fmt --version > nul 2>&1"
  if ($LASTEXITCODE -ne 0) { $script:note = 'rustfmt is not installed on this machine'; return 2 }
  return (Invoke-Logged "cd /d `"$native\activities`" && cargo fmt --check" (Logfile 'fmt:activities'))
}

Step 'fmt:web' (Is-Selected 'fmt:web') {
  cmd /c "cargo fmt --version > nul 2>&1"
  if ($LASTEXITCODE -ne 0) { $script:note = 'rustfmt is not installed on this machine'; return 2 }
  return (Invoke-Logged "cd /d `"$native\web`" && cargo fmt --check" (Logfile 'fmt:web'))
}

# ---- the browser engine ----------------------------------------------------------------

# Its folder, of the version the lock file names; nothing where it is not.
$cef = $null
$cefLock = Join-Path $native 'web\Cargo.lock'
if (Test-Path $cefLock) {
  $cefVersion = [regex]::Match((Get-Content $cefLock -Raw), 'name = "cef-dll-sys"\r?\nversion = "[^"+]*\+([^"]*)"').Groups[1].Value
  $folder = Join-Path $CefDir "$cefVersion\cef_windows_x86_64"
  if (Test-Path "$folder\libcef.dll") { $cef = $folder }
}
$cefMissing = "skipped: the browser engine $cefVersion is not in $CefDir"
# Its wrapper is built with CMake and Ninja, which come with Visual Studio or Build Tools.
$vs = ''
$vswhere = if (${env:ProgramFiles(x86)}) { Join-Path ${env:ProgramFiles(x86)} 'Microsoft Visual Studio\Installer\vswhere.exe' } else { '' }
if ($vswhere -and (Test-Path $vswhere)) {
  $foundVs = (& $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath | Select-Object -First 1)
  if ($foundVs) { $vs = $foundVs.Trim() }
}
if (-not $vs -or -not (Test-Path (Join-Path $vs 'VC\Auxiliary\Build\vcvars64.bat'))) {
  $fallbackVs = 'C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools'
  if (Test-Path (Join-Path $fallbackVs 'VC\Auxiliary\Build\vcvars64.bat')) {
    $vs = $fallbackVs
  }
}
$cefToolsParts = @()
if ($vs) {
  $vcvars = Join-Path $vs 'VC\Auxiliary\Build\vcvars64.bat'
  if (Test-Path $vcvars) {
    $cefToolsParts += "call `"$vcvars`" >nul"
  }
  $ninjaDir = Join-Path $vs 'Common7\IDE\CommonExtensions\Microsoft\CMake\Ninja'
  if (Test-Path $ninjaDir) {
    $cefToolsParts += "set `"PATH=$ninjaDir;%PATH%`""
  }
}
$cefToolsParts += "set `"CEF_PATH=$CefDir`""
$cefTools = ($cefToolsParts -join ' && ') + ' && '

# ---- clippy ----------------------------------------------------------------------------

cmd /c "cargo clippy --version > nul 2>&1"
$haveClippy = ($LASTEXITCODE -eq 0)

# clippy <step name> <workspace dir name> <cargo arguments> [<cargo target selection>]
function Clippy([string]$Name, [string]$Ws, [string]$CargoArgs, [string]$Targets = '--all-targets', [bool]$Engine = $false) {
  Step $Name (Is-Selected $Ws) {
    if ($Engine -and -not $cef) { $script:note = $cefMissing; $script:skippedLines = @($cefMissing); return 2 }
    $tools = if ($Engine) { $cefTools } else { '' }
    if (-not $haveClippy) { $script:note = 'clippy is not installed on this machine'; return 2 }
    $json = Join-Path $logs "clippy-$Ws.json"
    $line = "${tools}cd /d `"$native\$Ws`" && set CARGO_TARGET_DIR=$Root\target-clippy&& cargo clippy $CargoArgs $Targets --no-deps --message-format=json"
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
Clippy 'clippy:activities' 'activities' '--workspace --locked'
Clippy 'clippy:web' 'web' '-p pylon-web-ipc -p pylon-web-host --locked'
Clippy 'clippy:web:helper' 'web' '-p pylon-web-helper --locked' '--all-targets' $true

# ---- tests -----------------------------------------------------------------------------

# Tests <step name> <workspace dir name> <cargo arguments>: sums the "test result" lines of
# every test binary, doc tests included.
# <prepare> is run first, and is $true when the tests can be.
function Tests([string]$Name, [string]$Ws, [string]$CargoArgs, [string]$Harness = '', [scriptblock]$Prepare = $null) {
  Step $Name (Is-Selected $Ws) {
    $log = Logfile $Name
    if ($Prepare) {
      $ready = & $Prepare $log
      if ($ready -ne 0) { return $ready }
    }
    # Without --no-fail-fast cargo stops at the first failing test binary: the ones after it do
    # not run, and the sums below miss them.
    $rc = Invoke-Logged "cd /d `"$native\$Ws`" && cargo test --no-fail-fast $CargoArgs --$($skipsOf['any'])$($skipsOf[$Ws]) $Harness" $log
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
Tests 'test:activities' 'activities' '--workspace --locked'
Tests 'test:web' 'web' '-p pylon-web-ipc -p pylon-web-host --locked --lib --bins --examples --test lifetime'

# The helper as it is shipped: a library that the engine's own program loads, which has the library's
# name and sets the sandbox up. Beside it the engine's files, the helper as a program of its own,
# which has to refuse to run, and in a second folder the helper with its own check of who a page
# is left out.
$stage = Join-Path $Root 'target\web-helper'
$stageOpen = Join-Path $Root 'target\web-helper-open'
function Prepare-WebHelper([string]$Log) {
  if (-not $cef) { $script:note = $cefMissing; $script:skippedLines = @($cefMissing); return 2 }
  $build = 'cargo build --locked -p pylon-web-helper'
  $rc = Invoke-Logged "${cefTools}cd /d `"$native\web`" && $build --lib --bin pylon-web-helper && $build --lib --features bridge-everywhere --target-dir `"$Root\target\bridge-everywhere`"" $Log
  if ($rc -ne 0) { return $rc }
  foreach ($to in $stage, $stageOpen) {
    New-Item -ItemType Directory -Force "$to\locales" | Out-Null
    foreach ($file in Get-ChildItem $cef -File | Where-Object { $_.Extension -in '.dll', '.pak', '.bin', '.dat', '.json' -and $_.Name -ne 'archive.json' }) {
      if (-not (Test-Path "$to\$($file.Name)")) { Copy-Item $file.FullName $to }
    }
    if (-not (Test-Path "$to\locales\en-US.pak")) { Copy-Item "$cef\locales\*" "$to\locales" }
    Copy-Item "$cef\bootstrap.exe" "$to\pylon_web_helper.exe" -Force
  }
  Copy-Item "$Root\target\debug\pylon_web_helper.dll" $stage -Force
  Copy-Item "$Root\target\debug\pylon-web-helper.exe" $stage -Force
  Copy-Item "$Root\target\bridge-everywhere\debug\pylon_web_helper.dll" $stageOpen -Force
  $env:PYLON_WEB_HELPER = "$stage\pylon_web_helper.exe"
  $env:PYLON_WEB_HELPER_OPEN = "$stageOpen\pylon_web_helper.exe"
  return 0
}
Tests 'test:web:engine' 'web' '-p pylon-web-host --locked --test engine --test activities --test bridge --test sound --test input --test ending' '--test-threads=1' { param($log) Prepare-WebHelper $log }

# ---- js --------------------------------------------------------------------------------

Step 'js' $true {
  $script:note = 'the renderer sources are not on this machine'
  return 2
}

# The quotes keep the pattern for node, which exits 0 when it matches no file: no test is a failure.
Step 'js:activities' (Is-Selected 'activities') {
  cmd /c "node --version > nul 2>&1"
  if ($LASTEXITCODE -ne 0) { $script:note = 'node is not installed on this machine'; return 2 }
  $log = Logfile 'js:activities'
  $rc = Invoke-Logged "cd /d `"$Root`" && node --test --test-reporter=tap `"native/activities/pylon-activities-bundles/js-tests/*.test.mjs`"" $log
  $n = @{ pass = 0; fail = 0; skipped = 0 }
  foreach ($m in Select-String -Path $log -Pattern '^# (pass|fail|skipped) (\d+)') {
    $n[$m.Matches[0].Groups[1].Value] = [int]$m.Matches[0].Groups[2].Value
  }
  $script:note = "$($n.pass) passed, $($n.fail) failed, $($n.skipped) skipped"
  if ($n.pass -eq 0) { return 1 }
  return $rc
}

# ---- summary ---------------------------------------------------------------------------

Write-Host ''
Write-Host "native check: $Mode (Windows)"
Write-Host ('{0,-28} {1,-5} {2,7}  {3}' -f 'STEP', 'RESULT', 'TIME', 'DETAIL')
$rows | ForEach-Object { Write-Host $_ }
$wall = ((Get-Date) - $started).TotalSeconds
$tail = ''
if ($Mode -eq 'quick' -and $skipsOf.Count -gt 0) { $tail = ', slow tests skipped (check-slow-tests.txt; run full for them)' }
Write-Host ("wall time {0:N0} s{1}" -f $wall, $tail)
if ($failed) { Write-Host "RESULT: FAIL (logs in $logs)"; exit 1 }
Write-Host 'RESULT: PASS'
exit 0
