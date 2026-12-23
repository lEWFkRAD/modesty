<#
.SYNOPSIS
    Stage, verify, and install the native Modesty desktop app (modesty-desktop.exe +
    renderer assets) and manage Windows data-directory layout/migration.
.DESCRIPTION
    Shared by publish-release.ps1 (staging on the deploy share),
    install-staff.ps1 (first install), and update-modesty.ps1 (updates).
    Windows PowerShell 5.1 compatible: staff PCs run powershell.exe.

    Layout on a workstation (per user, no admin rights needed):
      %LOCALAPPDATA%\Modesty\                              data dir (matches modesty-core)
      %LOCALAPPDATA%\Modesty\desktop\                      renderer/, widget/, icons
      %LOCALAPPDATA%\Modesty\desktop-bin\<sha12>\          modesty-desktop.exe (versioned)
      %LOCALAPPDATA%\Modesty\desktop-install.json          what is installed
    Each binary hash gets its own folder under desktop-bin\, so an update never
    fails when a running Modesty Desktop window has the previous exe locked.

    Layout on the deploy share:
      releases\<version>\modesty.exe
      releases\<version>\modesty-desktop.exe
      releases\<version>\desktop\                          renderer/, widget/, icons
#>

Set-StrictMode -Version Latest

# Repo desktop\ files that are not part of the installed app.
$script:AppExcludeDirs = @('node_modules', 'tests')
$script:AppExcludeFiles = @('*.sh', '*.icns', 'check.mjs', 'package-lock.json', 'glassen-entry.js')

