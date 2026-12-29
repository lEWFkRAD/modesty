<#
.SYNOPSIS
    Connects this desk's Modesty to the person's own mail program (Outlook or Thunderbird).
.DESCRIPTION
    Run as the desk's user while that person is signed in. Outlook needs the classic program
    with a mail profile; see outlook-bridge.ps1 and thunderbird-bridge.ps1. Copies the helper,
    makes a new token (sealed in Modesty's vault, only its hash is stored beside the helper),
    registers a task in the person's session, and adds the plugin. -Remove takes it away again.
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)][ValidateSet('Outlook', 'Thunderbird')][string]$Client,
    [int]$Port = 18796,
    [switch]$Remove
)

$ErrorActionPreference = 'Stop'; $ProgressPreference = 'SilentlyContinue'
$DataDir = if ($env:MODESTY_DATA_DIR) { $env:MODESTY_DATA_DIR } else { Join-Path $env:LOCALAPPDATA 'Modesty' }
$Name = $Client.ToLowerInvariant()
$Script = "$Name-bridge.ps1"
$Root = Join-Path $DataDir "$Name-bridge"
$Task = "Modesty $Client Bridge"
$Manifest = Join-Path $DataDir "plugins\$Name.toml"
$Modesty = Join-Path $env:USERPROFILE '.local\bin\modesty.exe'

if ($Remove) {
    Stop-ScheduledTask -TaskName $Task -ErrorAction SilentlyContinue
    Unregister-ScheduledTask -TaskName $Task -Confirm:$false -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath $Manifest -Force -ErrorAction SilentlyContinue
    & $Modesty secret rm desk "${Name}_token" 2>$null | Out-Null
    foreach ($f in $Script, 'token.sha256') { Remove-Item -LiteralPath (Join-Path $Root $f) -Force -ErrorAction SilentlyContinue }
    Write-Host 'Removed. Restart Modesty Server to drop the tools. Saved attachments and the log are still in' $Root
    return
}

if ($Client -eq 'Outlook') {
    $exe = (Get-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths\OUTLOOK.EXE' -ErrorAction SilentlyContinue).'(default)'
    if (-not $exe -or -not (Test-Path $exe)) { throw 'Classic Outlook is not installed on this PC.' }
    $profileName = (Get-ItemProperty 'HKCU:\Software\Microsoft\Office\16.0\Outlook' -ErrorAction SilentlyContinue).DefaultProfile
    if (-not $profileName) { throw 'Outlook has no mail profile for this Windows user, so there is no mail to connect.' }
} elseif (-not (Test-Path (Join-Path $env:APPDATA 'Thunderbird\profiles.ini'))) {
    throw 'Thunderbird has no mail profile for this Windows user, so there is no mail to connect.'
}

New-Item -ItemType Directory -Force -Path $Root | Out-Null
Stop-ScheduledTask -TaskName $Task -ErrorAction SilentlyContinue
Copy-Item -LiteralPath (Join-Path $PSScriptRoot $Script) -Destination (Join-Path $Root $Script) -Force
# Only this user, administrators and Windows itself may read the folder (it can hold attachments).
$sid = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
& icacls.exe $Root /inheritance:r /grant:r "*${sid}:(OI)(CI)F" '*S-1-5-18:(OI)(CI)F' '*S-1-5-32-544:(OI)(CI)F' | Out-Null
if ($LASTEXITCODE) { throw 'Could not restrict the helper folder.' }

$raw = New-Object byte[] 32; $rng = [Security.Cryptography.RandomNumberGenerator]::Create(); $rng.GetBytes($raw)
$token = -join ($raw | ForEach-Object { $_.ToString('x2') })
$sha = [Security.Cryptography.SHA256]::Create()
$hash = -join ($sha.ComputeHash([Text.Encoding]::UTF8.GetBytes($token)) | ForEach-Object { $_.ToString('x2') })
[IO.File]::WriteAllText((Join-Path $Root 'token.sha256'), $hash)
$token | & $Modesty secret set desk "${Name}_token" --stdin | Out-Null
if ($LASTEXITCODE) { throw 'Could not store the token in the Modesty vault.' }

[IO.File]::WriteAllText($Manifest, @"
name = "$Name"
transport = "http"
url = "http://127.0.0.1:$Port/mcp"
secret_scopes = ["desk"]
description = "This PC's own $Client mail: search, read, save attachments, write drafts (never sends)"
enabled = true
eager = false

[headers]
Authorization = "Bearer secret://desk/${Name}_token"
"@)

# The firm plugin list decides what may connect. Releases carry this already; a desk on an older
# release gets the same entries here (old file kept beside it).
$firm = Join-Path $DataDir 'config.firm.toml'
if (Test-Path -LiteralPath $firm) {
    $text = [IO.File]::ReadAllText($firm); $new = $text
    if ($new -match '(?s)allowed_plugins = \[(.*?)\]' -and $Matches[1] -notmatch "`"$Name`"") {
        $new = ([regex]'allowed_plugins = \[').Replace($new, "allowed_plugins = [`n    `"$Name`",", 1)
    }
    if ($new -notmatch '(?m)^confirm_plugin_tools = \[') { $new = ([regex]'(?m)^\[policy\]\r?$').Replace($new, "[policy]`nconfirm_plugin_tools = []", 1) }
    foreach ($tool in "mcp__${Name}__${Name}_draft", "mcp__${Name}__${Name}_save_attachment") {
        if ($new -notmatch "`"$tool`"") { $new = ([regex]'(?m)^confirm_plugin_tools = \[').Replace($new, "confirm_plugin_tools = [`"$tool`", ", 1) }
    }
    $new = $new -replace '(?m)^(confirm_plugin_tools = \[.*), \]', '$1]'
    if ($new -ne $text) {
        Copy-Item -LiteralPath $firm -Destination "$firm.bak-$(Get-Date -Format 'yyyyMMdd-HHmmss')"
        [IO.File]::WriteAllText($firm, $new)
    }
}

$ps = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
$action = New-ScheduledTaskAction -Execute $ps -Argument "-NoLogo -NoProfile -NonInteractive -Sta -WindowStyle Hidden -ExecutionPolicy Bypass -File `"$(Join-Path $Root $Script)`" -Port $Port"
$me = [Security.Principal.WindowsIdentity]::GetCurrent().Name
$logon = New-ScheduledTaskTrigger -AtLogOn -User $me
$again = New-ScheduledTaskTrigger -Once -At (Get-Date).Date -RepetitionInterval (New-TimeSpan -Minutes 5)
$set = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -StartWhenAvailable -MultipleInstances IgnoreNew -ExecutionTimeLimit ([TimeSpan]::Zero)
$who = New-ScheduledTaskPrincipal -UserId $me -LogonType Interactive -RunLevel Limited
Register-ScheduledTask -TaskName $Task -Action $action -Trigger $logon, $again -Settings $set -Principal $who -Description 'Lets Modesty read this person''s own mail. Listens on this PC only.' -Force | Out-Null
Start-ScheduledTask -TaskName $Task

$ok = $null
foreach ($i in 1..20) {
    Start-Sleep -Milliseconds 700
    try { $ok = Invoke-RestMethod "http://127.0.0.1:$Port/health" -Headers @{ Authorization = "Bearer $token" } -TimeoutSec 3; break } catch { }
}
if (-not $ok) { throw "The helper did not start. See $Root\bridge.log. (It needs the person to be signed in.)" }
Write-Host "Helper v$($ok.version) answers on 127.0.0.1:$Port in Windows session $($ok.session)."
Write-Host 'Restart Modesty Server so it picks up the tools and the firm plugin list.'
