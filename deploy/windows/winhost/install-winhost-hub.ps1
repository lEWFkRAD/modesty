<#
.SYNOPSIS
    Installs and configures the Contoso Firm Modesty Hub on WINHOST, replacing
    WINHOST's multi-profile Hermes gateway while leaving standalone HTTP MCP
    servers (:8091-:8096) intact.
.EXAMPLE
    .\install-winhost-hub.ps1 -BinaryPath "\\WINHOST\M\modesty-deploy\releases\<ver>\modesty.exe"
#>
[CmdletBinding()]
param(
    [string]$BinaryPath = "",
    [string]$BindAddr = "127.0.0.1:8790",
    [switch]$ForceConfig,
    [switch]$SkipTask
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$WinDeployDir = Split-Path -Parent $ScriptDir
$RepoRoot = Resolve-Path (Join-Path $WinDeployDir "..\..")

Import-Module (Join-Path $WinDeployDir "ModestyDesktop.psm1") -Force

$DataDir = Get-ModestyDataDir
$BinDir = Join-Path $env:USERPROFILE ".local\bin"
$DestBin = Join-Path $BinDir "modesty.exe"
$PluginsDir = Join-Path $DataDir "plugins"
$BackupStamp = Get-Date -Format "yyyyMMdd-HHmmss"

if (-not $BinaryPath) {
    $cand = Join-Path $RepoRoot "target\release\modesty.exe"
    if (Test-Path $cand) { $BinaryPath = $cand }
}

New-Item -ItemType Directory -Force -Path $DataDir, $BinDir, $PluginsDir | Out-Null

if ($BinaryPath -and (Test-Path $BinaryPath)) {
    $task = Get-ScheduledTask -TaskName "Modesty Hub" -ErrorAction SilentlyContinue
    if ($task) { Stop-ScheduledTask -TaskName "Modesty Hub" -ErrorAction SilentlyContinue }
    Get-Process -Name "modesty" -ErrorAction SilentlyContinue | ForEach-Object {
        try { Stop-Process -Id $_.Id -Force -ErrorAction SilentlyContinue } catch {}
    }
    Start-Sleep -Milliseconds 600
    if (Test-Path $DestBin) {
        Copy-Item -Path $DestBin -Destination "$DestBin.bak-$BackupStamp" -Force
    }
    Copy-Item -Path $BinaryPath -Destination $DestBin -Force
} elseif (-not (Test-Path $DestBin)) {
    throw "modesty.exe not found. Build or pass -BinaryPath."
}

$FirmCfgDest = Join-Path $DataDir "config.firm.toml"
$UserCfgDest = Join-Path $DataDir "config.toml"
$ScopesDest = Join-Path $DataDir "scopes.toml"

$firmText = (Get-Content -Path (Join-Path $ScriptDir "config.winhost.toml") -Raw) -replace 'bind_addr = "127\.0\.0\.1:8790"', "bind_addr = `"$BindAddr`""
[System.IO.File]::WriteAllText($FirmCfgDest, $firmText, (New-Object System.Text.UTF8Encoding($false)))

if ($ForceConfig -or -not (Test-Path $UserCfgDest)) {
    [System.IO.File]::WriteAllText($UserCfgDest, $firmText, (New-Object System.Text.UTF8Encoding($false)))
}
if ($ForceConfig -or -not (Test-Path $ScopesDest)) {
    Copy-Item -Path (Join-Path $ScriptDir "scopes.winhost.toml") -Destination $ScopesDest -Force
}

# Wire WINHOST's standalone HTTP MCP servers over loopback / tailnet
foreach ($name in @("anydoc-mcp.toml", "openaccountants.toml", "zvec-grep.toml")) {
    Copy-Item -Path (Join-Path $WinDeployDir "plugins\$name") -Destination (Join-Path $PluginsDir $name) -Force
}

$TokenFile = Join-Path $DataDir "gateway_token"
if (-not (Test-Path $TokenFile)) {
    $bytes = New-Object byte[] 32
    [System.Security.Cryptography.RandomNumberGenerator]::Create().GetBytes($bytes)
    $hex = ($bytes | ForEach-Object { $_.ToString("x2") }) -join ""
    [System.IO.File]::WriteAllText($TokenFile, $hex, (New-Object System.Text.UTF8Encoding($false)))
    & icacls $TokenFile /inheritance:r /grant:r "${env:USERNAME}:(F)" /Q | Out-Null
}

if (-not $SkipTask) {
    $action = New-ScheduledTaskAction -Execute $DestBin -Argument "serve --bind $BindAddr" -WorkingDirectory $env:USERPROFILE
    $trig1 = New-ScheduledTaskTrigger -AtStartup
    $trig2 = New-ScheduledTaskTrigger -AtLogOn -User $env:USERNAME
    $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -RestartCount 3 -RestartInterval (New-TimeSpan -Minutes 1) -ExecutionTimeLimit ([TimeSpan]::Zero)
    $principal = New-ScheduledTaskPrincipal -UserId $env:USERNAME -LogonType S4U
    Register-ScheduledTask -TaskName "Modesty Hub" -Action $action -Trigger @($trig1, $trig2) -Settings $settings -Principal $principal -Force | Out-Null
    Start-ScheduledTask -TaskName "Modesty Hub"
}

Start-Sleep -Seconds 2
$h = Invoke-RestMethod -Uri "http://$BindAddr/api/health" -TimeoutSec 5
Write-Host "[winhost-hub] Live on http://$BindAddr -> model=$($h.model) firm=$($h.firm_config_active)"
Write-Host ""
Write-Host "Next steps on WINHOST:"
Write-Host "  1. Store vault secrets for opt-in MCPs (contoso_clients, team-wiki) and Telegram:"
Write-Host "       modesty secret set firm contoso_clients_token"
Write-Host "       modesty secret set firm team_wiki_token"
Write-Host "       modesty secret set telegram bot_token"
Write-Host "  2. Pair E2EE peer messaging with Onyx-Linux:"
Write-Host "       modesty peer init --name winhost"
Write-Host "       modesty peer invite    # import on Onyx-Linux via: modesty peer accept <invite>"
Write-Host "  3. Expose over Tailscale Serve (optional remote API):"
Write-Host "       tailscale serve --bg --https=8790 http://$BindAddr"
