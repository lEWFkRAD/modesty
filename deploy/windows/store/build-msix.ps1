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
    [switch]$RegenerateIcons,
    # Build a .msixupload (zip containing the .msix) for Microsoft Store
    # certification instead of only a local .msix. Requires a real
    # Partner Center identity/publisher (see MOD-812); placeholders fail.
    [switch]$Store,
    # Optional path to Microsoft.WebView2.FixedVersionRuntime / Evergreen
    # bootstrapper (MicrosoftEdgeWebView2Setup.exe). When supplied it is
    # staged as WebView2Bootstrapper.exe next to the app so cold installs
    # without the Evergreen runtime can install it on first launch.
    [string]$WebView2Bootstrapper = ""
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

if ($Store) {
    if ($IdentityName -match "Placeholder" -or $Publisher -match "Placeholder") {
        throw "-Store requires a real Partner Center identity/publisher (MOD-812); refusing placeholder values."
    }
    if ($Version -notmatch "^(\d+)\.(\d+)\.(\d+)\.(\d+)$") {
        throw "-Store requires a four-part version, got: $Version"
    }
    foreach ($part in @($Matches[1], $Matches[2], $Matches[3], $Matches[4])) {
        if ([int]$part -gt 65535) {
            throw "-Store version component '$part' in '$Version' exceeds MSIX limit (65535)."
        }
    }
    if (-not $CertPath) {
        Write-Warning "[msix] -Store invoked without -CertPath; producing an unsigned .msixupload (Partner Center will sign on certification)."
    }
}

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

# Build inputs validated above.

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
# A GNU-toolchain build needs this file next to modesty-desktop.exe; an MSVC build has it linked in.
$LoaderDll = Join-Path $ReleaseDir "WebView2Loader.dll"
if (Test-Path $LoaderDll) {
    Copy-Item -Force $LoaderDll (Join-Path $StageDir "WebView2Loader.dll")
}
$StageDesktop = Join-Path $StageDir "desktop"
New-Item -ItemType Directory -Force -Path $StageDesktop | Out-Null
Copy-Item -Recurse -Force (Join-Path $RepoRoot "desktop\renderer") (Join-Path $StageDesktop "renderer")
$WidgetSrc = Join-Path $RepoRoot "desktop\widget"
if (Test-Path $WidgetSrc) {
    Copy-Item -Recurse -Force $WidgetSrc (Join-Path $StageDesktop "widget")
}
foreach ($icon in @("icon.png", "icon-light.png")) {
    $iconSrc = Join-Path (Join-Path $RepoRoot "desktop") $icon
    if (Test-Path $iconSrc) {
        Copy-Item -Force $iconSrc (Join-Path $StageDesktop $icon)
    }
}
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

# Stage the WebView2 Evergreen bootstrapper fallback, if supplied.
if ($WebView2Bootstrapper) {
    if (-not (Test-Path $WebView2Bootstrapper)) {
        throw "WebView2 bootstrapper not found: $WebView2Bootstrapper"
    }
    Copy-Item -Force $WebView2Bootstrapper (Join-Path $StageDir "WebView2Bootstrapper.exe")
} else {
    Write-Warning "No -WebView2Bootstrapper supplied: package relies on the preinstalled Evergreen runtime."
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

$MsixSha = (Get-FileHash -LiteralPath $MsixPath -Algorithm SHA256).Hash.ToLowerInvariant()
Set-Content -LiteralPath "$MsixPath.sha256" -Value "$MsixSha  $(Split-Path $MsixPath -Leaf)" -Encoding ASCII

if ($Store) {
    # A .msixupload is a zip whose root contains the package(s) to submit.
    # PowerShell 5.1 Compress-Archive requires a .zip destination extension.
    $MsixUploadPath = Join-Path $OutDir "Modesty-$Version.msixupload"
    $MsixUploadZip = "$MsixUploadPath.zip"
    if (Test-Path $MsixUploadPath) { Remove-Item -Force $MsixUploadPath }
    if (Test-Path $MsixUploadZip) { Remove-Item -Force $MsixUploadZip }
    Compress-Archive -LiteralPath $MsixPath -DestinationPath $MsixUploadZip -Force
    Move-Item -Force $MsixUploadZip $MsixUploadPath
    $UploadSha = (Get-FileHash -LiteralPath $MsixUploadPath -Algorithm SHA256).Hash.ToLowerInvariant()
    Set-Content -LiteralPath "$MsixUploadPath.sha256" -Value "$UploadSha  $(Split-Path $MsixUploadPath -Leaf)" -Encoding ASCII
    Write-Host "[msix] built $MsixPath (sha256: $MsixSha)"
    Write-Host "[msix] built Store upload $MsixUploadPath (contains $(Split-Path $MsixPath -Leaf))"
} else {
    Write-Host "[msix] built $MsixPath (sha256: $MsixSha)"
}
Write-Host "[msix] staging retained at $StageDir"
