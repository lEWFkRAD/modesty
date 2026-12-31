# Signs Windows programs and packages with the company's code signing certificate. Dot-source it.
#
# What to sign with is written on the build machine, never in this repository:
#   %USERPROFILE%\.modesty-release\signing.json
#
# A certificate Windows can see (USB token, or a cloud key shown by the seller's key program):
#   { "mode": "certificate", "thumbprint": "<40 hex characters>" }
#
# Azure Artifact Signing (the key stays with Microsoft; needs its signtool plug-in and a login):
#   { "mode": "artifact-signing", "dlib": "C:\\...\\Azure.CodeSigning.Dlib.dll", "metadata": "C:\\...\\metadata.json" }
#
# The file holds no password and no key. Without the file nothing is signed with a real certificate.
# A website certificate (SSL/TLS) does not work: Windows wants one made for code signing.

$CodeSigningUsage = "1.3.6.1.5.5.7.3.3"

function Get-SigningConfig {
    param([string]$Path = (Join-Path $HOME ".modesty-release\signing.json"))
    if (-not (Test-Path -LiteralPath $Path)) { return $null }
    $config = Get-Content -Raw -LiteralPath $Path | ConvertFrom-Json
    switch ($config.mode) {
        "certificate" {
            $thumb = ("$($config.thumbprint)" -replace "[^0-9A-Fa-f]", "").ToUpperInvariant()
            if ($thumb.Length -ne 40) { throw "signing.json: thumbprint must be 40 hex characters" }
            $cert = Get-ChildItem Cert:\CurrentUser\My, Cert:\LocalMachine\My |
                Where-Object { $_.Thumbprint -eq $thumb } | Select-Object -First 1
            if (-not $cert) { throw "signing.json: no certificate $thumb in the Windows certificate store (is the token plugged in?)" }
            if (@($cert.EnhancedKeyUsageList | ForEach-Object { $_.ObjectId }) -notcontains $CodeSigningUsage) {
                throw "signing.json: '$($cert.Subject)' is not a code signing certificate; a website (SSL/TLS) certificate cannot sign programs"
            }
            if ($cert.NotAfter -lt (Get-Date)) { throw "signing.json: '$($cert.Subject)' ran out on $($cert.NotAfter)" }
            return [pscustomobject]@{
                Arguments = @("/sha1", $thumb)
                Timestamp = "http://timestamp.digicert.com"
            }
        }
        "artifact-signing" {
            foreach ($name in @("dlib", "metadata")) {
                if (-not $config.$name -or -not (Test-Path -LiteralPath $config.$name)) {
                    throw "signing.json: file for '$name' not found: $($config.$name)"
                }
            }
            return [pscustomobject]@{
                Arguments = @("/dlib", $config.dlib, "/dmdf", $config.metadata)
                Timestamp = "http://timestamp.acs.microsoft.com"
            }
        }
        default { throw "signing.json: mode must be 'certificate' or 'artifact-signing', got '$($config.mode)'" }
    }
}

# Signs the files, then checks each the way Windows does on somebody else's PC. Returns the
# certificate's subject, which an MSIX must name as its publisher.
function Invoke-CodeSign {
    param(
        [Parameter(Mandatory = $true)]$Config,
        [Parameter(Mandatory = $true)][string[]]$Files,
        # For a trial with a home-made certificate only.
        [switch]$AllowUntrusted
    )
    $signTool = Get-ChildItem "C:\Program Files (x86)\Windows Kits\10\bin\*\x64\signtool.exe" -ErrorAction SilentlyContinue |
        Sort-Object FullName -Descending | Select-Object -First 1 -ExpandProperty FullName
    if (-not $signTool) { throw "signtool.exe not found; install the Windows SDK" }

    $subject = $null
    foreach ($file in $Files) {
        $signArgs = @("sign", "/fd", "SHA256", "/tr", $Config.Timestamp, "/td", "SHA256") + $Config.Arguments + @($file)
        $previous = $ErrorActionPreference
        $ErrorActionPreference = "Continue"
        try { $output = & $signTool @signArgs 2>&1 | ForEach-Object { "$_" } } finally { $ErrorActionPreference = $previous }
        if ($LASTEXITCODE -ne 0) { throw "signing $(Split-Path $file -Leaf) failed: $($output -join ' ')" }

        $signature = Get-AuthenticodeSignature -LiteralPath $file
        if (-not $signature.SignerCertificate) { throw "$(Split-Path $file -Leaf) has no signature after signing" }
        if (-not $signature.TimeStamperCertificate) { throw "$(Split-Path $file -Leaf) has no timestamp, so it would stop working when the certificate runs out" }
        if ($signature.Status -ne "Valid" -and -not $AllowUntrusted) {
            throw "Windows does not trust the signature on $(Split-Path $file -Leaf): $($signature.Status) $($signature.StatusMessage)"
        }
        $subject = $signature.SignerCertificate.Subject
    }
    return $subject
}
