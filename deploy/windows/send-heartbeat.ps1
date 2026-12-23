<#
.SYNOPSIS
    Sends a non-PII compliance and health heartbeat from a Windows Modesty workstation
    to Onyx's Fleet Health board (/api/modesty/heartbeat).
#>
[CmdletBinding()]
param(
    [string]$TargetUrl = "http://onyx-linux.tail0a1b2c.ts.net:8778/api/modesty/heartbeat",
    [string]$BindAddr = "127.0.0.1:8790",
    [string]$Channel = "stable",
    [string]$Token = ""
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$DataDir = if ($env:MODESTY_DATA_DIR -and $env:MODESTY_DATA_DIR.Trim()) {
    $env:MODESTY_DATA_DIR.Trim()
} elseif ($env:LOCALAPPDATA -and $env:LOCALAPPDATA.Trim()) {
    Join-Path $env:LOCALAPPDATA.Trim() "Modesty"
} else {
    Join-Path $env:USERPROFILE "AppData\Local\Modesty"
}
$LegacyDir = Join-Path $env:USERPROFILE ".modesty"

if (-not $Token) {
    $tokFile = Join-Path $DataDir "heartbeat_token"
    if (-not (Test-Path $tokFile)) {
        $legacyTok = Join-Path $LegacyDir "heartbeat_token"
        if (Test-Path $legacyTok) { $tokFile = $legacyTok }
    }
    if (-not (Test-Path $tokFile)) {
        throw "Heartbeat token not found at $tokFile."
    }
    $Token = (Get-Content -Path $tokFile -Raw).Trim()
}

$gwHeaders = @{}
$gwTokFile = Join-Path $DataDir "gateway_token"
if (-not (Test-Path $gwTokFile)) {
    $legacyGw = Join-Path $LegacyDir "gateway_token"
    if (Test-Path $legacyGw) { $gwTokFile = $legacyGw }
}
if (Test-Path $gwTokFile) {
    $gwTok = (Get-Content -Path $gwTokFile -Raw).Trim()
    if ($gwTok) { $gwHeaders["Authorization"] = "Bearer $gwTok" }
}

$health = Invoke-RestMethod -Uri "http://$BindAddr/api/health" -Headers $gwHeaders -TimeoutSec 5
$plugins = Invoke-RestMethod -Uri "http://$BindAddr/api/plugins" -Headers $gwHeaders -TimeoutSec 5
$docReader = Invoke-RestMethod -Uri "http://$BindAddr/api/doc-reader/status" -Headers $gwHeaders -TimeoutSec 5
$audit = Invoke-RestMethod -Method Post -Uri "http://$BindAddr/api/audit/verify" -Headers $gwHeaders -TimeoutSec 10

$relState = $null
$stateFile = Join-Path $DataDir "release-state.json"
if (-not (Test-Path $stateFile)) {
    $legacyState = Join-Path $LegacyDir "release-state.json"
    if (Test-Path $legacyState) { $stateFile = $legacyState }
}
if (Test-Path $stateFile) {
    try { $relState = Get-Content -Path $stateFile -Raw | ConvertFrom-Json } catch {}
}

$osCaption = ""
try { $osCaption = (Get-CimInstance Win32_OperatingSystem).Caption } catch { $osCaption = "Windows" }

$payload = [PSCustomObject]@{
    hostname              = $env:COMPUTERNAME
    os                    = $osCaption
    channel               = if ($relState -and $relState.channel) { $relState.channel } else { $Channel }
    version               = if ($relState -and $relState.version) { $relState.version } else { $health.version }
    sha256                = if ($relState -and $relState.sha256) { $relState.sha256 } else { "" }
    model                 = $health.model
    firm_config_active    = [bool]$health.firm_config_active
    auto_approve          = [bool]$health.auto_approve
    mcp_tool_count        = @($plugins.tools).Count
    doc_reader_backend    = $docReader.backend
    hindsight_bank        = $health.hindsight.bank
    hindsight_shared_bank = if ($health.hindsight.shared_bank) { $health.hindsight.shared_bank } else { "" }
    audit_ok              = [bool]$audit.ok
    audit_verified        = [int]$audit.verified
    audit_head_hash       = if ($audit.head_hash) { [string]$audit.head_hash } else { "" }
    uptime_secs           = [int]$health.uptime_secs
}

$json = $payload | ConvertTo-Json -Depth 4
$resp = Invoke-RestMethod -Method Post -Uri $TargetUrl -Headers @{ "Authorization" = "Bearer $Token" } -ContentType "application/json" -Body $json -TimeoutSec 10
return $resp