function Get-ModestyDataDir {
    <#
    .SYNOPSIS
        Resolve the canonical Windows Modesty data directory.
        Mirrors modesty_core::default_modesty_data_dir() and modesty-desktop:
        MODESTY_DATA_DIR override -> %LOCALAPPDATA%\Modesty -> %USERPROFILE%\AppData\Local\Modesty.
    #>
    [CmdletBinding()]
    param()

    if ($env:MODESTY_DATA_DIR -and $env:MODESTY_DATA_DIR.Trim()) {
        $raw = $env:MODESTY_DATA_DIR.Trim()
        if ($raw -eq '~') { return $env:USERPROFILE }
        if ($raw.StartsWith('~/') -or $raw.StartsWith('~\')) {
            return Join-Path $env:USERPROFILE ($raw.Substring(2) -replace '/', '\')
        }
        return $raw
    }
    if ($env:LOCALAPPDATA -and $env:LOCALAPPDATA.Trim()) {
        return Join-Path $env:LOCALAPPDATA.Trim() 'Modesty'
    }
    return Join-Path $env:USERPROFILE 'AppData\Local\Modesty'
}

function Repair-ModestyDeskConfig {
    <#
    .SYNOPSIS
        Upgrade stale legacy defaults in a per-desk config.toml (hardcoded
        data_dir = "~/.modesty" and retired model = "qwen4-35b-a3b") with a
        timestamped backup before editing.
    #>
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][string]$ConfigPath,
        [string]$TargetModel = 'glimmer-1.5-abliterated'
    )

    if (-not (Test-Path -LiteralPath $ConfigPath)) { return $false }

    $original = Get-Content -LiteralPath $ConfigPath -Raw
    $updated = $original

    # Remove legacy hardcoded data_dir = "~/.modesty" so modesty-core resolves
    # %LOCALAPPDATA%\Modesty cleanly on Windows.
    $updated = [regex]::Replace($updated, '(?m)^\s*data_dir\s*=\s*"~/\.modesty"\s*\r?\n?', '')
    # Upgrade retired staff model default if still pinned in per-desk config.toml.
    $updated = [regex]::Replace($updated, '(?m)^(\s*model\s*=\s*)"qwen4-35b-a3b"(\s*)$', "`$1`"$TargetModel`"`$2")

    if ($updated -ne $original) {
        $stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
        Copy-Item -LiteralPath $ConfigPath -Destination "$ConfigPath.bak-migrate-$stamp" -Force
        [System.IO.File]::WriteAllText($ConfigPath, $updated, (New-Object System.Text.UTF8Encoding($false)))
        return $true
    }
    return $false
}

function Migrate-ModestyLegacyDataDir {
    <#
    .SYNOPSIS
        Non-destructively copy user-owned state from legacy %USERPROFILE%\.modesty
        into %LOCALAPPDATA%\Modesty when upgrading existing Windows desks.
        Never overwrites files that already exist in TargetDataDir and never
        deletes LegacyDir.
    #>
    [CmdletBinding()]
    param(
        [string]$TargetDataDir = (Get-ModestyDataDir),
        [string]$LegacyDir = (Join-Path $env:USERPROFILE '.modesty')
    )

    if (-not (Test-Path -LiteralPath $LegacyDir)) {
        return [PSCustomObject]@{ migrated = $false; copied_files = 0; config_repaired = $false }
    }
    $resolvedLegacy = (Resolve-Path -LiteralPath $LegacyDir).ProviderPath.TrimEnd('\')
    New-Item -ItemType Directory -Force -Path $TargetDataDir | Out-Null
    $resolvedTarget = (Resolve-Path -LiteralPath $TargetDataDir).ProviderPath.TrimEnd('\')
    if ([string]::Equals($resolvedLegacy, $resolvedTarget, [StringComparison]::OrdinalIgnoreCase)) {
        $repaired = Repair-ModestyDeskConfig -ConfigPath (Join-Path $resolvedTarget 'config.toml')
        return [PSCustomObject]@{ migrated = $false; copied_files = 0; config_repaired = $repaired }
    }

    $copied = 0
    $userFiles = @(
        'config.toml',
        'vault.enc',
        'master.key',
        'gateway_token',
        'heartbeat_token',
        'sessions.db', 'sessions.db-wal', 'sessions.db-shm',
        'audit.db', 'audit.db-wal', 'audit.db-shm',
        'jobs.db', 'jobs.db-wal', 'jobs.db-shm',
        'peers.db', 'peers.db-wal', 'peers.db-shm',
        'rsi.db', 'rsi.db-wal', 'rsi.db-shm',
        'MEMORY.md', 'SOUL.md', 'USER.md', 'ORDERS.md',
        'standing-orders.toml',
        'desktop-prefs.json', 'widget-prefs.json',
        'release-state.json'
    )
    foreach ($rel in $userFiles) {
        $src = Join-Path $resolvedLegacy $rel
        $dst = Join-Path $resolvedTarget $rel
        if ((Test-Path -LiteralPath $src -PathType Leaf) -and -not (Test-Path -LiteralPath $dst)) {
            Copy-Item -LiteralPath $src -Destination $dst -Force
            $copied++
        }
    }

    # Merge missing user-owned subdirectories (opt-in plugins, skills, attachments, backups).
    foreach ($dirName in @('plugins', 'skills', 'attachments', 'backups')) {
        $srcDir = Join-Path $resolvedLegacy $dirName
        if (-not (Test-Path -LiteralPath $srcDir -PathType Container)) { continue }
        $dstDir = Join-Path $resolvedTarget $dirName
        New-Item -ItemType Directory -Force -Path $dstDir | Out-Null
        Get-ChildItem -LiteralPath $srcDir -Recurse -File -Force | ForEach-Object {
            $relPath = $_.FullName.Substring($srcDir.Length + 1)
            $dstFile = Join-Path $dstDir $relPath
            if (-not (Test-Path -LiteralPath $dstFile)) {
                $parent = Split-Path -Parent $dstFile
                if ($parent -and -not (Test-Path -LiteralPath $parent)) {
                    New-Item -ItemType Directory -Force -Path $parent | Out-Null
                }
                Copy-Item -LiteralPath $_.FullName -Destination $dstFile -Force
                $copied++
            }
        }
    }

    $repaired = Repair-ModestyDeskConfig -ConfigPath (Join-Path $resolvedTarget 'config.toml')
    return [PSCustomObject]@{
        migrated        = ($copied -gt 0)
        copied_files    = $copied
        config_repaired = $repaired
        legacy_dir      = $resolvedLegacy
        target_dir      = $resolvedTarget
    }
}

function Get-ModestyTreeHash {
    <#
    .SYNOPSIS
        SHA-256 over a directory tree: every file's relative path (forward
        slashes, ordinal order) and SHA-256, one "path<TAB>hash" line each.
    #>
    [CmdletBinding()]
    param([Parameter(Mandatory)][string]$Path)

    $root = (Resolve-Path -LiteralPath $Path).ProviderPath.TrimEnd('\')
    $files = Get-ChildItem -LiteralPath $root -Recurse -File -Force
    $entries = foreach ($f in $files) {
        $rel = $f.FullName.Substring($root.Length + 1).Replace('\', '/')
        $hash = (Get-FileHash -LiteralPath $f.FullName -Algorithm SHA256).Hash.ToLowerInvariant()
        "$rel`t$hash"
    }
    $sorted = [string[]]@($entries)
    [Array]::Sort($sorted, [StringComparer]::Ordinal)
    $text = ($sorted -join "`n") + "`n"
    $sha = [System.Security.Cryptography.SHA256]::Create()
    try {
        $bytes = $sha.ComputeHash([System.Text.Encoding]::UTF8.GetBytes($text))
    } finally {
        $sha.Dispose()
    }
    return (($bytes | ForEach-Object { $_.ToString('x2') }) -join '')
}

function Invoke-ModestyRobocopy {
    param(
        [Parameter(Mandatory)][string]$Source,
        [Parameter(Mandatory)][string]$Destination,
        [string[]]$ExtraArgs = @()
    )
    $rcArgs = @($Source, $Destination) + $ExtraArgs + @('/NFL', '/NDL', '/NJH', '/NJS', '/NP', '/R:2', '/W:1')
    & robocopy.exe @rcArgs | Out-Null
    # robocopy: 0-7 = success (with or without changes), 8+ = failure.
    if ($LASTEXITCODE -ge 8) {
        throw "robocopy $Source -> $Destination failed (exit $LASTEXITCODE)"
    }
    $global:LASTEXITCODE = 0
}

function Copy-ModestyDesktopAssets {
    <# Mirror desktop renderer/widget/icon assets, skipping dev-only files. #>
    param(
        [Parameter(Mandatory)][string]$Source,
        [Parameter(Mandatory)][string]$Destination
    )
    $extra = @('/MIR', '/XD') + $script:AppExcludeDirs + @('/XF') + $script:AppExcludeFiles
    Invoke-ModestyRobocopy -Source $Source -Destination $Destination -ExtraArgs $extra
}

function Publish-ModestyDesktop {
    <#
    .SYNOPSIS
        Stage modesty-desktop.exe and desktop/ frontend assets into a release folder.
        Returns the manifest "desktop" object with SHA-256 verification hashes.
    #>
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][string]$DesktopExe,
        [Parameter(Mandatory)][string]$DesktopSource,
        [Parameter(Mandatory)][string]$ReleaseDir
    )

    if (-not (Test-Path -LiteralPath $DesktopExe -PathType Leaf)) {
        throw "Native desktop binary not found at $DesktopExe (build with: cargo build --release -p modesty-desktop)."
    }
    if (-not (Test-Path -LiteralPath (Join-Path $DesktopSource 'renderer\index.html') -PathType Leaf)) {
        throw "Desktop frontend assets not found under $DesktopSource (expected renderer\index.html)."
    }

    $destExe = Join-Path $ReleaseDir 'modesty-desktop.exe'
    Copy-Item -LiteralPath $DesktopExe -Destination $destExe -Force
    $binHash = (Get-FileHash -LiteralPath $destExe -Algorithm SHA256).Hash.ToLowerInvariant()
    $binBytes = (Get-Item -LiteralPath $destExe).Length

    $relAssets = Join-Path $ReleaseDir 'desktop'
    Copy-ModestyDesktopAssets -Source $DesktopSource -Destination $relAssets
    $assetsHash = Get-ModestyTreeHash -Path $relAssets

    return [PSCustomObject]@{
        kind               = 'native'
        binary_sha256      = $binHash
        binary_bytes       = $binBytes
        assets_tree_sha256 = $assetsHash
    }
}

function New-ModestyShortcuts {
    <#
    .SYNOPSIS
        Write Start-menu and/or Desktop .lnk shortcuts pointing at modesty-desktop.exe
        using native Windows Script Host (no Electron/Node dependency).
    #>
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][string]$DesktopExe,
        [Parameter(Mandatory)][string]$WorkingDir,
        [Parameter(Mandatory)][string[]]$Links,
        [string]$IconPath = ''
    )

    $shell = New-Object -ComObject WScript.Shell
    $results = @()
    try {
        foreach ($lnk in $Links) {
            $parent = Split-Path -Parent $lnk
            if ($parent -and -not (Test-Path -LiteralPath $parent)) {
                New-Item -ItemType Directory -Force -Path $parent | Out-Null
            }
            $sc = $shell.CreateShortcut($lnk)
            $sc.TargetPath = $DesktopExe
            $sc.WorkingDirectory = $WorkingDir
            $sc.Description = 'Modesty'
            if ($IconPath -and (Test-Path -LiteralPath $IconPath -PathType Leaf)) {
                $sc.IconLocation = $IconPath
            } else {
                $sc.IconLocation = "$DesktopExe,0"
            }
            $sc.Save()
            $results += [PSCustomObject]@{ lnk = $lnk; ok = (Test-Path -LiteralPath $lnk) }
        }
    } finally {
        if ($shell) {
            [void][System.Runtime.InteropServices.Marshal]::ReleaseComObject($shell)
        }
    }
    return $results
}

