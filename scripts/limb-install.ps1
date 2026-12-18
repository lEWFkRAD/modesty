param([int]$Port = 8768)
$dir = "$env:USERPROFILE\ghosthand"
# stop any existing limb process
Get-CimInstance Win32_Process | Where-Object { $_.CommandLine -like "*ghosthand_limb*" } | ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
Start-Sleep -Seconds 1
# register autostart scheduled task
schtasks /Create /TN GhosthandLimb /TR "powershell -ExecutionPolicy Bypass -File $dir\limb-start.ps1 -Port $Port" /SC ONLOGON /F | Out-Null
# start now
& "$dir\limb-start.ps1" -Port $Port
Start-Sleep -Seconds 3
$token = Get-Content "$dir\token.txt"
try {
  $r = Invoke-WebRequest -Uri "http://127.0.0.1:$Port/health" -Headers @{Authorization = "Bearer $token"} -UseBasicParsing -TimeoutSec 5
  Write-Output "LIMB-OK $($r.Content)"
} catch {
  Write-Output "LIMB-FAIL $($_.Exception.Message)"
}