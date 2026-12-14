$ErrorActionPreference = "Continue"
$root = "C:\Users\Chris\pylon-scratch\mic-spike"
$log = "$root\setup.log"
"setup $(Get-Date)" | Out-File -Encoding ascii $log
Set-Location $root
if (Test-Path "$root\src") { Remove-Item -Recurse -Force "$root\src" }
New-Item -ItemType Directory -Force -Path "$root\src" | Out-Null
cmd /c "tar -xf $root\mic-spike.tar -C $root\src >> $log 2>&1"
New-Item -ItemType Directory -Force -Path "$root\tools" | Out-Null
Copy-Item "C:\Program Files\LLVM\bin\llvm-nm.exe" "$root\tools\nm.exe" -Force
cmd /c "rustup component add llvm-tools >> $log 2>&1"
Get-Content $log
