# Enable/disable permanent elevated autostart for experimental ETW.
# Mechanism: Scheduled Task "ACDF-Monitor" with RunLevel=Highest.
#   - Register once with Admin (UAC prompt once)
#   - Every logon: task runs elevated → no more UAC
#
#   pwsh -File tools\enable-etw-autostart.ps1
#   pwsh -File tools\enable-etw-autostart.ps1 -Off

[CmdletBinding()]
param([switch]$Off)

$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$taskName = 'ACDF-Monitor'
$cfgDir = Join-Path $env:LOCALAPPDATA 'ACDF'
$cfgPath = Join-Path $cfgDir 'config.json'
$daemonRelease = Join-Path $root 'rust\target\release\acdf-daemon.exe'
$daemonDebug = Join-Path $root 'rust\target\debug\acdf-daemon.exe'
$daemon = if (Test-Path $daemonRelease) { $daemonRelease } elseif (Test-Path $daemonDebug) { $daemonDebug } else { $null }

function Merge-EtwConfig([bool]$on) {
    if (-not (Test-Path $cfgDir)) { New-Item -ItemType Directory -Path $cfgDir -Force | Out-Null }
    $obj = [ordered]@{}
    if (Test-Path $cfgPath) {
        try {
            $old = Get-Content $cfgPath -Raw -Encoding UTF8 | ConvertFrom-Json
            foreach ($p in $old.PSObject.Properties) { $obj[$p.Name] = $p.Value }
        } catch {}
    }
    $obj['etw_disk'] = [bool]$on
    if (-not $obj.Contains('sample_interval_ms')) { $obj['sample_interval_ms'] = 500 }
    ($obj | ConvertTo-Json) | Set-Content $cfgPath -Encoding UTF8
    Write-Host "config etw_disk=$on → $cfgPath"
}

function Register-Task([string]$RunLevel) {
    if (-not $daemon) { throw "acdf-daemon.exe not found — build release first" }
    $wd = Split-Path $daemon -Parent
    $isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).
        IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)

    $body = @"
`$ErrorActionPreference = 'Stop'
`$taskName = '$taskName'
`$daemon = '$($daemon -replace "'","''")'
`$wd = '$($wd -replace "'","''")'
`$user = '$env:USERNAME'
if (Get-ScheduledTask -TaskName `$taskName -EA SilentlyContinue) {
  Unregister-ScheduledTask -TaskName `$taskName -Confirm:`$false
}
`$action = New-ScheduledTaskAction -Execute `$daemon -WorkingDirectory `$wd
`$trigger = New-ScheduledTaskTrigger -AtLogOn -User "`$env:USERDOMAIN\`$user"
`$settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -StartWhenAvailable -RestartCount 3 -RestartInterval (New-TimeSpan -Minutes 1)
`$principal = New-ScheduledTaskPrincipal -UserId `$user -LogonType Interactive -RunLevel $RunLevel
Register-ScheduledTask -TaskName `$taskName -Action `$action -Trigger `$trigger -Settings `$settings -Principal `$principal -Force | Out-Null
Get-Process acdf-daemon -EA SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 400
Start-ScheduledTask -TaskName `$taskName -EA SilentlyContinue
"@
    $tmp = Join-Path $env:TEMP "acdf-task-$RunLevel.ps1"
    Set-Content -LiteralPath $tmp -Value $body -Encoding UTF8

    if ($RunLevel -eq 'Highest' -and -not $isAdmin) {
        Write-Host "Requesting Admin once to register Highest task (then no more UAC on logon)…" -ForegroundColor Cyan
        Start-Process pwsh -Verb RunAs -ArgumentList @('-NoProfile','-ExecutionPolicy','Bypass','-File',$tmp) -Wait
    } else {
        & pwsh -NoProfile -ExecutionPolicy Bypass -File $tmp
    }

    $t = Get-ScheduledTask -TaskName $taskName -EA SilentlyContinue
    if (-not $t) { throw "Task $taskName missing after register" }
    Write-Host "OK: $taskName RunLevel=$($t.Principal.RunLevel) State=$($t.State)" -ForegroundColor Green
}

if ($Off) {
    Merge-EtwConfig $false
    Register-Task 'Limited'
    Write-Host "ETW autostart off. Daemon runs as normal user."
} else {
    Merge-EtwConfig $true
    Register-Task 'Highest'
    Write-Host "ETW autostart on. Logon starts elevated daemon without UAC."
    Write-Host "About page / log should show DiskIO session when admin token works."
}
