param([int]$Port = 8768)
$dir = "$env:USERPROFILE\ghosthand"
$candidates = @(
  "$env:LOCALAPPDATA\Programs\Python\Python314\python.exe",
  "$env:LOCALAPPDATA\Programs\Python\Python313\python.exe",
  "$env:USERPROFILE\AppData\Local\hermes\hermes-agent\venv\Scripts\python.exe"
)
$py = $candidates | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $py) { $py = "python" }
Start-Process -FilePath $py -ArgumentList "$dir\ghosthand_limb.py", "--token-file", "$dir\token.txt", "--port", "$Port" -WindowStyle Hidden