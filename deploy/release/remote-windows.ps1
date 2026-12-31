# The Windows half of deploy/release/build-installers.sh. That script copies this file and a git
# bundle of the source to %USERPROFILE%\modesty-installer-build and runs it there.
#
# It builds the portable .zip and the .msix. When this PC has a signing.json (see
# deploy/windows/signing.ps1), both programs and the .msix get Onyx's real signature. Without it the
# programs stay unsigned and the .msix is signed with a self-signed certificate that is made for this
# run and deleted afterwards. It does not install the package: the build machine may have Modesty
# installed, and an install test would replace that copy.
param(
    [Parameter(Mandatory = $true)][string]$Commit,
    [Parameter(Mandatory = $true)][string]$Version,
    [Parameter(Mandatory = $true)][string]$MsixVersion,
    [string]$Publisher = "CN=PLACEHOLDER-Onyx-Intelligence-Systems-LLC",
    [string]$IdentityName = "OnyxIntelligenceSystemsLLC.Modesty"
)

$ErrorActionPreference = "Stop"
$Work = $PSScriptRoot
$Src = Join-Path $Work "src"
$Out = Join-Path $Work "out"
$Rel = Join-Path $Work "target\release"

# git and cargo write progress to stderr, which PowerShell would otherwise treat as a failure.
function Invoke-Native {
    param([string]$What, [scriptblock]$Command)
    $ErrorActionPreference = "Continue"
    & $Command 2>&1 | ForEach-Object { "$_" } | Write-Host
    if ($LASTEXITCODE -ne 0) { throw "$What failed (exit $LASTEXITCODE)" }
}

