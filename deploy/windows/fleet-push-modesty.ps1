<#
.SYNOPSIS
    Push Modesty Windows binaries (modesty.exe + native modesty-desktop.exe),
    desktop UI assets, firm config, and MCP manifests to staff PCs over SSH.
.EXAMPLE
    .\fleet-push-modesty.ps1 -Targets @("userb") -Stage push
    .\fleet-push-modesty.ps1 -Targets @("userb","robin-work","cameron","casey-pc","reception") -Stage check
#>
[CmdletBinding()]
param(
    [string[]]$Targets = @("userb"),
    [ValidateSet("check", "push")]
    [string]$Stage = "check",
    [string]$BinaryPath = "",
    [string]$DesktopBinaryPath = "",
    [switch]$SkipDesktop,
    [switch]$ForceConfig,
    [switch]$EnableSage50
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$RepoRoot = Resolve-Path (Join-Path $ScriptDir "..\..")

if ($Stage -eq "push") {
    if (-not $BinaryPath) {
        $Candidate = Join-Path $RepoRoot "target\release\modesty.exe"
        if (Test-Path $Candidate) { $BinaryPath = $Candidate }
    }
    if (-not $SkipDesktop -and -not $DesktopBinaryPath) {
        $DesktopCand = Join-Path $RepoRoot "target\release\modesty-desktop.exe"
        if (Test-Path $DesktopCand) { $DesktopBinaryPath = $DesktopCand }
    }
}

foreach ($hostName in $Targets) {
    Write-Host "`n=== [$hostName] ($Stage) ==="
    if ($Stage -eq "check") {
        $cmd = 'try { $h = Invoke-RestMethod http://127.0.0.1:8790/api/health -TimeoutSec 3; $p = Invoke-RestMethod http://127.0.0.1:8790/api/plugins -TimeoutSec 3; [PSCustomObject]@{Host=$env:COMPUTERNAME; Ok=$true; Version=$h.version; Model=$h.model; Firm=$h.firm_config_active; Tools=@($p.tools).Count} | ConvertTo-Json -Compress } catch { [PSCustomObject]@{Host=$env:COMPUTERNAME; Ok=$false; Error=$_.Exception.Message} | ConvertTo-Json -Compress }'
        & ssh -o ConnectTimeout=6 -o BatchMode=yes $hostName $cmd
        continue
    }

    if (-not $BinaryPath -or -not (Test-Path $BinaryPath)) {
        throw "BinaryPath '$BinaryPath' not found. Build modesty.exe first."
    }

    $remoteStagePs = '$env:LOCALAPPDATA\Modesty\staging'
    $remoteStageScp = 'AppData/Local/Modesty/staging'
    & ssh -o ConnectTimeout=6 -o BatchMode=yes $hostName "New-Item -ItemType Directory -Force -Path `"$remoteStagePs\plugins`" | Out-Null"
    & scp -q $BinaryPath "${hostName}:${remoteStageScp}/modesty.exe"
    & scp -q (Join-Path $ScriptDir "install-staff.ps1") "${hostName}:${remoteStageScp}/install-staff.ps1"
    & scp -q (Join-Path $ScriptDir "ModestyDesktop.psm1") "${hostName}:${remoteStageScp}/ModestyDesktop.psm1"
    & scp -q (Join-Path $ScriptDir "update-modesty.ps1") "${hostName}:${remoteStageScp}/update-modesty.ps1"
    & scp -q (Join-Path $ScriptDir "send-heartbeat.ps1") "${hostName}:${remoteStageScp}/send-heartbeat.ps1"
    & scp -q (Join-Path $ScriptDir "config.staff.toml") "${hostName}:${remoteStageScp}/config.staff.toml"
    & scp -q (Join-Path $ScriptDir "scopes.staff.toml") "${hostName}:${remoteStageScp}/scopes.staff.toml"
    & scp -q -r (Join-Path $ScriptDir "plugins") "${hostName}:${remoteStageScp}/"

    $flags = @("-BinaryPath", "`"$remoteStagePs\modesty.exe`"")
    if (-not $SkipDesktop -and $DesktopBinaryPath -and (Test-Path $DesktopBinaryPath)) {
        & scp -q $DesktopBinaryPath "${hostName}:${remoteStageScp}/modesty-desktop.exe"
        & ssh -o ConnectTimeout=6 -o BatchMode=yes $hostName "New-Item -ItemType Directory -Force -Path `"$remoteStagePs\desktop`" | Out-Null"
        & scp -q -r (Join-Path $RepoRoot "desktop\renderer") "${hostName}:${remoteStageScp}/desktop/"
        & scp -q -r (Join-Path $RepoRoot "desktop\widget") "${hostName}:${remoteStageScp}/desktop/"
        foreach ($asset in @("icon.ico", "icon.png", "icon-light.png", "BRAND.md", "launch.cmd")) {
            $assetPath = Join-Path $RepoRoot "desktop\$asset"
            if (Test-Path $assetPath) {
                & scp -q $assetPath "${hostName}:${remoteStageScp}/desktop/$asset"
            }
        }
        $flags += @("-DesktopBinaryPath", "`"$remoteStagePs\modesty-desktop.exe`"")
        $flags += @("-DesktopAssetsPath", "`"$remoteStagePs\desktop`"")
    } else {
        $flags += "-SkipDesktop"
    }

    if ($ForceConfig) { $flags += "-ForceConfig" }
    if ($EnableSage50) { $flags += "-EnableSage50" }
    $flagStr = $flags -join " "
    & ssh -o ConnectTimeout=10 -o BatchMode=yes $hostName "powershell -NoProfile -ExecutionPolicy Bypass -File `"$remoteStagePs\install-staff.ps1`" $flagStr"
}
