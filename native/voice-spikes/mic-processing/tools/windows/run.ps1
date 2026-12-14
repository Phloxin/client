param([string]$tag = "a", [string]$suites = "calib cost")
$root = "C:\Users\Chris\pylon-scratch\mic-spike"
$exe = "$root\t$tag\release\mic-spike.exe"
$out = "$root\out-$tag"
$log = "$root\run-$tag.log"
"run $suites $(Get-Date)" | Out-File -Encoding ascii $log
Get-CimInstance Win32_Processor | Select-Object -ExpandProperty Name | Out-File -Encoding ascii -Append $log
"busy before:" | Out-File -Encoding ascii -Append $log
Get-Process | Sort-Object CPU -Descending | Select-Object -First 6 Name,CPU | Format-Table | Out-String | Out-File -Encoding ascii -Append $log
cmd /c "$exe $suites --threads 1 --reps 5 --out $out >> $log 2>&1"
"exit $LASTEXITCODE $(Get-Date)" | Out-File -Encoding ascii -Append $log
Get-Content $log | Where-Object { $_ -notmatch '^wrote ' }
if (Test-Path "$out\cost.md") { Get-Content "$out\cost.md" }
