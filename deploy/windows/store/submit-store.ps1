[CmdletBinding()]
param(
    [Parameter(Mandatory)][string]$IdentityName,
    [Parameter(Mandatory)][string]$Publisher,
    [string]$Version = "1.0.0.0",
    [string]$ReleaseDir = "",
    [string]$OutDir = "",
    [string]$MakeAppx = "",
    [string]$SignTool = "",
    [string]$CertPath = "",
    [string]$CertPassword = ""
)

# MOD-813 preflight: build the .msixupload and write a receipt. This script
# deliberately does NOT claim certification: uploading to Partner Center is a
# human step (no API credentials are stored in this repo). It fails closed on
# placeholder identity/publisher so a local-only build can never be mistaken
# for a Store submission.
Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

if ($IdentityName -match "Placeholder" -or $Publisher -match "Placeholder") {
    throw "Refusing placeholder identity/publisher; resolve MOD-812 first."
}
if ($Version -notmatch "^\d+\.\d+\.\d+\.\d+$") {
    throw "Version must be four-part, got: $Version"
}

$StoreDir = $PSScriptRoot
$args = @{ Store = $true; IdentityName = $IdentityName; Publisher = $Publisher; Version = $Version }
foreach ($opt in @("ReleaseDir", "OutDir", "MakeAppx", "SignTool", "CertPath", "CertPassword")) {
    if ($PSBoundParameters.ContainsKey($opt)) { $args[$opt] = $PSBoundParameters[$opt] }
}
& (Join-Path $StoreDir "build-msix.ps1") @args

$UploadPath = if ($OutDir) { Join-Path $OutDir "Modesty-$Version.msixupload" } else { Join-Path $StoreDir "build\Modesty-$Version.msixupload" }
if (-not (Test-Path $UploadPath)) { throw "Expected upload not found: $UploadPath" }

$receipt = [ordered]@{
    status        = "ready-to-submit"
    identity_name  = $IdentityName
    publisher      = $Publisher
    version        = $Version
    file           = Split-Path $UploadPath -Leaf
    sha256         = (Get-FileHash -Algorithm SHA256 $UploadPath).Hash
    built_at_utc   = (Get-Date).ToUniversalTime().ToString("o")
    next_step      = "Upload to Partner Center and Submit for certification; record submission id here."
    submission     = $null
}
$receiptPath = Join-Path (Split-Path $UploadPath -Parent) "submission-receipt.json"
$receipt | ConvertTo-Json | Set-Content -LiteralPath $receiptPath -Encoding UTF8

Write-Host "[store] ready: $UploadPath"
Write-Host "[store] receipt: $receiptPath"
Write-Host "[store] Upload the .msixupload in Partner Center, add screenshots/description from store-listing.md, then Submit for certification."
