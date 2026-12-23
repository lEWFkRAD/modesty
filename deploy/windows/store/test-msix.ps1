[CmdletBinding()]
param(
    # Path to the .msix produced by build-msix.ps1.
    [string]$MsixPath = "",
    # When set, clear per-user Modesty state first so the run behaves like a
    # fresh profile (no pre-existing package, prefs, or downloaded model pack).
    [switch]$FreshProfile,
    # Package identity prefix to match when verifying install/uninstall.
    # Defaults to matching Placeholder.Modesty, OnyxIntelligenceSystems.Modesty,
    # and OnyxIntelligenceSystemsLLC.Modesty.
    [string]$PackageNamePrefix = "",
    # Seconds to wait for the desktop app process after launch.
    [int]$LaunchTimeoutSecs = 30
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$PackagePattern = if ($PackageNamePrefix) {
    "^" + [regex]::Escape($PackageNamePrefix)
} else {
    "^(?:Placeholder|OnyxIntelligenceSystems(?:LLC)?)\.Modesty"
}

if (-not $MsixPath) {
    $candidate = Get-ChildItem -Path (Join-Path $PSScriptRoot "build") -Filter "*.msix" -ErrorAction SilentlyContinue |
        Sort-Object LastWriteTime -Descending | Select-Object -First 1
    if (-not $candidate) { throw "Pass -MsixPath <path> or build first with build-msix.ps1." }
    $MsixPath = $candidate.FullName
}
if (-not (Test-Path $MsixPath)) { throw "MSIX not found: $MsixPath" }

function Assert-PackagePresent([string]$Label) {
    $pkg = Get-AppxPackage | Where-Object { $_.PackageFullName -match $PackagePattern } |
        Select-Object -First 1
    if (-not $pkg) { throw "$Label : package not installed (pattern: $PackagePattern)" }
    return $pkg
}

function Assert-PackageAbsent([string]$Label) {
    $pkg = Get-AppxPackage | Where-Object { $_.PackageFullName -match $PackagePattern }
    if ($pkg) { throw "$Label : package still installed: $($pkg.PackageFullName)" }
}

function Test-InstalledPayload($Pkg, [string]$Label) {
    $installDir = $Pkg.InstallLocation
    foreach ($exe in @("modesty.exe", "modesty-desktop.exe")) {
        if (-not (Test-Path (Join-Path $installDir $exe))) {
            throw "$Label : $exe missing from InstallLocation $installDir"
        }
    }
    if (-not (Test-Path (Join-Path $installDir "desktop\renderer\index.html"))) {
        throw "$Label : desktop\renderer\index.html missing from InstallLocation"
    }
    # Model pack is downloaded on first run; it must never ship inside the .msix.
    $bundled = @(Get-ChildItem -Recurse -File -LiteralPath $installDir |
        Where-Object { $_.Extension -in @(".basalt", ".gguf", ".bin", ".onnx") -or
                       $_.FullName -match "\\models\\" })
    if ($bundled.Count -gt 0) {
        throw "$Label : model file(s) bundled in package: $($bundled.FullName -join ', ')"
    }
    # CLI smoke check against the installed copy.
    $version = & (Join-Path $installDir "modesty.exe") --version 2>&1
    if ($LASTEXITCODE -ne 0) { throw "$Label : installed modesty.exe --version failed: $version" }
    Write-Host "[test-msix] $Label payload OK ($version)"
}

function Install-AndVerify([string]$Label) {
    Add-AppxPackage -Path $MsixPath
    $pkg = Assert-PackagePresent $Label
    Test-InstalledPayload $pkg $Label
    # Launch via the package AUMID and confirm the desktop process actually appears.
    $existingPids = @(Get-Process -Name "modesty-desktop" -ErrorAction SilentlyContinue | ForEach-Object { $_.Id })
    $aumid = "$($pkg.PackageFamilyName)!Modesty"
    Start-Process "shell:AppsFolder\$aumid"
    $deadline = (Get-Date).AddSeconds($LaunchTimeoutSecs)
    $launched = $null
    while ((Get-Date) -lt $deadline) {
        $launched = Get-Process -Name "modesty-desktop" -ErrorAction SilentlyContinue |
            Where-Object { $_.Id -notin $existingPids } |
            Select-Object -First 1
        if ($launched) { break }
        Start-Sleep -Milliseconds 500
    }
    if (-not $launched) {
        throw "$Label : modesty-desktop process did not appear within ${LaunchTimeoutSecs}s after launching $aumid"
    }
    Write-Host "[test-msix] $Label launched via $aumid (pid $($launched.Id))"
    Stop-Process -Id $launched.Id -Force -ErrorAction SilentlyContinue
    return $pkg
}

if ($FreshProfile) {
    Write-Host "[test-msix] FreshProfile: clearing per-user Modesty state"
    Remove-Item -Recurse -Force -ErrorAction SilentlyContinue (Join-Path $env:USERPROFILE ".modesty")
    Get-AppxPackage | Where-Object { $_.PackageFullName -match "Modesty" } |
        ForEach-Object { Remove-AppxPackage -Package $_.PackageFullName }
}

Write-Host "[test-msix] install #1: $MsixPath"
$pkg1 = Install-AndVerify "install #1"

Write-Host "[test-msix] uninstall"
Remove-AppxPackage -Package $pkg1.PackageFullName
Assert-PackageAbsent "uninstall"

Write-Host "[test-msix] reinstall"
$pkg2 = Install-AndVerify "reinstall"

Write-Host "[test-msix] PASS: install -> uninstall -> reinstall on $(if ($FreshProfile) { 'fresh profile' } else { 'current profile' })"
