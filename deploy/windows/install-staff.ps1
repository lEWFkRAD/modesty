<#
.SYNOPSIS
    Idempotent installer for Contoso Firm Modesty on Windows workstations.
.DESCRIPTION
    Installs modesty.exe, firm config.firm.toml / config.toml / scopes.toml under
    %LOCALAPPDATA%\Modesty (with non-destructive migration from legacy ~/.modesty),
    WINHOST + local MCP plugins, firm SKILL.md library, and the user-level
    'Modesty Server' Scheduled Task with health-checked restart and automatic
    binary rollback on failure. Then installs the native Rust modesty-desktop.exe
    and desktop/ renderer assets with Start-menu and desktop shortcuts (skip with
    -SkipDesktop / -NoDesktopShortcut).
#>
[CmdletBinding()]
param(
    [string]$BinaryPath = "",
    [string]$DesktopBinaryPath = "",
    [string]$DesktopAssetsPath = "",
    [string]$SkillsSource = "",
    [string]$BindAddr = "127.0.0.1:8790",
    [ValidateSet("canary", "stable")]
    [string]$Channel = "stable",
    [string]$DeployRoot = "\\WINHOST\M\modesty-deploy",
    [string]$HeartbeatUrl = "",
    [string]$HeartbeatToken = "",
    [switch]$ForceConfig,
    [switch]$EnableOaCite,
    [switch]$EnableSage50,
    [string]$Sage50Script = "",
    [switch]$InstallUpdaterTask,
    [switch]$SkipTask,
    [switch]$SkipSkills,
    [switch]$SkipDesktop,
    [switch]$NoDesktopShortcut
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$ScriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$RepoRoot = $null
$candRoot = Join-Path $ScriptDir "..\.."
if (Test-Path -LiteralPath (Join-Path $candRoot "Cargo.toml")) {
    $RepoRoot = (Resolve-Path -LiteralPath $candRoot).ProviderPath
}

Import-Module (Join-Path $ScriptDir "ModestyDesktop.psm1") -Force

$DataDir = Get-ModestyDataDir
$BinDir = Join-Path $env:USERPROFILE ".local\bin"
$DestBin = Join-Path $BinDir "modesty.exe"
$PluginsDir = Join-Path $DataDir "plugins"
$SkillsDir = Join-Path $DataDir "skills"
$BackupStamp = Get-Date -Format "yyyyMMdd-HHmmss"

if (-not $BinaryPath -and $RepoRoot) {
    $Candidate = Join-Path $RepoRoot "target\release\modesty.exe"
    if (Test-Path $Candidate) { $BinaryPath = $Candidate }
}

New-Item -ItemType Directory -Force -Path $DataDir, $BinDir, $PluginsDir, $SkillsDir | Out-Null

# 0. Non-destructively migrate legacy %USERPROFILE%\.modesty user state if present
$migration = Migrate-ModestyLegacyDataDir -TargetDataDir $DataDir
if ($migration.migrated) {
    Write-Host "[modesty-install] Migrated $($migration.copied_files) user files from $($migration.legacy_dir) -> $DataDir"
}
if ($migration.config_repaired) {
    Write-Host "[modesty-install] Updated legacy data_dir/model defaults in $DataDir\config.toml"
}

function Test-ModestyHealth {
    param([string]$Addr)
    try {
        $resp = Invoke-RestMethod -Uri "http://$Addr/api/health" -TimeoutSec 3
        return ($resp.status -eq "ok" -or $resp.ok -eq $true)
    } catch {
        return $false
    }
}

function Stop-ModestyServer {
    $task = Get-ScheduledTask -TaskName "Modesty Server" -ErrorAction SilentlyContinue
    if ($task) {
        Stop-ScheduledTask -TaskName "Modesty Server" -ErrorAction SilentlyContinue
    }
    Get-Process -Name "modesty" -ErrorAction SilentlyContinue | ForEach-Object {
        try { Stop-Process -Id $_.Id -Force -ErrorAction SilentlyContinue } catch {}
    }
    Start-Sleep -Milliseconds 600
}

function Start-ModestyServer {
    param([string]$ExePath, [string]$Addr)
    if ($SkipTask) {
        Start-Process -FilePath $ExePath -ArgumentList @("serve", "--bind", $Addr) -WindowStyle Hidden
        return
    }
    $taskName = "Modesty Server"
    $action = New-ScheduledTaskAction -Execute $ExePath -Argument "serve --bind $Addr" -WorkingDirectory $env:USERPROFILE
    $trig1 = New-ScheduledTaskTrigger -AtLogOn -User $env:USERNAME
    $trig2 = New-ScheduledTaskTrigger -AtStartup
    $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -RestartCount 3 -RestartInterval (New-TimeSpan -Minutes 1) -ExecutionTimeLimit ([TimeSpan]::Zero)
    $principal = New-ScheduledTaskPrincipal -UserId $env:USERNAME -LogonType S4U
    Register-ScheduledTask -TaskName $taskName -Action $action -Trigger @($trig1, $trig2) -Settings $settings -Principal $principal -Force | Out-Null
    Start-ScheduledTask -TaskName $taskName
}

function Get-MissingModelKey {
    # config.staff.toml reads the model key from this PC's vault (secret://scope/name).
    # Returns that name when it is not stored here; without it Modesty starts but cannot answer.
    param([string]$ExePath)
    $wanted = [regex]::Match((Get-Content -Path $ConfigSrc -Raw), '(?m)^\s*api_key\s*=\s*"(secret://[^"]+)"')
    if (-not $wanted.Success) { return "" }
    $ErrorActionPreference = "Continue"
    # Lists names only, never values.
    $stored = @(& $ExePath secret list --data-dir $DataDir 2>$null | ForEach-Object { ([string]$_).Trim() })
    $global:LASTEXITCODE = 0
    if ($stored -contains $wanted.Groups[1].Value) { return "" }
    return $wanted.Groups[1].Value
}

$ConfigSrc = Join-Path $ScriptDir "config.staff.toml"
$StoreKeyHint = "Store it with: & '$DestBin' secret set model api_key --data-dir '$DataDir'"

# Leave a working desk alone until the key is stored.
if (Test-Path $DestBin) {
    $missingKey = Get-MissingModelKey -ExePath $DestBin
    if ($missingKey) { throw "$missingKey is not in this PC's vault, nothing was changed. $StoreKeyHint" }
}

# 1. Install binary with backup + rollback guard
$BackupBin = ""
if ($BinaryPath -and (Test-Path $BinaryPath)) {
    Write-Host "[modesty-install] Installing binary from $BinaryPath -> $DestBin"
    Stop-ModestyServer
    if (Test-Path $DestBin) {
        $BackupBin = "$DestBin.bak-$BackupStamp"
        Copy-Item -Path $DestBin -Destination $BackupBin -Force
    }
    Copy-Item -Path $BinaryPath -Destination $DestBin -Force
} elseif (-not (Test-Path $DestBin)) {
    throw "modesty.exe not found. Build it first (`cargo build --release -p modesty-cli -p modesty-desktop`) or pass -BinaryPath."
}

# 2. Layered firm config (config.firm.toml = fleet-locked base; config.toml = per-desk preferences)
$FirmConfigDest = Join-Path $DataDir "config.firm.toml"
$ConfigDest = Join-Path $DataDir "config.toml"

if (Test-Path $FirmConfigDest) {
    Copy-Item -Path $FirmConfigDest -Destination "$FirmConfigDest.bak-$BackupStamp" -Force
}
$firmText = Get-Content -Path $ConfigSrc -Raw
$firmText = $firmText -replace 'bind_addr = "127\.0\.0\.1:8790"', "bind_addr = `"$BindAddr`""
[System.IO.File]::WriteAllText($FirmConfigDest, $firmText, (New-Object System.Text.UTF8Encoding($false)))
Write-Host "[modesty-install] Applied fleet-locked config.firm.toml -> $FirmConfigDest"

$DeskSlug = ($env:COMPUTERNAME.ToLowerInvariant() -replace '[^a-z0-9_-]', '-')
$UserCwd = ($env:USERPROFILE -replace '\\', '/')
if ($ForceConfig -or -not (Test-Path $ConfigDest)) {
    if (Test-Path $ConfigDest) {
        Copy-Item -Path $ConfigDest -Destination "$ConfigDest.bak-$BackupStamp" -Force
    }
    $localText = $firmText -replace 'cwd = "\."', "cwd = `"$UserCwd`""
    $localText = $localText -replace 'hindsight_bank = "staff-local"', "hindsight_bank = `"staff-$DeskSlug`""
    [System.IO.File]::WriteAllText($ConfigDest, $localText, (New-Object System.Text.UTF8Encoding($false)))
    Write-Host "[modesty-install] Initialized per-desk config.toml (private bank: staff-$DeskSlug)"
} else {
    Write-Host "[modesty-install] Keeping existing per-desk config.toml (firm policy locks still enforced by config.firm.toml)"
}

$ScopesDest = Join-Path $DataDir "scopes.toml"
$ScopesSrc = Join-Path $ScriptDir "scopes.staff.toml"
if ($ForceConfig -or -not (Test-Path $ScopesDest)) {
    if (Test-Path $ScopesDest) {
        Copy-Item -Path $ScopesDest -Destination "$ScopesDest.bak-$BackupStamp" -Force
    }
    Copy-Item -Path $ScopesSrc -Destination $ScopesDest -Force
    Write-Host "[modesty-install] Applied firm scopes.toml (no_rsi_export = true)"
}

# 3. Ensure gateway_token exists and is owner-only
$TokenFile = Join-Path $DataDir "gateway_token"
if (-not (Test-Path $TokenFile)) {
    $bytes = New-Object byte[] 32
    [System.Security.Cryptography.RandomNumberGenerator]::Create().GetBytes($bytes)
    $hex = ($bytes | ForEach-Object { $_.ToString("x2") }) -join ""
    [System.IO.File]::WriteAllText($TokenFile, $hex, (New-Object System.Text.UTF8Encoding($false)))
    & icacls $TokenFile /inheritance:r /grant:r "${env:USERNAME}:(F)" /Q | Out-Null
}

# 4. Install firm MCP plugin manifests
$PluginSrcDir = Join-Path $ScriptDir "plugins"
foreach ($name in @("anydoc-mcp.toml", "openaccountants.toml", "zvec-grep.toml")) {
    Copy-Item -Path (Join-Path $PluginSrcDir $name) -Destination (Join-Path $PluginsDir $name) -Force
}
Write-Host "[modesty-install] Installed WINHOST MCP manifests (anydoc-mcp, openaccountants, zvec-grep)"

if (Test-Path "C:\ProgramData\Contoso\Cua\bin\cua-driver.exe") {
    Copy-Item -Path (Join-Path $PluginSrcDir "cua-history.toml") -Destination (Join-Path $PluginsDir "cua-history.toml") -Force
    Write-Host "[modesty-install] Enabled local cua-history MCP (read-only allowlist)"
}

if ($EnableOaCite) {
    $oaCiteSrc = Join-Path $PluginSrcDir "oa-cite.toml.example"
    if (Test-Path $oaCiteSrc) {
        Copy-Item -Path $oaCiteSrc -Destination (Join-Path $PluginsDir "oa-cite.toml") -Force
        Write-Host "[modesty-install] Enabled WINHOST oa-cite MCP (:8096/mcp)"
    } else {
        Write-Warning "[modesty-install] -EnableOaCite requested, but oa-cite.toml.example was not found."
    }
}

if ($EnableSage50) {
    $vendorSageDir = Join-Path $DataDir "vendor\sage50"
    $vendorSageScript = Join-Path $vendorSageDir "sage50_mcp.py"
    if (-not $Sage50Script) {
        $candidates = @(
            $vendorSageScript,
            (Join-Path $DeployRoot "opt-in\sage50\sage50_mcp.py"),
            (Join-Path $env:LOCALAPPDATA "hermes\plugins\hermes-sage50\scripts\sage50_mcp.py"),
            (Join-Path $env:USERPROFILE ".hermes\plugins\hermes-sage50\scripts\sage50_mcp.py")
        )
        foreach ($c in $candidates) {
            if (Test-Path $c) { $Sage50Script = $c; break }
        }
    }
    if ($Sage50Script -and (Test-Path $Sage50Script)) {
        # Copy into Modesty-owned vendor directory so uninstalling Hermes never breaks Sage 50 lookups.
        if (-not [string]::Equals((Resolve-Path $Sage50Script).ProviderPath, $vendorSageScript, [StringComparison]::OrdinalIgnoreCase)) {
            $srcSageRoot = Split-Path -Parent $Sage50Script
            New-Item -ItemType Directory -Force -Path $vendorSageDir | Out-Null
            Copy-Item -Path (Join-Path $srcSageRoot "*.py") -Destination $vendorSageDir -Force -ErrorAction SilentlyContinue
            Copy-Item -Path $Sage50Script -Destination $vendorSageScript -Force
        }
        $tmpl = Get-Content -Path (Join-Path $PluginSrcDir "hermes-sage50.toml.example") -Raw
        $escaped = $vendorSageScript -replace '\\', '\\'
        $rendered = $tmpl.Replace("__SAGE50_SCRIPT__", $escaped)
        [System.IO.File]::WriteAllText((Join-Path $PluginsDir "hermes-sage50.toml"), $rendered, (New-Object System.Text.UTF8Encoding($false)))
        Write-Host "[modesty-install] Enabled read-only hermes-sage50 MCP ($vendorSageScript)"
    } else {
        Write-Warning "[modesty-install] -EnableSage50 requested, but sage50_mcp.py was not found."
    }
}

# 5. Mirror SKILL.md skill folders only when explicitly provided via -SkillsSource
if (-not $SkipSkills -and $SkillsSource -and (Test-Path $SkillsSource)) {
    $copied = 0
    Get-ChildItem -Path $SkillsSource -Directory | ForEach-Object {
        $skillMd = Join-Path $_.FullName "SKILL.md"
        if (Test-Path $skillMd) {
            $dest = Join-Path $SkillsDir $_.Name
            Copy-Item -Path $_.FullName -Destination $dest -Recurse -Force
            $copied++
        }
    }
    Write-Host "[modesty-install] Synced $copied SKILL.md folders from $SkillsSource"
}

# 6. Start / restart Modesty Server and health-check (with automatic rollback)
Stop-ModestyServer
Start-ModestyServer -ExePath $DestBin -Addr $BindAddr

$healthy = $false
for ($i = 0; $i -lt 30; $i++) {
    Start-Sleep -Milliseconds 300
    if (Test-ModestyHealth -Addr $BindAddr) {
        $healthy = $true
        break
    }
}

if (-not $healthy) {
    Write-Warning "[modesty-install] Health check failed on http://$BindAddr/api/health"
    if ($BackupBin -and (Test-Path $BackupBin)) {
        Write-Warning "[modesty-install] Rolling back to $BackupBin"
        Stop-ModestyServer
        Copy-Item -Path $BackupBin -Destination $DestBin -Force
        Start-ModestyServer -ExePath $DestBin -Addr $BindAddr
    }
    throw "Modesty failed post-install health check on $BindAddr."
}

# 6a. Native desktop app (modesty-desktop.exe + desktop/ assets) + shortcuts.
# The server is already healthy, so a desktop problem is reported without failing the install.
$DesktopStatus = "skipped"
if (-not $SkipDesktop) {
    if (-not $DesktopBinaryPath) {
        $binCandidates = @()
        if ($BinaryPath) { $binCandidates += (Join-Path (Split-Path -Parent $BinaryPath) "modesty-desktop.exe") }
        $binCandidates += (Join-Path $ScriptDir "modesty-desktop.exe")
        if ($RepoRoot) { $binCandidates += (Join-Path $RepoRoot "target\release\modesty-desktop.exe") }
        foreach ($cand in $binCandidates) {
            if (Test-Path -LiteralPath $cand -PathType Leaf) { $DesktopBinaryPath = $cand; break }
        }
    }
    if (-not $DesktopAssetsPath) {
        $assetCandidates = @(
            (Join-Path $ScriptDir "desktop")
        )
        if ($BinaryPath) { $assetCandidates += (Join-Path (Split-Path -Parent $BinaryPath) "desktop") }
        if ($RepoRoot) { $assetCandidates += (Join-Path $RepoRoot "desktop") }
        foreach ($cand in $assetCandidates) {
            if (Test-Path -LiteralPath (Join-Path $cand "renderer\index.html") -PathType Leaf) {
                $DesktopAssetsPath = $cand
                break
            }
        }
    }

    if ($DesktopBinaryPath -and (Test-Path -LiteralPath $DesktopBinaryPath -PathType Leaf) -and $DesktopAssetsPath) {
        try {
            $ShortcutDirs = @(Join-Path $env:APPDATA "Microsoft\Windows\Start Menu\Programs")
            if (-not $NoDesktopShortcut) { $ShortcutDirs += [Environment]::GetFolderPath("Desktop") }
            $desk = Install-ModestyDesktop `
                -DesktopExe $DesktopBinaryPath `
                -AssetsSource $DesktopAssetsPath `
                -InstallRoot $DataDir `
                -ShortcutDirs $ShortcutDirs
            $DesktopStatus = "installed (native $($desk.binary_sha256.Substring(0,12)))"
            Write-Host "[modesty-install] Installed native desktop app -> $($desk.binary_exe); assets: $($desk.assets_dir)"
        } catch {
            $DesktopStatus = "failed: $($_.Exception.Message)"
            Write-Warning "[modesty-install] Desktop app install failed: $($_.Exception.Message)"
        }
    } else {
        $DesktopStatus = "skipped: missing modesty-desktop.exe or desktop/ assets"
        Write-Warning "[modesty-install] Native desktop binary or desktop/ assets not found. Build with 'cargo build --release -p modesty-desktop' or pass -DesktopBinaryPath and -DesktopAssetsPath."
    }
}

# 6b. Copy shared helper module + register optional updater and heartbeat scheduled tasks
Copy-Item -Path (Join-Path $ScriptDir "ModestyDesktop.psm1") -Destination (Join-Path $DataDir "ModestyDesktop.psm1") -Force

if ($InstallUpdaterTask -and -not $SkipTask) {
    $UpdaterScript = Join-Path $DataDir "update-modesty.ps1"
    Copy-Item -Path (Join-Path $ScriptDir "update-modesty.ps1") -Destination $UpdaterScript -Force
    $uAction = New-ScheduledTaskAction -Execute "powershell.exe" -Argument "-NoProfile -WindowStyle Hidden -ExecutionPolicy Bypass -File `"$UpdaterScript`" -DeployRoot `"$DeployRoot`" -Channel $Channel -BindAddr `"$BindAddr`""
    $uTrig1 = New-ScheduledTaskTrigger -AtLogOn -User $env:USERNAME
    $uTrig2 = New-ScheduledTaskTrigger -Daily -At "07:30AM"
    $uSettings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -StartWhenAvailable
    Register-ScheduledTask -TaskName "Modesty Updater" -Action $uAction -Trigger @($uTrig1, $uTrig2) -Settings $uSettings -Force | Out-Null
    Write-Host "[modesty-install] Registered 'Modesty Updater' task ($Channel @ $DeployRoot)"
}

if ($HeartbeatUrl -and $HeartbeatToken -and -not $SkipTask) {
    $HbScript = Join-Path $DataDir "send-heartbeat.ps1"
    Copy-Item -Path (Join-Path $ScriptDir "send-heartbeat.ps1") -Destination $HbScript -Force
    $HbTokenFile = Join-Path $DataDir "heartbeat_token"
    [System.IO.File]::WriteAllText($HbTokenFile, $HeartbeatToken.Trim(), (New-Object System.Text.UTF8Encoding($false)))
    & icacls $HbTokenFile /inheritance:r /grant:r "${env:USERNAME}:(F)" /Q | Out-Null
    $hbAction = New-ScheduledTaskAction -Execute "powershell.exe" -Argument "-NoProfile -WindowStyle Hidden -ExecutionPolicy Bypass -File `"$HbScript`" -TargetUrl `"$HeartbeatUrl`" -BindAddr `"$BindAddr`" -Channel $Channel"
    $hbTrig = New-ScheduledTaskTrigger -Once -At (Get-Date).AddMinutes(1) -RepetitionInterval (New-TimeSpan -Minutes 15)
    $hbSettings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -StartWhenAvailable
    Register-ScheduledTask -TaskName "Modesty Heartbeat" -Action $hbAction -Trigger $hbTrig -Settings $hbSettings -Force | Out-Null
    Write-Host "[modesty-install] Registered 'Modesty Heartbeat' task -> $HeartbeatUrl"
}

# Wait briefly for async MCP startup, then report live status
Start-Sleep -Seconds 3
$token = (Get-Content -Path $TokenFile -Raw).Trim()
$authHeaders = if ($token) { @{ Authorization = "Bearer $token" } } else { @{} }
$health = Invoke-RestMethod -Uri "http://$BindAddr/api/health" -Headers $authHeaders -TimeoutSec 5
$plugins = Invoke-RestMethod -Uri "http://$BindAddr/api/plugins" -Headers $authHeaders -TimeoutSec 5
$docReader = Invoke-RestMethod -Uri "http://$BindAddr/api/doc-reader/status" -Headers $authHeaders -TimeoutSec 5

Write-Host "[modesty-install] OK: Modesty healthy on http://$BindAddr (data_dir=$DataDir)"
$missingKey = Get-MissingModelKey -ExePath $DestBin
if ($missingKey) { Write-Warning "[modesty-install] Modesty cannot answer yet: $missingKey is not in this PC's vault. $StoreKeyHint" }
[PSCustomObject]@{
    DataDir          = $DataDir
    Health           = $health.ok
    FirmConfigActive = $health.firm_config_active
    Model            = $health.model
    HindsightBank    = $health.hindsight.bank
    SharedBank       = $health.hindsight.shared_bank
    PluginsLoaded    = @($plugins.manifests | Where-Object { $_.enabled } | ForEach-Object { $_.name })
    ToolCount        = @($plugins.tools).Count
    DocReader        = $docReader.backend
    DesktopApp       = $DesktopStatus
} | ConvertTo-Json -Depth 4