function Install-ModestyDesktop {
    <#
    .SYNOPSIS
        Install or update native modesty-desktop.exe, its renderer assets, and
        Start-menu/Desktop shortcuts for the current user.
    .PARAMETER ExpectedBinaryHash
        SHA-256 the modesty-desktop.exe source must match (from manifest.json).
        Omit when installing from a local checkout.
    .PARAMETER ExpectedAssetsHash
        Tree SHA-256 the desktop/ assets source must match. Omit for a local checkout.
    #>
    [CmdletBinding()]
    param(
        [Parameter(Mandatory)][string]$DesktopExe,
        [Parameter(Mandatory)][string]$AssetsSource,
        [string]$ExpectedBinaryHash = '',
        [string]$ExpectedAssetsHash = '',
        [string]$InstallRoot = (Get-ModestyDataDir),
        [string[]]$ShortcutDirs = @(
            (Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs'),
            [Environment]::GetFolderPath('Desktop')
        )
    )

    if (-not (Test-Path -LiteralPath $DesktopExe -PathType Leaf)) {
        throw "Native desktop binary not found: $DesktopExe"
    }
    if (-not (Test-Path -LiteralPath (Join-Path $AssetsSource 'renderer\index.html') -PathType Leaf)) {
        throw "Desktop frontend assets not found: $AssetsSource (expected renderer\index.html)"
    }

    # Verify hashes fail-closed before touching the workstation.
    $actualBinHash = (Get-FileHash -LiteralPath $DesktopExe -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($ExpectedBinaryHash -and $actualBinHash -ne $ExpectedBinaryHash.ToLowerInvariant()) {
        throw "Desktop binary SHA-256 mismatch for $DesktopExe. Expected=$ExpectedBinaryHash Actual=$actualBinHash"
    }
    if ($ExpectedAssetsHash) {
        $actualAssetsHash = Get-ModestyTreeHash -Path $AssetsSource
        if ($actualAssetsHash -ne $ExpectedAssetsHash.ToLowerInvariant()) {
            throw "Desktop assets hash mismatch for $AssetsSource. Expected=$ExpectedAssetsHash Actual=$actualAssetsHash"
        }
    }

    New-Item -ItemType Directory -Force -Path $InstallRoot | Out-Null
    $assetsDir = Join-Path $InstallRoot 'desktop'
    $binRoot = Join-Path $InstallRoot 'desktop-bin'
    $slotName = $actualBinHash.Substring(0, 12)
    $slotDir = Join-Path $binRoot $slotName
    $installedExe = Join-Path $slotDir 'modesty-desktop.exe'

    # Stage the binary into a hash-versioned folder so an open window never
    # blocks an unattended update.
    $binOk = $false
    if (Test-Path -LiteralPath $installedExe -PathType Leaf) {
        $existingHash = (Get-FileHash -LiteralPath $installedExe -Algorithm SHA256).Hash.ToLowerInvariant()
        $binOk = ($existingHash -eq $actualBinHash)
    }
    if (-not $binOk) {
        New-Item -ItemType Directory -Force -Path $binRoot | Out-Null
        $tmpDir = "$slotDir.staging"
        if (Test-Path -LiteralPath $tmpDir) { Remove-Item -LiteralPath $tmpDir -Recurse -Force }
        New-Item -ItemType Directory -Force -Path $tmpDir | Out-Null
        Copy-Item -LiteralPath $DesktopExe -Destination (Join-Path $tmpDir 'modesty-desktop.exe') -Force
        if (Test-Path -LiteralPath $slotDir) { Remove-Item -LiteralPath $slotDir -Recurse -Force }
        Rename-Item -LiteralPath $tmpDir -NewName $slotName
    }

    # Mirror frontend renderer/widget/icon assets into %LOCALAPPDATA%\Modesty\desktop\,
    # which modesty-desktop resolves automatically via resolve_desktop_dir().
    Copy-ModestyDesktopAssets -Source $AssetsSource -Destination $assetsDir

    $iconPath = Join-Path $assetsDir 'icon.ico'
    $links = @($ShortcutDirs | Where-Object { $_ } | ForEach-Object { Join-Path $_ 'Modesty.lnk' })
    if ($links.Count -gt 0) {
        [void](New-ModestyShortcuts -DesktopExe $installedExe -WorkingDir $InstallRoot -Links $links -IconPath $iconPath)
    }

    # Prune older unused binary slots (a slot held open by a running window is
    # skipped and cleaned up on a later update).
    Get-ChildItem -LiteralPath $binRoot -Directory -ErrorAction SilentlyContinue |
        Where-Object { $_.FullName -ne $slotDir } |
        ForEach-Object { Remove-Item -LiteralPath $_.FullName -Recurse -Force -ErrorAction SilentlyContinue }

    # Clean up legacy Electron runtime folders if left behind from pre-native installs.
    foreach ($legacyPat in @('electron-*', 'app')) {
        Get-ChildItem -LiteralPath $assetsDir -Directory -Filter $legacyPat -ErrorAction SilentlyContinue |
            ForEach-Object { Remove-Item -LiteralPath $_.FullName -Recurse -Force -ErrorAction SilentlyContinue }
    }
    $legacyInstallJson = Join-Path $assetsDir 'install.json'
    if (Test-Path -LiteralPath $legacyInstallJson) {
        Remove-Item -LiteralPath $legacyInstallJson -Force -ErrorAction SilentlyContinue
    }

    $state = [PSCustomObject]@{
        kind          = 'native'
        binary_sha256 = $actualBinHash
        binary_exe    = $installedExe
        assets_dir    = $assetsDir
        shortcuts     = $links
        installed_at  = (Get-Date).ToUniversalTime().ToString('o')
    }
    [IO.File]::WriteAllText(
        (Join-Path $InstallRoot 'desktop-install.json'),
        ($state | ConvertTo-Json -Depth 4),
        (New-Object System.Text.UTF8Encoding($false))
    )
    return $state
}

Export-ModuleMember -Function `
    Get-ModestyDataDir, `
    Repair-ModestyDeskConfig, `
    Migrate-ModestyLegacyDataDir, `
    Get-ModestyTreeHash, `
    Publish-ModestyDesktop, `
    New-ModestyShortcuts, `
    Install-ModestyDesktop
