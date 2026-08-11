# Permanent elevated autostart for ETW (task ACDF-Monitor RunLevel Highest).
# Standalone repair helper; the Rust GUI now registers tasks from an in-memory
# encoded command and does not pass temporary result files across UAC.
#
#   pwsh -File tools\enable-etw-autostart.ps1 [-Off] [-NoTray] [-Silent]
#       [-DaemonPath path] [-GuiPath path]

[CmdletBinding()]
param(
    [switch]$Off,
    [switch]$NoTray,
    [switch]$Silent,
    [string]$DaemonPath = '',
    [string]$GuiPath = ''
)

$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
$taskName = 'ACDF-Monitor'
$cfgDir = Join-Path $env:LOCALAPPDATA 'ACDF'
$cfgPath = Join-Path $cfgDir 'config.json'

function Write-Info([string]$m) {
    if (-not $Silent) { Write-Host $m }
}

function Write-Result([string]$status, [string]$message) {
    $line = "$status|$message"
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
    $gui = $null
    if ($GuiPath -and (Test-Path -LiteralPath $GuiPath)) {
        $gui = (Resolve-Path -LiteralPath $GuiPath).Path
    } else {
        foreach ($c in @(
            (Join-Path (Split-Path $daemon -Parent) 'acdf-gui.exe'),
            (Join-Path $root 'rust\target\release\acdf-gui.exe'),
            (Join-Path $root 'rust\target\debug\acdf-gui.exe')
        )) {
            if (Test-Path -LiteralPath $c) {
                $gui = (Resolve-Path -LiteralPath $c).Path
                break
            }
        }
    }
    if (-not $gui -and -not $NoTray) {
        throw "acdf-gui.exe not found"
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
    $trayOn = -not $NoTray
    $obj['etw_disk'] = [bool]$etwOn
    $obj['start_gui_at_login'] = [bool]$trayOn
    if (-not $obj.Contains('sample_interval_ms')) { $obj['sample_interval_ms'] = 500 }
    ($obj | ConvertTo-Json) | Set-Content $cfgPath -Encoding UTF8

    $runLevel = if ($etwOn) { 'Highest' } else { 'Limited' }
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $account = $identity.Name

    $action = New-ScheduledTaskAction -Execute $daemon -WorkingDirectory $wd
    $trigger = New-ScheduledTaskTrigger -AtLogOn -User $account
    $trigger.Delay = 'PT5S'
    $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries `
        -StartWhenAvailable -RestartCount 3 -RestartInterval (New-TimeSpan -Minutes 1) `
        -ExecutionTimeLimit ([TimeSpan]::Zero)
    $principal = New-ScheduledTaskPrincipal -UserId $account -LogonType Interactive -RunLevel $runLevel
    Register-ScheduledTask -TaskName $taskName -Action $action -Trigger $trigger `
        -Settings $settings -Principal $principal -Description 'ACDF monitoring daemon' -Force | Out-Null

    $trayTaskName = 'ACDF-Tray'
    if ($trayOn) {
        $trayAction = New-ScheduledTaskAction -Execute $gui -Argument '--tray' `
            -WorkingDirectory (Split-Path $gui -Parent)
        $trayTrigger = New-ScheduledTaskTrigger -AtLogOn -User $account
        $trayTrigger.Delay = 'PT8S'
        $traySettings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries `
            -DontStopIfGoingOnBatteries -StartWhenAvailable -RestartCount 3 `
            -RestartInterval (New-TimeSpan -Minutes 1) -ExecutionTimeLimit ([TimeSpan]::Zero)
        $trayPrincipal = New-ScheduledTaskPrincipal -UserId $account `
            -LogonType Interactive -RunLevel Limited
        Register-ScheduledTask -TaskName $trayTaskName -Action $trayAction `
            -Trigger $trayTrigger -Settings $traySettings -Principal $trayPrincipal `
            -Description 'ACDF notification area GUI' -Force | Out-Null
    } else {
        $oldTrayTask = Get-ScheduledTask -TaskName $trayTaskName -ErrorAction SilentlyContinue
        if ($oldTrayTask) {
            Unregister-ScheduledTask -TaskName $trayTaskName -Confirm:$false
        }
    }

    # Restart only the daemon registered by this script. A process-name-only
    # match could terminate an unrelated binary with the same name.
    $daemonFullPath = [System.IO.Path]::GetFullPath($daemon)
    Get-Process -Name acdf-daemon -ErrorAction SilentlyContinue |
        Where-Object {
            try {
                $_.Path -and ([System.IO.Path]::GetFullPath($_.Path) -ieq $daemonFullPath)
            } catch {
                $false
            }
        } |
        Stop-Process -Force -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 600
    Start-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 800

    $t = Get-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue
    if (-not $t) { throw "task missing after register" }

    Write-Result 'OK' "RunLevel=$($t.Principal.RunLevel);etw_disk=$etwOn;tray=$trayOn;daemon=$daemon"
}
catch {
    Write-Result 'ERR' ($_.Exception.Message)
    exit 1
}
