# ACDF guardian launcher. The daemon-managed guardian is the default because it
# covers every Codex process and owns Frida cleanup. Direct single-PID attach is
# retained only for controlled experiments behind -UnsafeDirect.
#
# Prereq (once):
#   pip install frida-tools
#   # or: py -m pip install frida-tools
#
# Usage:
#   # Start the daemon first, then enable its guardian:
#   pwsh -File tools\exp-write-hook\run-silent-drop.ps1
#
#   # Explicit legacy experiment (can make SQLite temporarily unreadable):
#   pwsh -File tools\exp-write-hook\run-silent-drop.ps1 -UnsafeDirect
#
# Measure SSD growth separately:
#   pwsh -File tools\exp-write-hook\measure-logs.ps1 -Watch

[CmdletBinding()]
param(
    [switch]$UnsafeDirect,
    [switch]$Spawn,
    ## Wait up to N seconds for Codex to appear, then attach (0 = no wait, fail if missing)
    [int]$WaitSec = 120,
    [string]$ProcessName = 'codex',
    [int]$PidOverride = 0,
    [string[]]$SpawnArgs = @()
)

$ErrorActionPreference = 'Stop'
$dir = $PSScriptRoot
$scriptJs = Join-Path $dir 'drop_logs_writes.js'
if (-not (Test-Path $scriptJs)) { throw "missing $scriptJs" }

function Find-Acdf {
    $command = Get-Command acdf.exe -ErrorAction SilentlyContinue
    if ($command) { return $command.Source }
    $candidates = @(
        (Join-Path $dir '..\..\acdf.exe'),
        (Join-Path $dir '..\..\rust\target\release\acdf.exe'),
        (Join-Path $dir '..\..\rust\target\debug\acdf.exe')
    )
    foreach ($candidate in $candidates) {
        if (Test-Path -LiteralPath $candidate) {
            return (Resolve-Path -LiteralPath $candidate).Path
        }
    }
    return $null
}

if (-not $UnsafeDirect) {
    if ($Spawn -or $PidOverride -gt 0 -or $SpawnArgs.Count -gt 0) {
        throw '-Spawn, -PidOverride and -SpawnArgs require -UnsafeDirect.'
    }
    $acdf = Find-Acdf
    if (-not $acdf) {
        throw 'acdf.exe not found. Build the Rust release binaries or put acdf.exe on PATH.'
    }
    Write-Host "ACDF CLI: $acdf"
    & $acdf guardian on
    if ($LASTEXITCODE -ne 0) {
        throw 'Could not enable guardian. Make sure acdf-daemon.exe is running.'
    }
    Start-Sleep -Milliseconds 750
    & $acdf guardian status
    exit $LASTEXITCODE
}

Write-Warning 'UNSAFE DIRECT MODE: only one PID is covered; fake-success SQLite writes can cause error 522 until the hooked writer exits.'

function Find-Frida {
    $c = Get-Command frida -ErrorAction SilentlyContinue
    if ($c) { return $c.Source }
    # pip --user Scripts
    $userScripts = @(
        (Join-Path $env:APPDATA 'Python\Python314\Scripts\frida.exe'),
        (Join-Path $env:APPDATA 'Python\Python313\Scripts\frida.exe'),
        (Join-Path $env:APPDATA 'Python\Python312\Scripts\frida.exe'),
        (Join-Path $env:LOCALAPPDATA 'Programs\Python\Python314\Scripts\frida.exe')
    )
    foreach ($s in $userScripts) {
        if (Test-Path -LiteralPath $s) { return $s }
    }
    Get-ChildItem -Path (Join-Path $env:APPDATA 'Python') -Filter 'frida.exe' -Recurse -ErrorAction SilentlyContinue |
        Select-Object -First 1 -ExpandProperty FullName
}

