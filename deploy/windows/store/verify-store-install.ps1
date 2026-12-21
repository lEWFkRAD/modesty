<# .SYNOPSIS
    MOD-814 pre-flight verification for a built Modesty .msix.

    Checks the built .msix (when -MsixPath is supplied) or the staged
    directory (otherwise) before a cold Store install: manifest
    placeholders substituted, both executables present, no bundled model
    pack, no invalid WebView2 PackageDependency, and the 4-part version
    is monotonic-shaped (x.y.z.0). Exits 0 on pass, 1 on any failure. Run
    from PowerShell on Windows:

      .\deploy\windows\store\verify-store-install.ps1 -MsixPath .\deploy\windows\store\build\Modesty-1.0.0.0.msix

    Without -MsixPath it verifies the staging directory produced by
    build-msix.ps1 instead.
#>
[CmdletBinding()]
param(
    [string]$MsixPath = "",
    [string]$StageDir = ""
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$failures = @()
function Check([bool]$Ok, [string]$Message) {
    if ($Ok) { Write-Host "[PASS] $Message" } else { $script:failures += $Message; Write-Host "[FAIL] $Message" }
}

$manifest = ""
$hasDesktopExe = $false
$hasCliExe = $false
$bundledModels = @()

if ($MsixPath) {
    if (-not (Test-Path $MsixPath)) {
        throw "MsixPath not found: $MsixPath"
    }
    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $zip = [System.IO.Compression.ZipFile]::OpenRead((Resolve-Path $MsixPath).Path)
    try {
        $manifestEntry = $zip.Entries | Where-Object { $_.FullName -eq "AppxManifest.xml" } | Select-Object -First 1
        Check ($null -ne $manifestEntry) "AppxManifest.xml present in .msix"
        if ($manifestEntry) {
            $reader = New-Object System.IO.StreamReader($manifestEntry.Open(), [System.Text.Encoding]::UTF8)
            try { $manifest = $reader.ReadToEnd() } finally { $reader.Dispose() }
        }
        $entryNames = @($zip.Entries | ForEach-Object { $_.FullName })
        $hasCliExe = $entryNames -contains "modesty.exe"
        $hasDesktopExe = $entryNames -contains "modesty-desktop.exe"
        $bundledModels = @($entryNames | Where-Object {
            $_ -match "\.(basalt|gguf|bin|onnx)$" -or $_ -match "(^|[\\/])models([\\/]|$)"
        })
    } finally {
        $zip.Dispose()
    }
} else {
    if (-not $StageDir) {
        $StoreDir = $PSScriptRoot
        $StageDir = Join-Path $StoreDir "build\stage"
    }
    if (-not (Test-Path $StageDir)) {
        throw "Stage directory not found: $StageDir (run build-msix.ps1 first)"
    }
    $manifestPath = Join-Path $StageDir "AppxManifest.xml"
    Check (Test-Path $manifestPath) "AppxManifest.xml present in stage"
    $manifest = if (Test-Path $manifestPath) { Get-Content -Raw -LiteralPath $manifestPath } else { "" }
    $hasCliExe = Test-Path (Join-Path $StageDir "modesty.exe")
    $hasDesktopExe = Test-Path (Join-Path $StageDir "modesty-desktop.exe")
    $bundledModels = @(Get-ChildItem -Recurse -File -LiteralPath $StageDir |
        Where-Object { $_.Extension -in @(".basalt", ".gguf", ".bin", ".onnx") -or $_.FullName -match "\\models\\" } |
        ForEach-Object { $_.FullName })
}

foreach ($token in @("__IDENTITY_NAME__", "__PUBLISHER__", "__VERSION__")) {
    Check (-not $manifest.Contains($token)) "Manifest placeholder $token substituted"
}
Check ($manifest -match '<Identity[^>]*Version="\d+\.\d+\.\d+\.0"') "Manifest Identity has a 4-part version (x.y.z.0)"
Check (-not ($manifest -match 'Name="Microsoft\.Web\.WebView2"')) "No invalid Microsoft.Web.WebView2 MSIX PackageDependency"
Check ($manifest -match 'Executable="modesty-desktop\.exe"') "Desktop application entry declared"
Check ($manifest -match 'Executable="modesty\.exe"') "CLI application entry declared"

Check $hasCliExe "Packaged executable present: modesty.exe"
Check $hasDesktopExe "Packaged executable present: modesty-desktop.exe"
Check ($bundledModels.Count -eq 0) "No bundled model pack (downloaded on first run)"

if ($failures.Count -gt 0) {
    Write-Host "`n$($failures.Count) check(s) failed:" -ForegroundColor Red
    $failures | ForEach-Object { Write-Host "  - $_" }
    exit 1
}
Write-Host "`nAll MOD-814 pre-flight checks passed."
exit 0
