# Permanent elevated autostart for ETW (task ACDF-Monitor RunLevel Highest).
# GUI calls this elevated once; later logons need no UAC.
#
#   pwsh -File tools\enable-etw-autostart.ps1 [-Off] [-Silent] [-DaemonPath path] [-ResultFile path]

[CmdletBinding()]
param(
    [switch]$Off,
    [switch]$Silent,
    [string]$DaemonPath = '',
    [string]$ResultFile = ''
)

$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$taskName = 'ACDF-Monitor'
$cfgDir = Join-Path $env:LOCALAPPDATA 'ACDF'
$cfgPath = Join-Path $cfgDir 'config.json'
if (-not $ResultFile) {
    $ResultFile = Join-Path $env:TEMP 'acdf-etw-autostart-result.txt'
}

function Write-Info([string]$m) {
    if (-not $Silent) { Write-Host $m }
}

function Write-Result([string]$status, [string]$message) {
    $line = "$status|$message"
    try {
        Set-Content -LiteralPath $ResultFile -Value $line -Encoding UTF8 -Force
    } catch {}
    if (-not $Silent) { Write-Host $line }
}

try {
    $daemon = $null
    if ($DaemonPath -and (Test-Path -LiteralPath $DaemonPath)) {
        $daemon = (Resolve-Path -LiteralPath $DaemonPath).Path
    } else {
        foreach ($c in @(
            (Join-Path $root 'rust\target\release\acdf-daemon.exe'),
            (Join-Path $root 'rust\target\debug\acdf-daemon.exe')
        )) {
            if (Test-Path -LiteralPath $c) {
                $daemon = (Resolve-Path -LiteralPath $c).Path
                break
            }
        }
    }
    if (-not $daemon) {
        throw "acdf-daemon.exe not found"
    }

    $wd = Split-Path $daemon -Parent
    $isAdmin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).
        IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
    if (-not $isAdmin) {
        throw "not elevated (need Admin / UAC)"
    }

    # Merge config
    if (-not (Test-Path $cfgDir)) { New-Item -ItemType Directory -Path $cfgDir -Force | Out-Null }
    $obj = [ordered]@{}
    if (Test-Path $cfgPath) {
        try {
            $old = Get-Content $cfgPath -Raw -Encoding UTF8 | ConvertFrom-Json
            foreach ($p in $old.PSObject.Properties) { $obj[$p.Name] = $p.Value }
        } catch {}
    }
    $etwOn = -not $Off
    $obj['etw_disk'] = [bool]$etwOn
    if (-not $obj.Contains('sample_interval_ms')) { $obj['sample_interval_ms'] = 500 }
    ($obj | ConvertTo-Json) | Set-Content $cfgPath -Encoding UTF8

    $runLevel = if ($etwOn) { 'Highest' } else { 'Limited' }
    $user = $env:USERNAME

    if (Get-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue) {
        Unregister-ScheduledTask -TaskName $taskName -Confirm:$false
    }
    $action = New-ScheduledTaskAction -Execute $daemon -WorkingDirectory $wd
    $trigger = New-ScheduledTaskTrigger -AtLogOn -User "$env:USERDOMAIN\$user"
    $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries `
        -StartWhenAvailable -RestartCount 3 -RestartInterval (New-TimeSpan -Minutes 1)
    $principal = New-ScheduledTaskPrincipal -UserId $user -LogonType Interactive -RunLevel $runLevel
    Register-ScheduledTask -TaskName $taskName -Action $action -Trigger $trigger `
        -Settings $settings -Principal $principal -Force | Out-Null

    Get-Process acdf-daemon -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 600
    Start-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 800

    $t = Get-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue
    if (-not $t) { throw "task missing after register" }

    Write-Result 'OK' "RunLevel=$($t.Principal.RunLevel);etw_disk=$etwOn;daemon=$daemon"
}
catch {
    Write-Result 'ERR' ($_.Exception.Message)
    exit 1
}