function Ensure-Frida {
    $f = Find-Frida
    if ($f) { return $f }
    Write-Host 'frida-tools not found. Installing for current user via pip...'
    $py = Get-Command py -ErrorAction SilentlyContinue
    if (-not $py) { $py = Get-Command python -ErrorAction SilentlyContinue }
    if (-not $py) { throw 'Need Python + pip: py -m pip install frida-tools' }
    & $py.Source -m pip install --user frida-tools
    $f = Find-Frida
    if (-not $f) {
        throw 'frida.exe not on PATH. Add %APPDATA%\Python\Python3xx\Scripts to PATH, or re-open terminal.'
    }
    return $f
}

function Get-CodexPids {
    $list = @()
    foreach ($p in Get-CimInstance Win32_Process -ErrorAction SilentlyContinue) {
        $n = $p.Name.ToLowerInvariant()
        if ($n -eq 'codex.exe' -or $n -eq 'codex') {
            $list += [pscustomobject]@{ Pid = $p.ProcessId; Name = $p.Name; Cmd = $p.CommandLine }
            continue
        }
        if ($n -eq 'node.exe' -or $n -eq 'node') {
            $c = [string]$p.CommandLine
            if ($c -match '@openai\\codex|codex\\bin\\codex|codex\.js') {
                $list += [pscustomobject]@{ Pid = $p.ProcessId; Name = $p.Name; Cmd = $c }
            }
        }
    }
    return $list
}

$frida = Ensure-Frida
Write-Host "Frida OK: $frida"

function Invoke-Frida([string[]]$FridaArgs) {
    & $frida @FridaArgs
}

if ($Spawn) {
    $codexJs = Join-Path $env:APPDATA 'npm\node_modules\@openai\codex\bin\codex.js'
    $node = (Get-Command node -ErrorAction SilentlyContinue).Source
    if (-not $node) { throw 'node not found' }
    if (-not (Test-Path $codexJs)) { throw "codex.js not found: $codexJs" }
    Write-Host "Spawn: node $codexJs $($SpawnArgs -join ' ')"
    Write-Host 'Silent-drop active on logs_* only. Ctrl+C detaches (Codex may keep running).'
    # frida -f node -- codex.js ...  is awkward; use attach after start
    $proc = Start-Process -FilePath $node -ArgumentList (@($codexJs) + $SpawnArgs) -PassThru -NoNewWindow
    Start-Sleep -Seconds 2
    Write-Host "Attach PID $($proc.Id)"
    Invoke-Frida @('-p', "$($proc.Id)", '-l', $scriptJs)
    exit $LASTEXITCODE
}

$targetPid = $PidOverride
if ($targetPid -le 0) {
    $deadline = (Get-Date).AddSeconds([Math]::Max(0, $WaitSec))
    $procs = @()
    while ($true) {
        $procs = @(Get-CodexPids)
        if ($procs.Count -gt 0) { break }
        if ((Get-Date) -ge $deadline) {
            throw "No Codex within ${WaitSec}s. Open Codex, or use -Spawn / -WaitSec 300"
        }
        Write-Host ("Waiting for Codex... {0}s left" -f [int]($deadline - (Get-Date)).TotalSeconds)
        Start-Sleep -Seconds 2
    }
    Write-Host 'Codex-like processes:'
    $procs | ForEach-Object { Write-Host ("  PID={0} {1}" -f $_.Pid, $_.Name) }
    $native = $procs | Where-Object { $_.Name -match '^codex' } | Select-Object -First 1
    $targetPid = if ($native) { $native.Pid } else { $procs[0].Pid }
}
Write-Host "Stats JSON: $env:LOCALAPPDATA\ACDF\silent-drop-stats.json"

Write-Host "Attaching Frida to PID $targetPid ..."
Write-Host 'Watch [acdf-drop] lines: TRACK / DROP / STATS'
Write-Host 'In another window: measure-logs.ps1 -Watch'
Write-Host 'Ctrl+C to detach.'
Invoke-Frida @('-p', "$targetPid", '-l', $scriptJs)
exit $LASTEXITCODE
