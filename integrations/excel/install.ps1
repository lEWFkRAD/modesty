# Installs "Modesty for Excel" for the signed-in user and keeps its service running.
# Run it in an administrator PowerShell of that user, from a copy of this folder:
#   install.ps1 -NodeExe <path of node.exe, version 20 or newer>
# Running it again updates the files and keeps the certificate.
param(
  [Parameter(Mandatory = $true)][string]$NodeExe,
  [string]$Port = "8788"
)
$ErrorActionPreference = "Stop"; $ProgressPreference = "SilentlyContinue"
$base = Join-Path $env:LOCALAPPDATA "Modesty"
$panel = Join-Path $base "excel-panel"
$cert = Join-Path $base "excel-cert"
$task = "Modesty Excel Bridge"
$me = [Security.Principal.WindowsIdentity]::GetCurrent()
if (-not ([Security.Principal.WindowsPrincipal]$me).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) { throw "Run this as administrator." }
if (-not (Test-Path (Join-Path $base "gateway_token"))) { throw "Modesty is not set up for this user." }
if ((Get-AuthenticodeSignature $NodeExe).Status -ne "Valid") { throw "node.exe is not signed properly." }

# Stop only our own service. Another program on the port is a reason to stop here, not to end it.
$old = Get-ScheduledTask -TaskName $task -ErrorAction SilentlyContinue
if ($old) { Stop-ScheduledTask -TaskName $task }
Get-CimInstance Win32_Process -Filter "Name='node.exe'" | Where-Object { $_.CommandLine -like "*$panel\broker\server.mjs*" } | ForEach-Object { Stop-Process -Id $_.ProcessId -Force }
Start-Sleep 1
if (Get-NetTCPConnection -LocalPort $Port -State Listen -ErrorAction SilentlyContinue) { throw "Port $Port is used by another program." }

# 1. Files. Uploads and exports are in the "data" folder here; nothing in it is touched.
foreach ($d in "assets", "broker", "node") { New-Item -ItemType Directory -Force (Join-Path $panel $d) | Out-Null }
if ((Resolve-Path $PSScriptRoot).Path -ne (Resolve-Path $panel).Path) {
  Get-ChildItem $PSScriptRoot -File | Copy-Item -Destination $panel -Force
  Copy-Item (Join-Path $PSScriptRoot "assets\*") (Join-Path $panel "assets") -Force
  Copy-Item (Join-Path $PSScriptRoot "broker\*") (Join-Path $panel "broker") -Force
}
Copy-Item $NodeExe (Join-Path $panel "node\node.exe") -Force

