[CmdletBinding()]
param(
    [string]$IdentityName = "Placeholder.Modesty",
    [string]$Publisher = "CN=Placeholder",
    [string]$Version = "1.0.0.0",
    [string]$ReleaseDir = "",
    [string]$OutDir = "",
    [string]$MakeAppx = "",
    [string]$SignTool = "",
    [string]$CertPath = "",
    [string]$CertPassword = ""
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$StoreDir = $PSScriptRoot
$RepoRoot = Resolve-Path (Join-Path $StoreDir "..\..\..")
$AssetsDir = Join-Path $StoreDir "Assets"

if (-not $ReleaseDir) {
    $ReleaseDir = Join-Path $RepoRoot "target\release"
}
if (-not $OutDir) {
    $OutDir = Join-Path $StoreDir "build"
}

foreach ($required in @(
        (Join-Path $ReleaseDir "modesty.exe"),
        (Join-Path $ReleaseDir "modesty-desktop.exe"),
        (Join-Path $RepoRoot "desktop\renderer\index.html")
    )) {
    if (-not (Test-Path $required)) {
        throw "Missing required input: $required (build -p modesty-cli -p modesty-desktop first)"
    }
}

# Regenerate icons from desktop/icon.png when possible; fall back to checked-in Assets.
if (Get-Command python -ErrorAction SilentlyContinue) {
    & python (Join-Path $StoreDir "make-icons.py") --source (Join-Path $RepoRoot "desktop\icon.png") --out-dir $AssetsDir
    if ($LASTEXITCODE -ne 0) { throw "make-icons.py failed with exit code $LASTEXITCODE" }
} elseif (-not (Test-Path (Join-Path $AssetsDir "Square150x150Logo.png"))) {
    throw "No make-icons.py run and $(Join-Path $AssetsDir 'Square150x150Logo.png') is missing."
}

if (-not $MakeAppx) {
    $MakeAppx = @(Get-ChildItem "C:\Program Files (x86)\Windows Kits\10\bin\*\x64\MakeAppx.exe" -ErrorAction SilentlyContinue |
        Sort-Object FullName -Descending | Select-Object -First 1).FullName
}
if (-not $MakeAppx -or -not (Test-Path $MakeAppx)) {
    throw "MakeAppx.exe not found. Install the Windows Kit (Sdks) or pass -MakeAppx <path>."
}

$StageDir = Join-Path $OutDir "stage"
if (Test-Path $StageDir) { Remove-Item -Recurse -Force $StageDir }
New-Item -ItemType Directory -Force -Path $StageDir, $OutDir | Out-Null

Copy-Item -Force (Join-Path $ReleaseDir "modesty.exe") (Join-Path $StageDir "modesty.exe")
Copy-Item -Force (Join-Path $ReleaseDir "modesty-desktop.exe") (Join-Path $StageDir "modesty-desktop.exe")
Copy-Item -Recurse -Force (Join-Path $RepoRoot "desktop") (Join-Path $StageDir "desktop")
Copy-Item -Recurse -Force $AssetsDir (Join-Path $StageDir "Assets")

# Substitute identity tokens into the manifest.
$ManifestTemplate = Get-Content -Raw -LiteralPath (Join-Path $StoreDir "AppxManifest.xml")
$Manifest = $ManifestTemplate.
    Replace("__IDENTITY_NAME__", $IdentityName).
    Replace("__PUBLISHER__", $Publisher).
    Replace("__VERSION__", $Version)
Set-Content -LiteralPath (Join-Path $StageDir "AppxManifest.xml") -Value $Manifest -Encoding UTF8

$MsixPath = Join-Path $OutDir "Modesty-$Version.msix"
& $MakeAppx pack /d $StageDir /p $MsixPath /o /v
if ($LASTEXITCODE -ne 0) { throw "MakeAppx pack failed with exit code $LASTEXITCODE" }

if ($CertPath) {
    if (-not $SignTool) {
        $SignTool = @(Get-ChildItem "C:\Program Files (x86)\Windows Kits\10\bin\*\x64\signtool.exe" -ErrorAction SilentlyContinue |
            Sort-Object FullName -Descending | Select-Object -First 1).FullName
    }
    if (-not $SignTool -or -not (Test-Path $SignTool)) {
        throw "signtool.exe not found. Pass -SignTool <path> or install the Windows Kit."
    }
    & $SignTool sign /fd SHA256 /tr http://timestamp.digicert.com /tp http://timestamp.digicert.com /f $CertPath /p $CertPassword $MsixPath
    if ($LASTEXITCODE -ne 0) { throw "signtool sign failed with exit code $LASTEXITCODE" }
}

Write-Host "[msix] built $MsixPath"
Write-Host "[msix] staging retained at $StageDir"
