<#
.SYNOPSIS
    Installs the zero-dependency oa-cite Streamable HTTP MCP server on WINHOST (:8096/mcp)
    backed by WINHOST's OpenAccountants MCP (:8092/mcp), so staff PCs need no local Python.
.EXAMPLE
    .\install-oa-cite-server.ps1 -SourceDir "C:\dev\contoso-stack\oa-cite"
#>
[CmdletBinding()]
param(
    [Parameter(Mandatory)]
    [string]$SourceDir,
    [string]$ServiceDir = "C:\tools\modesty-oa-cite",
    [string]$UpstreamOaUrl = "http://127.0.0.1:8092/mcp",
    [int]$Port = 8096
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

foreach ($f in @("oa_cite_core.py", "oa_cite_mcp.py")) {
    $src = Join-Path $SourceDir $f
    if (-not (Test-Path -LiteralPath $src -PathType Leaf)) {
        throw "Missing required file: $src"
    }
}

New-Item -ItemType Directory -Force -Path $ServiceDir | Out-Null
Copy-Item -LiteralPath (Join-Path $SourceDir "oa_cite_core.py") -Destination (Join-Path $ServiceDir "oa_cite_core.py") -Force
Copy-Item -LiteralPath (Join-Path $SourceDir "oa_cite_mcp.py") -Destination (Join-Path $ServiceDir "oa_cite_mcp.py") -Force

$py = (Get-Command python).Source
$entry = Join-Path $ServiceDir "oa_cite_mcp.py"
$action = New-ScheduledTaskAction -Execute $py -Argument "`"$entry`" --http --host 0.0.0.0 --port $Port --oa-url `"$UpstreamOaUrl`"" -WorkingDirectory $ServiceDir
$trigger = New-ScheduledTaskTrigger -AtStartup
$settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -RestartCount 3 -RestartInterval (New-TimeSpan -Minutes 1) -ExecutionTimeLimit ([TimeSpan]::Zero)
Register-ScheduledTask -TaskName "ModestyOaCiteMCP" -Action $action -Trigger $trigger -Settings $settings -Force | Out-Null
Start-ScheduledTask -TaskName "ModestyOaCiteMCP"
Start-Sleep -Seconds 2
$h = Invoke-RestMethod -Uri "http://127.0.0.1:$Port/health" -TimeoutSec 5
Write-Host "[oa-cite] Live on :$Port -> $($h | ConvertTo-Json -Compress)"
Write-Host "[oa-cite] Expose over Tailscale HTTPS with: tailscale serve --bg --https=$Port http://127.0.0.1:$Port"
