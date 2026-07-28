# ACDF one-click: logs store + login Ensure + PATH codex shim + shortcut rewrite.
# Called by GUI / Install.ps1. User should not need a manual doc for daily use.
#
#   pwsh -File tools\deploy-codex-protect.ps1              # full enable
#   pwsh -File tools\deploy-codex-protect.ps1 -Status
#   pwsh -File tools\deploy-codex-protect.ps1 -Undo
#
# Still wraps `codex` via PATH-first codex.cmd → codex-acdf.ps1 (Ensure + unlock).
# Naked npm codex without shim = reboot race / SSD wear possible.

[CmdletBinding()]
param(
    [switch]$Status,
    [switch]$Undo,
    [switch]$SkipRam,
    [switch]$SkipPath,
    [switch]$SkipShortcuts,
    [int]$SizeMB = 50,
    [int]$CapMB = 40
)

$ErrorActionPreference = 'Stop'
$root = Split-Path $PSScriptRoot -Parent
if (-not (Test-Path (Join-Path $root 'tools\codex-logs-ram.ps1'))) {
    $root = $PSScriptRoot  # tools-only layout fallback
}
$tools = Join-Path $root 'tools'
$ramScript = Join-Path $tools 'codex-logs-ram.ps1'
$launcher = Join-Path $tools 'codex-acdf.ps1'
$binDir = Join-Path $env:LOCALAPPDATA 'ACDF\bin'
$shimCmd = Join-Path $binDir 'codex.cmd'
$shimPs1 = Join-Path $binDir 'codex.ps1'
$cfgPath = Join-Path $env:LOCALAPPDATA 'ACDF\config.json'
$logPath = Join-Path $env:LOCALAPPDATA 'ACDF\deploy-codex-protect.log'

function Log([string]$m) {
    $line = "[{0}] {1}" -f (Get-Date -Format 'o'), $m
    Add-Content -LiteralPath $logPath -Value $line -Encoding utf8 -ErrorAction SilentlyContinue
    Write-Host $m
}

function Ensure-Parent([string]$path) {
    $d = Split-Path $path -Parent
    if ($d -and -not (Test-Path -LiteralPath $d)) {
        New-Item -ItemType Directory -Path $d -Force | Out-Null
    }
}

function Get-UserPath {
    [Environment]::GetEnvironmentVariable('Path', 'User')
}

