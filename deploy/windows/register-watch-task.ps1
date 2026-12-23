<#
.SYNOPSIS
  Registers an opt-in Windows Scheduled Task for Modesty's bounded ambient Watchstander
  (`modesty watch tick`) running every 15 minutes under the current user.

.DESCRIPTION
  Shipped uninstalled (no auto-deploy). Run manually when ready to enable background
  watchstanding. Respects `ORDERS.md`, `standing-orders.toml`, quiet hours, GPU thermal
  guards, daily loop-pass caps, and interactive yield automatically.
#>
param(
    [string]$ModestyExe = "$env:USERPROFILE\.local\bin\modesty.exe",
    [string]$DataDir = "",
    [int]$IntervalMinutes = 15,
    [string]$TaskName = "Modesty_Watchstander"
)

$ErrorActionPreference = "Stop"
if (-not $DataDir) {
    $DataDir = if ($env:MODESTY_DATA_DIR -and $env:MODESTY_DATA_DIR.Trim()) {
        $env:MODESTY_DATA_DIR.Trim()
    } elseif ($env:LOCALAPPDATA -and $env:LOCALAPPDATA.Trim()) {
        Join-Path $env:LOCALAPPDATA.Trim() "Modesty"
    } else {
        Join-Path $env:USERPROFILE "AppData\Local\Modesty"
    }
}
if (-not (Test-Path $ModestyExe)) {
    throw "modesty.exe not found at '$ModestyExe'. Build/install modesty.exe first or pass -ModestyExe."
}

$argString = "--data-dir `"$DataDir`" watch tick --json"
$action = New-ScheduledTaskAction -Execute $ModestyExe -Argument $argString
$trigger = New-ScheduledTaskTrigger -Once -At (Get-Date).AddMinutes(1) -RepetitionInterval (New-TimeSpan -Minutes $IntervalMinutes)
$settings = New-ScheduledTaskSettingsSet `
    -AllowStartIfOnBatteries `
    -DontStopIfGoingOnBatteries `
    -StartWhenAvailable `
    -MultipleInstances IgnoreNew `
    -ExecutionTimeLimit (New-TimeSpan -Minutes 10)

Register-ScheduledTask -TaskName $TaskName -Action $action -Trigger $trigger -Settings $settings -Force | Out-Null
Write-Host "Registered scheduled task '$TaskName' running every $IntervalMinutes minutes (data_dir=$DataDir)."
