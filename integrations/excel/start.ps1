# Starts the local service behind "Modesty for Excel".
param(
  [string]$TokenFile = (Join-Path $env:LOCALAPPDATA "Modesty\gateway_token"),
  [string]$CertDir = (Join-Path $env:LOCALAPPDATA "Modesty\excel-cert"),
  [string]$Port = "8788",
  [string]$Modesty = "http://127.0.0.1:8790",
  [string]$Log = (Join-Path $env:USERPROFILE ".modesty\excel-bridge.log")
)
$ErrorActionPreference = "Stop"
$env:PORT = $Port
$env:MODESTY_EXCEL_ADAPTER_URL = "$Modesty/api/excel/ingest"
# Modesty accepts one key: the first of these that is set. An older Hermes add-in may have left the second.
$key = @($env:MODESTY_EXCEL_INGEST_TOKEN, $env:HERMES_EXCEL_INGEST_TOKEN) | Where-Object { "$_".Trim() } | Select-Object -First 1
if (-not $key) { $key = Get-Content -Path $TokenFile -Raw }
$env:MODESTY_EXCEL_INGEST_TOKEN = $key.Trim()
$env:MODESTY_EXCEL_TLS_CERT = Join-Path $CertDir "localhost.crt"
$env:MODESTY_EXCEL_TLS_KEY = Join-Path $CertDir "localhost.key"
New-Item -ItemType Directory -Force (Split-Path $Log) | Out-Null
Set-Location $PSScriptRoot
# install.ps1 puts its own copy of Node here, so the panel does not depend on what else is installed.
$node = Join-Path $PSScriptRoot "node\node.exe"
if (-not (Test-Path $node)) { $node = "node" }
# Node writes ordinary notes to its error stream. They must not stop this script.
$ErrorActionPreference = "Continue"
& $node (Join-Path $PSScriptRoot "broker\server.mjs") *>> $Log
exit $LASTEXITCODE
