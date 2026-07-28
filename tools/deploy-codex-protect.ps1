# ACDF one-click: REAL RAM disk for logs_* only + login Ensure + PATH codex shim.
# Default: install OSFMount via winget if missing, create 50MB RAM volume, link logs_*.
# Dir backend is TEST-ONLY (-AllowDir). Without RAM, deploy FAILS (no fake "success" on SSD).
#
#   pwsh -File tools\deploy-codex-protect.ps1
#   pwsh -File tools\deploy-codex-protect.ps1 -Status
#   pwsh -File tools\deploy-codex-protect.ps1 -Undo

[CmdletBinding()]
param(
    [switch]$Status,
    [switch]$Undo,
    [switch]$SkipRam,
    [switch]$SkipPath,
    [switch]$SkipShortcuts,
    [switch]$SkipWingetInstall,
    [switch]$AllowDir,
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

function Test-OsfMount {
    @(
        "${env:ProgramFiles}\OSFMount\OSFMount.com",
        "${env:ProgramFiles(x86)}\OSFMount\OSFMount.com"
    ) | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
}

function Test-ImDisk {
    return [bool](Get-Command imdisk -ErrorAction SilentlyContinue)
}

function Install-RamDiskTool {
    if ((Test-OsfMount) -or (Test-ImDisk)) {
        Log 'RAM disk tool already present'
        return $true
    }
    if ($SkipWingetInstall) {
        Log 'ERROR: no OSFMount/ImDisk and -SkipWingetInstall'
        return $false
    }
    $winget = Get-Command winget -ErrorAction SilentlyContinue
    if (-not $winget) {
        Log 'ERROR: winget missing — install OSFMount manually: https://www.osforensics.com/osfmount.html'
        return $false
    }
    Log 'Installing PassMark OSFMount via winget (real RAM disk; may need Admin / UAC)...'
    # accept agreements non-interactively where possible
    & winget install --id PassMark.OSFMount -e --accept-package-agreements --accept-source-agreements --disable-interactivity 2>&1 |
        ForEach-Object { Log "winget: $_" }
    Start-Sleep -Seconds 2
    if (Test-OsfMount) {
        Log 'OSFMount installed OK'
        return $true
    }
    # refresh PATH for this process
    $env:Path = [Environment]::GetEnvironmentVariable('Path', 'Machine') + ';' +
                [Environment]::GetEnvironmentVariable('Path', 'User')
    if (Test-OsfMount) {
        Log 'OSFMount installed OK (after PATH refresh)'
        return $true
    }
    Log 'ERROR: OSFMount still not found after winget. Reboot or install as Admin, then redeploy.'
    return $false
}

function Resolve-RamBackend {
    if (Test-OsfMount) { return 'OSFMount' }
    if (Test-ImDisk) { return 'ImDisk' }
    return $null
}

function Deploy {
    Ensure-Parent $logPath
    Log '=== deploy start ==='
    if (-not (Test-Path $launcher)) { throw "missing launcher $launcher" }
    if (-not (Test-Path $ramScript)) { throw "missing $ramScript" }

    $ramOk = $false
    if (-not $SkipRam) {
        if (-not (Install-RamDiskTool)) {
            if ($AllowDir) {
                Log 'WARN: -AllowDir forced — logs still hit SSD (test only)'
            } else {
                throw '需要真内存盘。请允许安装 OSFMount，或以管理员重试。Dir 后端已禁用（对 TBW 无意义）。'
            }
        }
        $backend = Resolve-RamBackend
        if (-not $backend) {
            if ($AllowDir) { $backend = 'Dir' }
            else { throw 'No RAM disk backend after install attempt.' }
        }
        Log "Enable logs on REAL backend=$backend SizeMB=$SizeMB ..."
        $args = @(
            '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $ramScript,
            '-Enable', '-InstallStartup',
            '-Backend', $backend,
            '-SizeMB', "$SizeMB", '-CapMB', "$CapMB"
        )
        & pwsh @args
        if ($LASTEXITCODE -and $LASTEXITCODE -ne 0) {
            throw "codex-logs-ram failed exit $LASTEXITCODE — often need Admin to create RAM volume"
        }
        $ramOk = ($backend -ne 'Dir')
        Log "logs Enable OK backend=$backend ramOk=$ramOk"
        if ($backend -eq 'Dir') {
            Log 'WARN: Dir backend — SSD still wears'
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
    if ($ramOk) {
        Write-Host '真内存盘已挂 logs_*：主 SSD 上这笔擦写应接近 0。' -ForegroundColor Green
    } else {
        Write-Host '警告：未使用真 RAM（仅 shim 或 Dir）— 对寿命帮助有限。' -ForegroundColor Yellow
    }
    Write-Host '新开终端里 codex 应命中 ACDF\bin\codex.cmd'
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
    # restore shortcut backups (shallow roots only — full USERPROFILE recurse is too slow)
    $bakRoots = @(
        [Environment]::GetFolderPath('Desktop'),
        [Environment]::GetFolderPath('StartMenu'),
        [Environment]::GetFolderPath('Programs'),
        (Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu'),
        (Join-Path $env:APPDATA 'Microsoft\Internet Explorer\Quick Launch\User Pinned\TaskBar')
    ) | Where-Object { $_ -and (Test-Path $_) }
    foreach ($root in $bakRoots) {
        Get-ChildItem -LiteralPath $root -Filter '*.lnk.acdf-bak' -Recurse -ErrorAction SilentlyContinue |
            Select-Object -First 30 |
            ForEach-Object {
                $orig = $_.FullName -replace '\.acdf-bak$', ''
                try {
                    Copy-Item -LiteralPath $_.FullName -Destination $orig -Force
                    Remove-Item $_.FullName -Force
                    Log "restored $orig"
                } catch {}
            }
    }
    Merge-Config -logsRam $false -shim $false
    Log '=== undo done ==='
}

if ($Status) { Show-Status; return }
if ($Undo) { Undo-Deploy; return }
Deploy
