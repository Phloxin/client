param([string]$tag = "a", [string]$suite = "aec", [string]$only = "sonora.aec,aec3rs.aec,pylon.aec", [int]$threads = 6)
$root = "C:\Users\Chris\pylon-scratch\mic-spike"
$exe = "$root\t$tag\release\mic-spike.exe"
$out = "$root\out-$tag"
$log = "$root\run2-$tag.log"
"run $suite $only $(Get-Date)" | Out-File -Encoding ascii $log
cmd /c "$exe $suite --threads $threads --only $only --out $out >> $log 2>&1"
"exit $LASTEXITCODE $(Get-Date)" | Out-File -Encoding ascii -Append $log
Get-Content $log | Where-Object { $_ -notmatch '^wrote ' }
