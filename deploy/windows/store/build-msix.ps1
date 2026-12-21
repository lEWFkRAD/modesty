[CmdletBinding()]
param(
    [string]$IdentityName = "OnyxIntelligenceSystemsLLC.Modesty",
    [string]$Publisher = "CN=PLACEHOLDER-Onyx-Intelligence-Systems-LLC",
    [string]$Version = "1.0.0.0",
    [string]$ReleaseDir = "",
    [string]$OutDir = "",
    [string]$MakeAppx = "",
    [string]$SignTool = "",
    [string]$CertPath = "",
    [string]$CertPassword = "",
    [switch]$SkipTimestamp,
    [switch]$RegenerateIcons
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

# Use checked-in Store Assets unless -RegenerateIcons is requested or Assets are missing.
if ($RegenerateIcons -or -not (Test-Path (Join-Path $AssetsDir "Square150x150Logo.png"))) {
    if (Get-Command python -ErrorAction SilentlyContinue) {
        & python (Join-Path $StoreDir "make-icons.py") --source (Join-Path $RepoRoot "desktop\icon.png") --out-dir $AssetsDir
        if ($LASTEXITCODE -ne 0) { throw "make-icons.py failed with exit code $LASTEXITCODE" }
    } elseif (-not (Test-Path (Join-Path $AssetsDir "Square150x150Logo.png"))) {
        throw "No make-icons.py run and $(Join-Path $AssetsDir 'Square150x150Logo.png') is missing."
    }
}

if (-not $MakeAppx) {
    $MakeAppx = Get-ChildItem "C:\Program Files (x86)\Windows Kits\10\bin\*\x64\MakeAppx.exe" -ErrorAction SilentlyContinue |
        Sort-Object FullName -Descending | Select-Object -First 1 -ExpandProperty FullName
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

$DataSrc = Join-Path $RepoRoot "data"
if (Test-Path $DataSrc) {
    $StageData = Join-Path $StageDir "data"
    New-Item -ItemType Directory -Force -Path $StageData | Out-Null
    foreach ($dataFile in @("model-recommendations.v1.json", "model-recommendations.schema.v1.json")) {
        $srcFile = Join-Path $DataSrc $dataFile
        if (Test-Path $srcFile) {
            Copy-Item -Force $srcFile (Join-Path $StageData $dataFile)
        }
    }
}

# The model pack is downloaded on first run, never bundled in the .msix:
# fail the build if a model file leaked into the staged payload (MOD-806 / MOD-871).
$bundledModels = @(Get-ChildItem -Recurse -File -LiteralPath $StageDir |
    Where-Object { $_.Extension -in @(".basalt", ".gguf", ".bin", ".onnx") -or
                   $_.FullName -match "\\models\\" })
if ($bundledModels.Count -gt 0) {
    throw "Model pack must not be bundled in the .msix (downloaded on first run); found: $($bundledModels.FullName -join ', ')"
}
foreach ($exe in @("modesty.exe", "modesty-desktop.exe")) {
    if (-not (Test-Path (Join-Path $StageDir $exe))) {
        throw "Staged package is missing $exe"
    }
}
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
        $SignTool = Get-ChildItem "C:\Program Files (x86)\Windows Kits\10\bin\*\x64\signtool.exe" -ErrorAction SilentlyContinue |
            Sort-Object FullName -Descending | Select-Object -First 1 -ExpandProperty FullName
    }
    if (-not $SignTool -or -not (Test-Path $SignTool)) {
        throw "signtool.exe not found. Pass -SignTool <path> or install the Windows Kit."
    }
    $SignArgs = @("sign", "/fd", "SHA256", "/f", $CertPath)
    if ($CertPassword) {
        $SignArgs += @("/p", $CertPassword)
    }
    if (-not $SkipTimestamp) {
        $SignArgs += @("/tr", "http://timestamp.digicert.com", "/td", "SHA256")
    }
    $SignArgs += $MsixPath
    & $SignTool @SignArgs
    if ($LASTEXITCODE -ne 0) { throw "signtool sign failed with exit code $LASTEXITCODE" }
}

$MsixUploadPath = Join-Path $OutDir "Modesty-$Version.msixupload"
$MsixUploadZip = "$MsixUploadPath.zip"
if (Test-Path $MsixUploadPath) { Remove-Item -Force $MsixUploadPath }
if (Test-Path $MsixUploadZip) { Remove-Item -Force $MsixUploadZip }
Compress-Archive -Path $MsixPath -DestinationPath $MsixUploadZip -Force
Move-Item -Force $MsixUploadZip $MsixUploadPath

Write-Host "[msix] built $MsixPath"
Write-Host "[msix] built $MsixUploadPath"
Write-Host "[msix] staging retained at $StageDir"
