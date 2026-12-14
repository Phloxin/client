# Windows build of the spike (run over ssh as: powershell -NoProfile -ExecutionPolicy Bypass -File ...\build.ps1 ...).
# Order: copy a tar of the spike dir to C:\Users\Chris\pylon-scratch\mic-spike\mic-spike.tar, run setup.ps1 (unpack,
# nm.exe), then build.ps1 -features sonora,aec3,nnnoiseless,pylon -tag a, then run.ps1 -tag a -suites cost or
# run2.ps1 -suite aec -only ... . -vsenv runs cargo inside vcvars64.bat. Every script logs to a file and prints it:
# stderr aborts a PowerShell script over ssh.
param([string]$features = "sonora,aec3,nnnoiseless,pylon", [string]$tag = "rust", [switch]$vsenv, [switch]$clang)
$ErrorActionPreference = "Continue"
$root = "C:\Users\Chris\pylon-scratch\mic-spike"
$log = "$root\build-$tag.log"
$env:PATH = "$root\tools;" + $env:PATH + ";C:\Program Files\Git\usr\bin"
$env:LIBCLANG_PATH = "C:\Program Files\LLVM\bin"
if ($clang) { $env:PATH = $env:PATH + ";C:\Program Files\LLVM\bin"; $env:CC = "clang-cl"; $env:CXX = "clang-cl" }
$env:CARGO_TARGET_DIR = "$root\t$tag"
Set-Location "$root\src\mic-processing"
"build $features vsenv=$vsenv clang=$clang $(Get-Date)" | Out-File -Encoding ascii $log
$vcvars = "C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Auxiliary\Build\vcvars64.bat"
$pre = ""
if ($vsenv) { $pre = "call ""$vcvars"" >nul && " }
$sw = [Diagnostics.Stopwatch]::StartNew()
cmd /c "$pre cargo build --release --no-default-features --features $features >> $log 2>&1"
"exit $LASTEXITCODE after $($sw.Elapsed.TotalSeconds) s" | Out-File -Encoding ascii -Append $log
Get-Content $log | Where-Object { $_ -notmatch '^\s+Compiling ' } | Select-Object -Last 60
