# Ghosthand Limb deploy for Windows (run via: powershell -ExecutionPolicy Bypass -File ghosthand_limb_deploy.ps1 -PythonExe <path>)
param([string]$PythonExe = "python")
$dir = "$env:USERPROFILE\ghosthand"
New-Item -ItemType Directory -Force -Path $dir | Out-Null
$token = Get-Content "$dir\token.txt" -ErrorAction SilentlyContinue
if (-not $token) { $token = -join ((48..57)+(97..122) | Get-Random -Count 32 | ForEach-Object {[char]$_}); Set-Content -Path "$dir\token.txt" -Value $token -NoNewline }
# stop any existing limb
Get-Process python,pythonw -ErrorAction SilentlyContinue | Where-Object { $_.Path -like "*ghosthand*" -or $_.CommandLine -like "*ghosthand_limb*" } | Stop-Process -Force -ErrorAction SilentlyContinue
Start-Sleep -Seconds 1
$argList = @("$dir\ghosthand_limb.py", "--token-file", "$dir\token.txt", "--port", "8768")
Start-Process -FilePath $PythonExe -ArgumentList $argList -WindowStyle Hidden
Start-Sleep -Seconds 3
try {
  $r = Invoke-WebRequest -Uri "http://127.0.0.1:8768/health" -Headers @{Authorization = "Bearer $token"} -UseBasicParsing -TimeoutSec 5
  Write-Output "LIMB-OK $($r.Content)"
} catch {
  Write-Output "LIMB-FAIL $($_.Exception.Message)"
}