function Set-UserPathPrepend([string]$dir) {
    $cur = Get-UserPath
    $parts = @($cur -split ';' | Where-Object { $_ -and $_.Trim() })
    $norm = $dir.TrimEnd('\')
    $parts = @($parts | Where-Object { $_.TrimEnd('\') -ne $norm })
    $new = (@($norm) + $parts) -join ';'
    [Environment]::SetEnvironmentVariable('Path', $new, 'User')
    # session
    $env:Path = $norm + ';' + $env:Path
    Log "PATH user prepend: $norm"
}

function Remove-UserPathDir([string]$dir) {
    $cur = Get-UserPath
    $norm = $dir.TrimEnd('\')
    $parts = @($cur -split ';' | Where-Object { $_ -and ($_.TrimEnd('\') -ne $norm) })
    [Environment]::SetEnvironmentVariable('Path', ($parts -join ';'), 'User')
    Log "PATH removed: $norm"
}

function Install-CodexShim {
    Ensure-Parent $shimCmd
    $launch = $launcher
    # codex.cmd for cmd.exe / Start-Process
    @"
@echo off
setlocal
REM ACDF shim: always Ensure+unlock via codex-acdf before real Codex
pwsh -NoProfile -ExecutionPolicy Bypass -File "$launch" -- %*
exit /b %ERRORLEVEL%
"@ | Set-Content -LiteralPath $shimCmd -Encoding ASCII

    @"
# ACDF PowerShell shim
& pwsh -NoProfile -ExecutionPolicy Bypass -File '$launch' @args
exit `$LASTEXITCODE
"@ | Set-Content -LiteralPath $shimPs1 -Encoding utf8

    Set-UserPathPrepend $binDir
    Log "Shim written: $shimCmd"
}

function Find-CodexShortcuts {
    $roots = @(
        [Environment]::GetFolderPath('Desktop'),
        [Environment]::GetFolderPath('StartMenu'),
        [Environment]::GetFolderPath('Programs'),
        (Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu'),
        (Join-Path $env:APPDATA 'Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar')
    ) | Where-Object { $_ -and (Test-Path $_) } | Select-Object -Unique

    $hits = @()
    foreach ($r in $roots) {
        try {
            $hits += Get-ChildItem -LiteralPath $r -Filter '*.lnk' -Recurse -ErrorAction SilentlyContinue |
                Where-Object {
                    $n = $_.Name.ToLowerInvariant()
                    $n -match 'codex' -or $n -match 'openai'
                }
        } catch {}
    }
    # also npm global may have no lnk — PATH covers CLI
    $hits | Sort-Object FullName -Unique
}

function Rewrite-Shortcut([string]$lnkPath) {
    $w = New-Object -ComObject WScript.Shell
    $s = $w.CreateShortcut($lnkPath)
    $oldTarget = $s.TargetPath
    $oldArgs = $s.Arguments
    # backup once
    $bak = $lnkPath + '.acdf-bak'
    if (-not (Test-Path -LiteralPath $bak)) {
        Copy-Item -LiteralPath $lnkPath -Destination $bak -Force
    }
    $pwsh = (Get-Command pwsh -ErrorAction SilentlyContinue).Source
    if (-not $pwsh) { $pwsh = 'pwsh.exe' }
    $s.TargetPath = $pwsh
    # keep original args if they look like codex args; else empty
    $extra = ''
    if ($oldArgs -and $oldArgs -notmatch 'codex-acdf') {
        $extra = $oldArgs
    }
    $s.Arguments = "-NoProfile -ExecutionPolicy Bypass -File `"$launcher`" -- $extra"
    $s.WorkingDirectory = if ($s.WorkingDirectory) { $s.WorkingDirectory } else { $env:USERPROFILE }
    $s.Description = "ACDF-wrapped Codex (was: $oldTarget)"
    $s.Save()
    Log "Shortcut rewritten: $lnkPath"
}

function Merge-Config([bool]$logsRam, [bool]$shim) {
    Ensure-Parent $cfgPath
    $obj = [ordered]@{}
    if (Test-Path -LiteralPath $cfgPath) {
        try {
            $old = Get-Content -LiteralPath $cfgPath -Raw -Encoding utf8 | ConvertFrom-Json
            foreach ($p in $old.PSObject.Properties) { $obj[$p.Name] = $p.Value }
        } catch {}
    }
    $obj['codex_logs_ram'] = $logsRam
    $obj['codex_path_shim'] = $shim
    $obj['codex_protect_deployed'] = (Get-Date).ToString('o')
    ($obj | ConvertTo-Json -Depth 6) | Set-Content -LiteralPath $cfgPath -Encoding utf8
}

function Show-Status {
    Write-Host '=== ACDF Codex protect status ===' -ForegroundColor Cyan
    Write-Host "shim: $(Test-Path $shimCmd)  $shimCmd"
    $up = Get-UserPath
    Write-Host "PATH has bin: $($up -like ("*" + $binDir + "*"))"
    $which = Get-Command codex -ErrorAction SilentlyContinue
    if ($which) {
        Write-Host "Get-Command codex => $($which.Source)"
    } else {
        Write-Host 'Get-Command codex => (none in this session — new shells pick User PATH)'
    }
    $task = Get-ScheduledTask -TaskName 'ACDF-CodexLogsRam' -ErrorAction SilentlyContinue
    Write-Host "task ACDF-CodexLogsRam: $(if ($task) { $task.State } else { 'missing' })"
    if (Test-Path $ramScript) {
        & pwsh -NoProfile -ExecutionPolicy Bypass -File $ramScript -Status
    }
    $lnks = Find-CodexShortcuts
    Write-Host "codex-ish shortcuts found: $($lnks.Count)"
    foreach ($l in $lnks | Select-Object -First 8) { Write-Host "  $($l.FullName)" }
}

function Deploy {
    Ensure-Parent $logPath
    Log '=== deploy start ==='
    if (-not (Test-Path $launcher)) { throw "missing launcher $launcher" }
    if (-not (Test-Path $ramScript)) { throw "missing $ramScript" }

    $ramOk = $false
    if (-not $SkipRam) {
        Log 'Enable logs RAM/store + startup Ensure...'
        $im = Get-Command imdisk -ErrorAction SilentlyContinue
        $osf = (Test-Path "${env:ProgramFiles}\OSFMount\OSFMount.com") -or
               (Test-Path "${env:ProgramFiles(x86)}\OSFMount\OSFMount.com")
        $args = @(
            '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $ramScript,
            '-Enable', '-InstallStartup', '-SizeMB', "$SizeMB", '-CapMB', "$CapMB"
        )
        if (-not $im -and -not $osf) {
            Log 'WARN: no ImDisk/OSFMount — Backend=Dir (logic OK, SSD wear remains until RAM disk installed)'
            $args += @('-Backend', 'Dir')
        }
        & pwsh @args
        if ($LASTEXITCODE -and $LASTEXITCODE -ne 0) {
            Log "WARN: codex-logs-ram exit $LASTEXITCODE"
        } else {
            $ramOk = $true
            Log 'logs store Enable OK'
        }
    }

    $shimOk = $false
    if (-not $SkipPath) {
        Install-CodexShim
        $shimOk = $true
    }

    $sc = 0
    if (-not $SkipShortcuts) {
        foreach ($l in (Find-CodexShortcuts)) {
            try {
                Rewrite-Shortcut $l.FullName
                $sc++
            } catch {
                Log "shortcut fail $($l.FullName): $($_.Exception.Message)"
            }
        }
        Log "shortcuts rewritten: $sc"
    }

    Merge-Config -logsRam $ramOk -shim $shimOk
    Log '=== deploy done ==='
    Write-Host ''
    Write-Host '部署完成。新开的终端里 `codex` 应命中 ACDF\bin\codex.cmd。' -ForegroundColor Green
    Write-Host '已有终端请重开，或: $env:Path = "' + $binDir + ';" + $env:Path'
    if (-not $im -and -not $osf) {
        Write-Host '建议安装真 RAM 盘以停 SSD 磨损: winget install PassMark.OSFMount' -ForegroundColor Yellow
        Write-Host '装完后再跑一次本脚本（会自动用 OSFMount）。'
    }
    Write-Host "日志: $logPath"
}

function Undo-Deploy {
    Log '=== undo ==='
    if (Test-Path $ramScript) {
        try { & pwsh -NoProfile -ExecutionPolicy Bypass -File $ramScript -UninstallStartup } catch {}
        try { & pwsh -NoProfile -ExecutionPolicy Bypass -File $ramScript -Disable } catch {}
    }
    Remove-UserPathDir $binDir
    Remove-Item -LiteralPath $shimCmd, $shimPs1 -Force -ErrorAction SilentlyContinue
    # restore shortcut backups
    foreach ($bak in (Get-ChildItem -Path $env:USERPROFILE, $env:APPDATA -Filter '*.lnk.acdf-bak' -Recurse -ErrorAction SilentlyContinue | Select-Object -First 50)) {
        $orig = $bak.FullName -replace '\.acdf-bak$', ''
        try {
            Copy-Item -LiteralPath $bak.FullName -Destination $orig -Force
            Remove-Item $bak.FullName -Force
            Log "restored $orig"
        } catch {}
    }
    Merge-Config -logsRam $false -shim $false
    Log '=== undo done ==='
}

if ($Status) { Show-Status; return }
if ($Undo) { Undo-Deploy; return }
Deploy