# 2. A certificate for this PC only: valid for "localhost", cannot sign others. The key stays in a private folder.
$crt = Join-Path $cert "localhost.crt"; $key = Join-Path $cert "localhost.key"
$have = (Test-Path $crt) -and (Test-Path $key)
if ($have) { $have = (New-Object Security.Cryptography.X509Certificates.X509Certificate2 $crt).NotAfter -gt (Get-Date).AddDays(60) }
if (-not $have) {
  New-Item -ItemType Directory -Force $cert | Out-Null
  $acl = New-Object Security.AccessControl.DirectorySecurity
  $acl.SetAccessRuleProtection($true, $false)
  foreach ($sid in $me.User, (New-Object Security.Principal.SecurityIdentifier "S-1-5-18")) {
    $acl.AddAccessRule((New-Object Security.AccessControl.FileSystemAccessRule ($sid, "FullControl", "ContainerInherit,ObjectInherit", "None", "Allow")))
  }
  [IO.Directory]::SetAccessControl($cert, $acl)
  $ns = "Security.Cryptography.X509Certificates"
  $rsa = New-Object Security.Cryptography.RSACng 2048
  $r = New-Object "$ns.CertificateRequest" ("CN=localhost, O=Modesty for Excel on this PC", $rsa, [Security.Cryptography.HashAlgorithmName]::SHA256, [Security.Cryptography.RSASignaturePadding]::Pkcs1)
  $san = New-Object "$ns.SubjectAlternativeNameBuilder"; $san.AddDnsName("localhost"); $r.CertificateExtensions.Add($san.Build($true))
  $r.CertificateExtensions.Add((New-Object "$ns.X509BasicConstraintsExtension" ($false, $false, 0, $true)))
  $r.CertificateExtensions.Add((New-Object "$ns.X509KeyUsageExtension" ([Security.Cryptography.X509Certificates.X509KeyUsageFlags]"DigitalSignature,KeyEncipherment", $true)))
  $oids = New-Object Security.Cryptography.OidCollection; [void]$oids.Add((New-Object Security.Cryptography.Oid "1.3.6.1.5.5.7.3.1"))
  $r.CertificateExtensions.Add((New-Object "$ns.X509EnhancedKeyUsageExtension" ($oids, $true)))
  $c = $r.CreateSelfSigned([DateTimeOffset]::UtcNow.AddDays(-1), [DateTimeOffset]::UtcNow.AddYears(2))
  function Pem($label, [byte[]]$bytes) { "-----BEGIN $label-----`n" + (([Convert]::ToBase64String($bytes) -split "(.{64})" | Where-Object { $_ }) -join "`n") + "`n-----END $label-----`n" }
  # Windows PowerShell cannot write a key as PEM, so build the PKCS#1 form: a list of whole numbers.
  function Len([int]$n) { if ($n -lt 128) { , [byte[]]@($n) } elseif ($n -lt 256) { , [byte[]]@(0x81, $n) } else { , [byte[]]@(0x82, ($n -shr 8), ($n -band 255)) } }
  function Num([byte[]]$b) {
    $i = 0; while ($i -lt $b.Length - 1 -and $b[$i] -eq 0) { $i++ }
    [byte[]]$v = $b[$i..($b.Length - 1)]; if ($v[0] -ge 128) { $v = [byte[]](@(0) + $v) }
    , [byte[]](@(2) + (Len $v.Length) + $v)
  }
  $p = $rsa.ExportParameters($true)
  [byte[]]$body = (Num ([byte[]]@(0))) + (Num $p.Modulus) + (Num $p.Exponent) + (Num $p.D) + (Num $p.P) + (Num $p.Q) + (Num $p.DP) + (Num $p.DQ) + (Num $p.InverseQ)
  [IO.File]::WriteAllText($key, (Pem "RSA PRIVATE KEY" ([byte[]](@(0x30) + (Len $body.Length) + $body))))
  $others = @((Get-Acl $key).Access | Where-Object { $_.IdentityReference.Translate([Security.Principal.SecurityIdentifier]).Value -notin $me.User.Value, "S-1-5-18" })
  if ($others.Count) { Remove-Item $key; throw "The certificate folder is not private." }
  [IO.File]::WriteAllText($crt, (Pem "CERTIFICATE" $c.RawData))
}
$pub = New-Object Security.Cryptography.X509Certificates.X509Certificate2 $crt
$store = New-Object Security.Cryptography.X509Certificates.X509Store "Root", "LocalMachine"
$store.Open("ReadWrite")
if (-not $store.Certificates.Find("FindByThumbprint", $pub.Thumbprint, $false).Count) { $store.Add($pub) }
$store.Close()

# 3. The service: starts with the PC, without anybody signing in, and is started again if it ever stops.
$script = Join-Path $panel "start.ps1"
$action = New-ScheduledTaskAction -Execute "powershell.exe" -WorkingDirectory $panel -Argument "-NoProfile -NonInteractive -WindowStyle Hidden -ExecutionPolicy Bypass -File `"$script`" -CertDir `"$cert`" -Port $Port"
$again = New-ScheduledTaskTrigger -Once -At (Get-Date).Date -RepetitionInterval (New-TimeSpan -Minutes 5)
$settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -ExecutionTimeLimit ([TimeSpan]::Zero) -MultipleInstances IgnoreNew -RestartCount 3 -RestartInterval (New-TimeSpan -Minutes 1) -StartWhenAvailable
$who = New-ScheduledTaskPrincipal -UserId $me.Name -LogonType S4U -RunLevel Limited
Register-ScheduledTask -TaskName $task -Action $action -Trigger @((New-ScheduledTaskTrigger -AtStartup), $again) -Settings $settings -Principal $who -Description "Local service behind Modesty for Excel" -Force | Out-Null
Start-ScheduledTask -TaskName $task

# 4. Tell Excel about the panel.
$manifest = Join-Path $panel "manifest.xml"
[xml]$x = Get-Content $manifest -Raw
$reg = "HKCU:\Software\Microsoft\Office\16.0\WEF\Developer"
if (-not (Test-Path $reg)) { New-Item $reg -Force | Out-Null }
New-ItemProperty $reg -Name $x.OfficeApp.Id -Value $manifest -PropertyType String -Force | Out-Null

# 5. Check it the way Excel will reach it, certificate included.
[Net.ServicePointManager]::SecurityProtocol = "Tls12"
$h = $null
foreach ($i in 1..15) { Start-Sleep 1; try { $h = Invoke-RestMethod "https://localhost:$Port/api/health" -TimeoutSec 5; if ($h.modesty_ready) { break } } catch { $last = $_.Exception.Message } }
if (-not $h) { throw "The panel's service does not answer: $last" }
"Modesty for Excel: service=$($h.service) ready=$($h.modesty_ready) ok=$($h.ok) certificate until $($pub.NotAfter.ToString('yyyy-MM-dd'))"
if (-not $h.modesty_ready) { throw "The panel works, but Modesty does not answer it." }
