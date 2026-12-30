<#
.SYNOPSIS
    Zero-toolchain SHA-256 pull updater for Windows firm workstations.
.DESCRIPTION
    Checks a firm release channel (canary or stable) on \\WINHOST\M\modesty-deploy
    (or a local test root), verifies modesty.exe SHA-256 before touching disk,
    migrates legacy ~/.modesty state to %LOCALAPPDATA%\Modesty if needed, updates
    ONLY fleet-owned files (modesty.exe, config.firm.toml, scopes.toml, fleet MCP
    manifests, skills), preserves all user state and opt-in plugins, restarts
    Modesty Server, and automatically rolls back if /api/health fails. Then updates
    the native modesty-desktop.exe app and desktop/ assets after checking their
    SHA-256 hashes against manifest.json.
#>
[CmdletBinding()]
param(
    [string]$DeployRoot = "\\WINHOST\M\modesty-deploy",
    [ValidateSet("canary", "stable")]
    [string]$Channel = "stable",
    [string]$BindAddr = "127.0.0.1:8790",
    [switch]$Force
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

function Resolve-LocalDataDir {
    if ($env:MODESTY_DATA_DIR -and $env:MODESTY_DATA_DIR.Trim()) {
        $raw = $env:MODESTY_DATA_DIR.Trim()
        if ($raw -eq '~') { return $env:USERPROFILE }
        if ($raw.StartsWith('~/') -or $raw.StartsWith('~\')) {
            return Join-Path $env:USERPROFILE ($raw.Substring(2) -replace '/', '\')
        }
        return $raw
    }
    if ($env:LOCALAPPDATA -and $env:LOCALAPPDATA.Trim()) {
        return Join-Path $env:LOCALAPPDATA.Trim() "Modesty"
    }
    return Join-Path $env:USERPROFILE "AppData\Local\Modesty"
}

$DataDir = Resolve-LocalDataDir
$BinDir = Join-Path $env:USERPROFILE ".local\bin"
$DestBin = Join-Path $BinDir "modesty.exe"
$PluginsDir = Join-Path $DataDir "plugins"
$SkillsDir = Join-Path $DataDir "skills"
$StatePath = Join-Path $DataDir "release-state.json"
$LogPath = Join-Path $DataDir "updater.log"

New-Item -ItemType Directory -Force -Path $DataDir, $BinDir, $PluginsDir, $SkillsDir | Out-Null

function Write-Log {
    param([string]$Msg)
    $line = "$(Get-Date -Format 'yyyy-MM-dd HH:mm:ss')  $Msg"
    Add-Content -Path $LogPath -Value $line
    Write-Host "[modesty-updater] $Msg"
}

function Test-Healthy {
    param([string]$Addr)
    try {
        $h = Invoke-RestMethod -Uri "http://$Addr/api/health" -TimeoutSec 3
        return ($h.ok -eq $true -or $h.status -eq "ok")
    } catch {
        return $false
    }
}

function Get-MissingVaultSecrets {
    # A firm config can point api_key at this PC's vault (secret://scope/name). Installing
    # one before the secret is stored takes the desk down, so report what is missing.
    param([string]$FirmConfig, [string]$Modesty, [string]$Data)
    if (-not (Test-Path -LiteralPath $FirmConfig)) { return @() }
    $needed = @(Select-String -LiteralPath $FirmConfig -Pattern '^\s*api_key\s*=\s*["''](secret://[^"'']+)["'']' |
        ForEach-Object { $_.Matches[0].Groups[1].Value })
    if ($needed.Count -eq 0) { return @() }
    $stored = @()
    if (Test-Path -LiteralPath $Modesty) {
        $ErrorActionPreference = "Continue"
        # Lists names only, never values.
        $stored = @(& $Modesty secret list --data-dir $Data 2>$null | ForEach-Object { ([string]$_).Trim() })
        $global:LASTEXITCODE = 0
    }
    return @($needed | Where-Object { $stored -notcontains $_ })
}

function Restore-FirmConfig {
    # Put back the fleet config files saved before the update.
    foreach ($name in @("config.firm.toml", "scopes.toml")) {
        $prev = Join-Path $DataDir "$name.prev"
        try {
            if (Test-Path -LiteralPath $prev) {
                Copy-Item -LiteralPath $prev -Destination (Join-Path $DataDir $name) -Force
            }
        } catch { Write-Log "WARNING: could not restore ${name}: $($_.Exception.Message)" }
    }
}

$ChannelFile = Join-Path $DeployRoot "channels\$Channel.json"
if (-not (Test-Path $ChannelFile)) {
    Write-Log "Channel file unavailable: $ChannelFile (skipping)"
    exit 0
}

$Ptr = Get-Content -Path $ChannelFile -Raw | ConvertFrom-Json
$TargetVersion = [string]$Ptr.version
$ExpectedHash = ([string]$Ptr.sha256).ToLowerInvariant()
$ReleaseDir = Join-Path $DeployRoot "releases\$TargetVersion"
$SrcBin = Join-Path $ReleaseDir "modesty.exe"

if (-not (Test-Path $SrcBin)) {
    throw "Release binary missing: $SrcBin"
}

$CurrentState = $null
if (Test-Path $StatePath) {
    try { $CurrentState = Get-Content -Path $StatePath -Raw | ConvertFrom-Json } catch {}
}

if (-not $Force -and $CurrentState -and $CurrentState.version -eq $TargetVersion -and $CurrentState.sha256 -eq $ExpectedHash -and (Test-Path $DestBin)) {
    Write-Log "Up to date ($Channel @ $TargetVersion)"
    exit 0
}

# Leave a working desk alone until every secret the new firm config needs is stored here.
$Missing = @(Get-MissingVaultSecrets -FirmConfig (Join-Path $ReleaseDir "config.firm.toml") -Modesty $DestBin -Data $DataDir)
if ($Missing.Count -gt 0) {
    Write-Log "SKIPPED ${TargetVersion}: not stored in this PC's vault: $($Missing -join ', '). Staying on the current version."
    exit 0
}

# 0. Load ModestyDesktop helper from the release (or local copy) and migrate legacy ~/.modesty
$DesktopModule = Join-Path $ReleaseDir "ModestyDesktop.psm1"
if (-not (Test-Path $DesktopModule)) {
    $localMod = Join-Path $DataDir "ModestyDesktop.psm1"
    if (Test-Path $localMod) { $DesktopModule = $localMod }
}
if (Test-Path $DesktopModule) {
    Import-Module $DesktopModule -Force
    if (Get-Command Migrate-ModestyLegacyDataDir -ErrorAction SilentlyContinue) {
        $mig = Migrate-ModestyLegacyDataDir -TargetDataDir $DataDir
        if ($mig.migrated) {
            Write-Log "Migrated $($mig.copied_files) user files from $($mig.legacy_dir) -> $DataDir"
        }
        if ($mig.config_repaired) {
            Write-Log "Repaired stale legacy data_dir/model defaults in $DataDir\config.toml"
        }
    }
}

# 1. Verify SHA-256 BEFORE touching the running workstation binary (fail-closed)
$ActualHash = (Get-FileHash -Path $SrcBin -Algorithm SHA256).Hash.ToLowerInvariant()
if ($ActualHash -ne $ExpectedHash) {
    throw "SHA-256 mismatch for $SrcBin! Expected=$ExpectedHash Actual=$ActualHash. Aborting update."
}
Write-Log "Verified SHA-256 for $TargetVersion ($ActualHash)"

# 2. Stop running server and back up current binary
$BackupBin = ""
if (Test-Path $DestBin) {
    $BackupBin = "$DestBin.prev"
    Copy-Item -Path $DestBin -Destination $BackupBin -Force
}
foreach ($name in @("config.firm.toml", "scopes.toml")) {
    $cur = Join-Path $DataDir $name
    $prev = "$cur.prev"
    if (Test-Path -LiteralPath $cur) { Copy-Item -LiteralPath $cur -Destination $prev -Force }
    elseif (Test-Path -LiteralPath $prev) { Remove-Item -LiteralPath $prev -Force }
}

$task = Get-ScheduledTask -TaskName "Modesty Server" -ErrorAction SilentlyContinue
if ($task) { Stop-ScheduledTask -TaskName "Modesty Server" -ErrorAction SilentlyContinue }
Get-Process -Name "modesty" -ErrorAction SilentlyContinue | ForEach-Object {
    try { Stop-Process -Id $_.Id -Force -ErrorAction SilentlyContinue } catch {}
}
Start-Sleep -Milliseconds 700

# 3. Install fleet-owned payload (never touches user config.toml, vault, sessions, audit, or opt-in plugins)
# Whatever goes wrong here, the desk must not be left without a running server.
try {
    # A virus scanner or a late child process can hold the file for a moment.
    for ($try = 1; ; $try++) {
        try { Copy-Item -Path $SrcBin -Destination $DestBin -Force; break } catch {
            if ($try -ge 20) { throw }
            Get-Process -Name "modesty" -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
            Start-Sleep -Milliseconds 500
        }
    }

    $FirmCfg = Join-Path $ReleaseDir "config.firm.toml"
    if (Test-Path $FirmCfg) {
        Copy-Item -Path $FirmCfg -Destination (Join-Path $DataDir "config.firm.toml") -Force
    }
    $FirmScopes = Join-Path $ReleaseDir "scopes.staff.toml"
    if (Test-Path $FirmScopes) {
        Copy-Item -Path $FirmScopes -Destination (Join-Path $DataDir "scopes.toml") -Force
    }
    foreach ($p in @("anydoc-mcp.toml", "openaccountants.toml", "zvec-grep.toml")) {
        $srcP = Join-Path $ReleaseDir "plugins\$p"
        if (Test-Path $srcP) { Copy-Item -Path $srcP -Destination (Join-Path $PluginsDir $p) -Force }
    }
    if ((Test-Path "C:\ProgramData\Contoso\Cua\bin\cua-driver.exe") -and (Test-Path (Join-Path $ReleaseDir "plugins\cua-history.toml"))) {
        Copy-Item -Path (Join-Path $ReleaseDir "plugins\cua-history.toml") -Destination (Join-Path $PluginsDir "cua-history.toml") -Force
    }

    $RelSkills = Join-Path $ReleaseDir "skills"
    if (Test-Path $RelSkills) {
        Get-ChildItem -Path $RelSkills -Directory | ForEach-Object {
            if (Test-Path (Join-Path $_.FullName "SKILL.md")) {
                Copy-Item -Path $_.FullName -Destination (Join-Path $SkillsDir $_.Name) -Recurse -Force
            }
        }
    }
} catch {
    $why = $_.Exception.Message
    Write-Log "UPDATE FAILED while copying $TargetVersion, starting the previous version again: $why"
    if ($BackupBin -and (Test-Path $BackupBin)) {
        try { Copy-Item -Path $BackupBin -Destination $DestBin -Force } catch { Write-Log "WARNING: could not restore modesty.exe: $($_.Exception.Message)" }
    }
    Restore-FirmConfig
    if ($task) { Start-ScheduledTask -TaskName "Modesty Server" }
    else { Start-Process -FilePath $DestBin -ArgumentList @("serve", "--bind", $BindAddr) -WindowStyle Hidden }
    throw "Update to $TargetVersion failed: $why"
}

# 4. Restart and health-check (with automatic binary rollback)
if ($task) {
    Start-ScheduledTask -TaskName "Modesty Server"
} else {
    Start-Process -FilePath $DestBin -ArgumentList @("serve", "--bind", $BindAddr) -WindowStyle Hidden
}

$Healthy = $false
for ($i = 0; $i -lt 30; $i++) {
    Start-Sleep -Milliseconds 350
    if (Test-Healthy -Addr $BindAddr) {
        $Healthy = $true
        break
    }
}

if (-not $Healthy) {
    Write-Log "HEALTH CHECK FAILED after updating to $TargetVersion! Rolling back."
    if ($BackupBin -and (Test-Path $BackupBin)) {
        Get-Process -Name "modesty" -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
        Start-Sleep -Milliseconds 600
        Copy-Item -Path $BackupBin -Destination $DestBin -Force
        Restore-FirmConfig
        if ($task) { Start-ScheduledTask -TaskName "Modesty Server" }
    }
    throw "Update to $TargetVersion failed health check and was rolled back."
}

$NewState = [PSCustomObject]@{
    channel    = $Channel
    version    = $TargetVersion
    sha256     = $ActualHash
    updated_at = (Get-Date).ToUniversalTime().ToString("o")
}
[IO.File]::WriteAllText($StatePath, ($NewState | ConvertTo-Json -Depth 4), (New-Object Text.UTF8Encoding($false)))

# 5. Native desktop app (hash-verified; a failure here never rolls back the server)
$ManifestPath = Join-Path $ReleaseDir "manifest.json"
$RelDesktop = $null
if (Test-Path $ManifestPath) {
    $rel = Get-Content -Path $ManifestPath -Raw | ConvertFrom-Json
    if ($rel.PSObject.Properties["desktop"]) { $RelDesktop = $rel.desktop }
}
if ($RelDesktop -and (Test-Path $DesktopModule)) {
    try {
        Import-Module $DesktopModule -Force
        # Always refresh the Start-menu entry; touch the desktop icon only if
        # the user still has one (don't resurrect a deleted shortcut daily).
        $ShortcutDirs = @(Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs")
        $UserDesktop = [Environment]::GetFolderPath("Desktop")
        if (Test-Path (Join-Path $UserDesktop "Modesty.lnk")) { $ShortcutDirs += $UserDesktop }

        $relExe = Join-Path $ReleaseDir "modesty-desktop.exe"
        $relAssets = Join-Path $ReleaseDir "desktop"
        if ($RelDesktop.PSObject.Properties["binary_sha256"] -and (Test-Path $relExe)) {
            $d = Install-ModestyDesktop `
                -DesktopExe $relExe `
                -AssetsSource $relAssets `
                -ExpectedBinaryHash $RelDesktop.binary_sha256 `
                -ExpectedAssetsHash $RelDesktop.assets_tree_sha256 `
                -InstallRoot $DataDir `
                -ShortcutDirs $ShortcutDirs
            Write-Log "Native desktop app updated (sha256=$($d.binary_sha256.Substring(0,12)))"
        } else {
            Write-Log "WARNING: release desktop manifest is not native format; skipping desktop update."
        }
    } catch {
        Write-Log "WARNING: desktop app update failed: $($_.Exception.Message)"
    }
}

# 6. Refresh helper scripts in %LOCALAPPDATA%\Modesty so scheduled tasks pick up updates
foreach ($helper in @("ModestyDesktop.psm1", "send-heartbeat.ps1", "update-modesty.ps1")) {
    $srcH = Join-Path $ReleaseDir $helper
    if (Test-Path $srcH) {
        Copy-Item -Path $srcH -Destination (Join-Path $DataDir $helper) -Force
    }
}

# 6b. Repoint legacy ~/.modesty scheduled tasks onto %LOCALAPPDATA%\Modesty if present
foreach ($taskSpec in @(
    @{ Name = "Modesty Updater"; Script = "update-modesty.ps1" },
    @{ Name = "Modesty Heartbeat"; Script = "send-heartbeat.ps1" }
)) {
    try {
        $existing = Get-ScheduledTask -TaskName $taskSpec.Name -ErrorAction SilentlyContinue
        if ($existing -and $existing.Actions.Count -gt 0) {
            $oldArgs = [string]$existing.Actions[0].Arguments
            $legacyPattern = [regex]::Escape((Join-Path $env:USERPROFILE ".modesty\$($taskSpec.Script)"))
            if ($oldArgs -match $legacyPattern) {
                $replacementPath = (Join-Path $DataDir $taskSpec.Script) -replace '\$', '$$$$'
                $newArgs = [regex]::Replace($oldArgs, $legacyPattern, $replacementPath)
                $newAction = New-ScheduledTaskAction -Execute $existing.Actions[0].Execute -Argument $newArgs
                Set-ScheduledTask -TaskName $taskSpec.Name -Action $newAction | Out-Null
                Write-Log "Migrated scheduled task '$($taskSpec.Name)' script path -> $DataDir"
            }
        }
    } catch {
        Write-Log "WARNING: could not repoint scheduled task '$($taskSpec.Name)': $($_.Exception.Message)"
    }
}

Write-Log "OK: updated to $TargetVersion ($Channel)"
return $NewState
