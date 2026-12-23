<#
.SYNOPSIS
    Publishes a SHA-256 verified Modesty release bundle into the firm deploy share
    and advances the canary or stable release channel.
.EXAMPLE
    .\publish-release.ps1 -Version "firm-2026.12.23-1" -Channel canary
    .\publish-release.ps1 -PromoteCanaryToStable
#>
[CmdletBinding()]
param(
    [string]$Version = "",
    [ValidateSet("canary", "stable")]
    [string]$Channel = "canary",
    [string]$DeployRoot = "\\WINHOST\M\modesty-deploy",
    [string]$BinaryPath = "",
    [string]$DesktopBinaryPath = "",
    [string]$SkillsSource = "",
    [switch]$SkipDesktop,
    [switch]$PromoteCanaryToStable
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$RepoRoot = Resolve-Path (Join-Path $ScriptDir "..\..")
$ChannelsDir = Join-Path $DeployRoot "channels"
$ReleasesDir = Join-Path $DeployRoot "releases"

New-Item -ItemType Directory -Force -Path $ChannelsDir, $ReleasesDir | Out-Null

if ($PromoteCanaryToStable) {
    $canaryPtr = Join-Path $ChannelsDir "canary.json"
    if (-not (Test-Path $canaryPtr)) {
        throw "No canary channel pointer found at $canaryPtr."
    }
    $canary = Get-Content -Path $canaryPtr -Raw | ConvertFrom-Json
    $stableObj = [PSCustomObject]@{
        channel     = "stable"
        version     = $canary.version
        sha256      = $canary.sha256
        promoted_at = (Get-Date).ToUniversalTime().ToString("o")
        promoted_by = "$env:USERNAME@$env:COMPUTERNAME"
    }
    $stablePath = Join-Path $ChannelsDir "stable.json"
    [IO.File]::WriteAllText($stablePath, ($stableObj | ConvertTo-Json -Depth 4), (New-Object Text.UTF8Encoding($false)))
    Write-Host "[publish-release] Promoted canary $($canary.version) -> stable ($stablePath)"
    return $stableObj
}

if (-not $Version) {
    $gitSha = "local"
    try { $gitSha = (& git -C $RepoRoot rev-parse --short HEAD 2>$null).Trim() } catch {}
    $Version = "firm-$(Get-Date -Format 'yyyyMMdd-HHmm')-$gitSha"
}
if (-not $BinaryPath) {
    $BinaryPath = Join-Path $RepoRoot "target\release\modesty.exe"
}
if (-not (Test-Path $BinaryPath)) {
    throw "modesty.exe not found at $BinaryPath. Build it first (`cargo build --release -p modesty-cli -p modesty-desktop`)."
}

$ReleaseDir = Join-Path $ReleasesDir $Version
$RelPluginsDir = Join-Path $ReleaseDir "plugins"
New-Item -ItemType Directory -Force -Path $ReleaseDir, $RelPluginsDir | Out-Null

$DestBin = Join-Path $ReleaseDir "modesty.exe"
Copy-Item -Path $BinaryPath -Destination $DestBin -Force
$Hash = (Get-FileHash -Path $DestBin -Algorithm SHA256).Hash.ToLowerInvariant()

Copy-Item -Path (Join-Path $ScriptDir "config.staff.toml") -Destination (Join-Path $ReleaseDir "config.firm.toml") -Force
Copy-Item -Path (Join-Path $ScriptDir "scopes.staff.toml") -Destination (Join-Path $ReleaseDir "scopes.staff.toml") -Force
Copy-Item -Path (Join-Path $ScriptDir "update-modesty.ps1") -Destination (Join-Path $ReleaseDir "update-modesty.ps1") -Force
Copy-Item -Path (Join-Path $ScriptDir "send-heartbeat.ps1") -Destination (Join-Path $ReleaseDir "send-heartbeat.ps1") -Force
Copy-Item -Path (Join-Path $ScriptDir "ModestyDesktop.psm1") -Destination (Join-Path $ReleaseDir "ModestyDesktop.psm1") -Force

foreach ($p in @("anydoc-mcp.toml", "openaccountants.toml", "zvec-grep.toml", "cua-history.toml", "oa-cite.toml.example")) {
    $srcP = Join-Path $ScriptDir "plugins\$p"
    if (Test-Path $srcP) {
        Copy-Item -Path $srcP -Destination (Join-Path $RelPluginsDir $p) -Force
    }
}

# Native desktop app: modesty-desktop.exe + desktop/ renderer assets, both
# SHA-256 verified into manifest.json before staff PCs install or update.
$Desktop = $null
if (-not $SkipDesktop) {
    Import-Module (Join-Path $ScriptDir "ModestyDesktop.psm1") -Force
    if (-not $DesktopBinaryPath) {
        $siblingDesktop = Join-Path (Split-Path -Parent $BinaryPath) "modesty-desktop.exe"
        if (Test-Path $siblingDesktop) {
            $DesktopBinaryPath = $siblingDesktop
        } else {
            $DesktopBinaryPath = Join-Path $RepoRoot "target\release\modesty-desktop.exe"
        }
    }
    $Desktop = Publish-ModestyDesktop `
        -DesktopExe $DesktopBinaryPath `
        -DesktopSource (Join-Path $RepoRoot "desktop") `
        -ReleaseDir $ReleaseDir
    Write-Host "[publish-release] Staged native desktop app (sha256=$($Desktop.binary_sha256.Substring(0,12)))"
}

if (-not $SkillsSource) {
    $shareSkills = Join-Path $DeployRoot "skills"
    if (Test-Path $shareSkills) { $SkillsSource = $shareSkills }
}
if ($SkillsSource -and (Test-Path $SkillsSource)) {
    $RelSkillsDir = Join-Path $ReleaseDir "skills"
    New-Item -ItemType Directory -Force -Path $RelSkillsDir | Out-Null
    Get-ChildItem -Path $SkillsSource -Directory | ForEach-Object {
        if (Test-Path (Join-Path $_.FullName "SKILL.md")) {
            Copy-Item -Path $_.FullName -Destination (Join-Path $RelSkillsDir $_.Name) -Recurse -Force
        }
    }
}

$Manifest = [PSCustomObject]@{
    version      = $Version
    channel      = $Channel
    sha256       = $Hash
    binary_bytes = (Get-Item $DestBin).Length
    desktop      = $Desktop
    published_at = (Get-Date).ToUniversalTime().ToString("o")
    published_by = "$env:USERNAME@$env:COMPUTERNAME"
}
[IO.File]::WriteAllText((Join-Path $ReleaseDir "manifest.json"), ($Manifest | ConvertTo-Json -Depth 4), (New-Object Text.UTF8Encoding($false)))

$ChannelPtr = [PSCustomObject]@{
    channel      = $Channel
    version      = $Version
    sha256       = $Hash
    published_at = $Manifest.published_at
}
$ChannelPath = Join-Path $ChannelsDir "$Channel.json"
[IO.File]::WriteAllText($ChannelPath, ($ChannelPtr | ConvertTo-Json -Depth 4), (New-Object Text.UTF8Encoding($false)))

Write-Host "[publish-release] Published $Version ($Channel) sha256=$Hash -> $ReleaseDir"
return $Manifest