# Both programs must start from a package folder with nothing but Windows itself on the search path,
# as on a PC that has no build tools. A missing DLL ends the program before it prints anything.
function Test-StartsAlone {
    param([string]$Folder)
    $oldPath = $env:PATH
    $env:PATH = "$env:SystemRoot\System32;$env:SystemRoot"
    try {
        foreach ($exe in @("modesty.exe", "modesty-desktop.exe")) {
            $p = Start-Process -FilePath (Join-Path $Folder $exe) -ArgumentList "--version" -WorkingDirectory $Folder `
                -Wait -PassThru -WindowStyle Hidden
            if ($p.ExitCode -ne 0) {
                throw ("{0} does not start from {1} on its own (exit 0x{2:X8}); a DLL is probably missing" -f $exe, $Folder, $p.ExitCode)
            }
        }
    }
    finally { $env:PATH = $oldPath }
    Write-Host "STARTS_ALONE $Folder"
}

$thumb = $null
$certDir = Join-Path $Work "test-cert"
try {
    if (-not (Test-Path (Join-Path $Src ".git"))) { Invoke-Native "git init" { git init -q $Src } }
    Invoke-Native "git fetch" { git -C $Src fetch -q --force (Join-Path $Work "source.bundle") "installer-build:refs/heads/installer-build" }
    # -f: put back any tracked file that went missing or changed in this folder since the last build.
    Invoke-Native "git checkout" { git -C $Src checkout -q -f --detach $Commit }
    Invoke-Native "git clean" { git -C $Src clean -qfd }
    if (git -C $Src status --porcelain) { throw "the build folder does not match $Commit" }
    Write-Host "HEAD $(git -C $Src log -1 --format='%h %s')"

    Invoke-Native "manifest check" { python (Join-Path $Src "deploy\windows\store\validate_msix_manifest.py") }

    $env:CARGO_TARGET_DIR = Join-Path $Work "target"
    Push-Location $Src
    # The Microsoft toolchain with a static C runtime: both programs then need nothing but DLLs
    # that are part of Windows. A GNU-toolchain build needs WebView2Loader.dll beside the desktop
    # program, which an update of the program file alone would not bring along.
    $env:RUSTFLAGS = "-C target-feature=+crt-static"
    try { Invoke-Native "cargo build" { cargo +stable-x86_64-pc-windows-msvc build --release -p modesty-cli -p modesty-desktop } }
    finally { Pop-Location }
    Write-Host "VERSION $(& "$Rel\modesty.exe" --version)"

    # Windows shows this name in its warnings, in Task Manager and in the file's properties.
    foreach ($exe in @("modesty.exe", "modesty-desktop.exe")) {
        $info = (Get-Item "$Rel\$exe").VersionInfo
        if ($info.ProductName -ne "Modesty" -or -not $info.FileVersion) { throw "$exe carries no name or version" }
        Write-Host "NAMED $exe '$($info.FileDescription)' $($info.FileVersion) by $($info.CompanyName)"
    }

    # Sign the programs before anything is packed, so the zip, the package and the updater all get
    # the signed ones. The package must name the certificate's owner as its publisher.
    . (Join-Path $Src "deploy\windows\signing.ps1")
    $signing = Get-SigningConfig
    if ($signing) {
        $Publisher = Invoke-CodeSign -Config $signing -Files @("$Rel\modesty.exe", "$Rel\modesty-desktop.exe")
        Write-Host "PROGRAMS_SIGNED_BY $Publisher"
    }

    # Left by builds made with the GNU toolchain; build-msix.ps1 would pack it.
    $staleLoader = Join-Path $Rel "WebView2Loader.dll"
    if (Test-Path $staleLoader) { Remove-Item -Force $staleLoader }

    if (Test-Path $Out) { Remove-Item -Recurse -Force $Out }
    New-Item -ItemType Directory -Force -Path $Out | Out-Null

    # Portable zip: both programs, the interface files and the model recommendations.
    $stage = Join-Path $Out "zip-stage\Modesty-$Version-windows-x64"
    New-Item -ItemType Directory -Force -Path "$stage\desktop", "$stage\data" | Out-Null
    Copy-Item -Force "$Rel\modesty.exe", "$Rel\modesty-desktop.exe" $stage
    Copy-Item -Recurse -Force "$Src\desktop\renderer" "$stage\desktop\renderer"
    if (Test-Path "$Src\desktop\widget") { Copy-Item -Recurse -Force "$Src\desktop\widget" "$stage\desktop\widget" }
    foreach ($icon in @("icon.png", "icon-light.png")) {
        if (Test-Path "$Src\desktop\$icon") { Copy-Item -Force "$Src\desktop\$icon" "$stage\desktop\$icon" }
    }
    foreach ($df in @("model-recommendations.v2.json", "model-recommendations.schema.v2.json")) {
        if (Test-Path "$Src\data\$df") { Copy-Item -Force "$Src\data\$df" "$stage\data\$df" }
    }
    Test-StartsAlone $stage
    $zip = Join-Path $Out "Modesty-$Version-windows-x64.zip"
    Compress-Archive -Path $stage -DestinationPath $zip -Force
    Remove-Item -Recurse -Force (Join-Path $Out "zip-stage")

    $msix = Join-Path $Out "Modesty-$MsixVersion.msix"
    if ($signing) {
        & (Join-Path $Src "deploy\windows\store\build-msix.ps1") -IdentityName $IdentityName -Publisher $Publisher `
            -Version $MsixVersion -ReleaseDir $Rel -OutDir $Out |
            Select-Object -Last 3 | Out-String | Write-Host
        Test-StartsAlone (Join-Path $Out "stage")
        Write-Host "SIGNED_BY $(Invoke-CodeSign -Config $signing -Files @($msix))"
        Write-Host "WINDOWS_SIGNING real"
    }
    else {
    # MSIX, signed with a certificate that lives only for this run.
    New-Item -ItemType Directory -Force -Path $certDir | Out-Null
    $cert = New-SelfSignedCertificate -Type Custom -Subject $Publisher -KeyUsage DigitalSignature `
        -FriendlyName "Modesty installer test signing" -CertStoreLocation "Cert:\CurrentUser\My" `
        -TextExtension @("2.5.29.37={text}1.3.6.1.5.5.7.3.3", "2.5.29.19={text}")
    $thumb = $cert.Thumbprint
    $pfxPass = [guid]::NewGuid().ToString("N")
    $pfx = Join-Path $certDir "test.pfx"
    Export-PfxCertificate -Cert "Cert:\CurrentUser\My\$thumb" -FilePath $pfx `
        -Password (ConvertTo-SecureString -String $pfxPass -Force -AsPlainText) | Out-Null
    & (Join-Path $Src "deploy\windows\store\build-msix.ps1") -IdentityName $IdentityName -Publisher $Publisher `
        -Version $MsixVersion -ReleaseDir $Rel -OutDir $Out -CertPath $pfx -CertPassword $pfxPass -SkipTimestamp |
        Select-Object -Last 3 | Out-String | Write-Host

    Test-StartsAlone (Join-Path $Out "stage")
    $sig = Get-AuthenticodeSignature -FilePath $msix
    if (-not $sig.SignerCertificate -or $sig.SignerCertificate.Thumbprint -ne $thumb) {
        throw "the MSIX is not signed by this run's certificate"
    }
    Write-Host "SIGNED_BY $($sig.SignerCertificate.Subject)"
    Write-Host "WINDOWS_SIGNING test"
    }

    # The plain programs go into the release too, for the in-app updater.
    foreach ($f in @($zip, $msix, "$Rel\modesty.exe", "$Rel\modesty-desktop.exe")) {
        Write-Host ("{0}  {1}" -f (Get-FileHash $f -Algorithm SHA256).Hash.ToLower(), (Split-Path $f -Leaf))
    }
    Write-Host "WINDOWS_BUILD_OK"
}
catch {
    Write-Host "WINDOWS_BUILD_FAILED: $($_.Exception.Message)"
    exit 1
}
finally {
    if ($thumb -and (Test-Path "Cert:\CurrentUser\My\$thumb")) { Remove-Item "Cert:\CurrentUser\My\$thumb" -Force -ErrorAction SilentlyContinue }
    if (Test-Path $certDir) { Remove-Item -Recurse -Force $certDir -ErrorAction SilentlyContinue }
}
