# ACDF one-click: REAL RAM disk for logs_* only + login Ensure + PATH codex shim.
# Default: install OSFMount via winget if missing, create 256MB RAM volume, link logs_*.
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
    # Already elevated (internal); do not re-prompt UAC
    [switch]$Elevated,
    [int]$SizeMB = 512,
    [int]$CapMB = 400
)

try {
    if (Get-Variable PSStyle -ErrorAction SilentlyContinue) {
        $PSStyle.OutputRendering = 'PlainText'
    }
} catch {}
$env:NO_COLOR = '1'
try {
    [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new()
    $OutputEncoding = [Console]::OutputEncoding
} catch {}

$ErrorActionPreference = 'Stop'

function Test-IsAdmin {
    $id = [Security.Principal.WindowsIdentity]::GetCurrent()
    $p = [Security.Principal.WindowsPrincipal]::new($id)
    return $p.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

# Self-elevate once for RAM disk (nested UAC from helper often fails silently)
if (-not $Status -and -not $Elevated -and -not $SkipRam -and -not $AllowDir -and -not (Test-IsAdmin)) {
    $self = if ($PSCommandPath) { $PSCommandPath } else { $MyInvocation.MyCommand.Path }
    $argList = @(
        '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $self, '-Elevated'
    )
    if ($Undo) { $argList += '-Undo' }
    if ($SkipPath) { $argList += '-SkipPath' }
    if ($SkipShortcuts) { $argList += '-SkipShortcuts' }
    if ($SkipWingetInstall) { $argList += '-SkipWingetInstall' }
    if ($AllowDir) { $argList += '-AllowDir' }
    $argList += @('-SizeMB', "$SizeMB", '-CapMB', "$CapMB")
    $outLog = Join-Path $env:TEMP ("acdf-deploy-elev-" + [guid]::NewGuid().ToString('n') + ".log")
    $codeFile = Join-Path $env:TEMP ("acdf-deploy-elev-" + [guid]::NewGuid().ToString('n') + ".code")
    # Wrapper so we always capture exit code + output even if child is elevated
    $wrap = Join-Path $env:TEMP ("acdf-deploy-elev-" + [guid]::NewGuid().ToString('n') + ".ps1")
    $argLine = ($argList | ForEach-Object {
        if ($_ -match '\s') { '"{0}"' -f ($_ -replace '"', '`"') } else { $_ }
    }) -join ' '
    @"
`$ErrorActionPreference = 'Continue'
try {
  & pwsh $argLine *>&1 | Tee-Object -FilePath '$($outLog.Replace("'","''"))'
  `$c = if (`$LASTEXITCODE) { [int]`$LASTEXITCODE } else { 0 }
} catch {
  `$_ | Out-File '$($outLog.Replace("'","''"))' -Append -Encoding utf8
  `$c = 1
}
Set-Content -LiteralPath '$($codeFile.Replace("'","''"))' -Value `$c -Encoding ascii
"@ | Set-Content -LiteralPath $wrap -Encoding utf8
    Write-Host 'UAC: 需要管理员权限创建 OSFMount 内存盘，请点「是」...'
    try {
        $p = Start-Process -FilePath 'pwsh.exe' -ArgumentList @(
            '-NoProfile', '-ExecutionPolicy', 'Bypass', '-File', $wrap
        ) -Verb RunAs -Wait -PassThru
        $code = 1
        if (Test-Path -LiteralPath $codeFile) {
            $code = [int]((Get-Content -LiteralPath $codeFile -Raw).Trim())
        } elseif ($p -and $null -ne $p.ExitCode) {
            $code = [int]$p.ExitCode
        }
        if (Test-Path -LiteralPath $outLog) {
            Get-Content -LiteralPath $outLog -ErrorAction SilentlyContinue | ForEach-Object { Write-Host $_ }
        }
        if ($code -ne 0) {
            Write-Host "Elevated deploy failed (exit $code). If you clicked No on UAC, click Yes next time."
        }
        exit $code
    } finally {
        Remove-Item -LiteralPath $wrap, $codeFile, $outLog -Force -ErrorAction SilentlyContinue
    }
}

$root = Split-Path $PSScriptRoot -Parent
$tools = Join-Path $root 'tools'
# Layouts:
#   DiskWatch/tools/*.ps1
#   release/tools/*.ps1
#   release/*.ps1 (flat)
if (-not (Test-Path (Join-Path $tools 'codex-logs-ram.ps1'))) {
    if (Test-Path (Join-Path $PSScriptRoot 'codex-logs-ram.ps1')) {
        $tools = $PSScriptRoot
        $root = $PSScriptRoot
    } elseif (Test-Path (Join-Path $root 'codex-logs-ram.ps1')) {
        $tools = $root
    }
}
$ramScript = Join-Path $tools 'codex-logs-ram.ps1'
$launcher = Join-Path $tools 'codex-acdf.ps1'
if (-not (Test-Path $launcher)) {
    $launcher = Join-Path $PSScriptRoot 'codex-acdf.ps1'
}
$binDir = Join-Path $env:LOCALAPPDATA 'ACDF\bin'
$shimCmd = Join-Path $binDir 'codex.cmd'
$shimPs1 = Join-Path $binDir 'codex.ps1'
$cfgPath = Join-Path $env:LOCALAPPDATA 'ACDF\config.json'
$logPath = Join-Path $env:LOCALAPPDATA 'ACDF\deploy-codex-protect.log'

function Log([string]$m) {
    # strip VT/ANSI so GUI does not show garbled [31;1m...
    $clean = [regex]::Replace([string]$m, '\x1B\[[0-9;]*[A-Za-z]', '')
    $clean = [regex]::Replace($clean, '\[[\d;]*m', '')
    $line = "[{0}] {1}" -f (Get-Date -Format 'o'), $clean
    Add-Content -LiteralPath $logPath -Value $line -Encoding utf8 -ErrorAction SilentlyContinue
    Write-Host $clean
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
        if ($SizeMB -lt 512 -and $backend -eq 'OSFMount') {
            Log "SizeMB=$SizeMB raised to 512 for OSFMount format reliability"
            $SizeMB = 512
            if ($CapMB -ge $SizeMB) { $CapMB = 400 }
        }
        Log "Admin=$(Test-IsAdmin) Enable backend=$backend SizeMB=$SizeMB ..."
        # Already elevated at deploy level when needed — ram script should not nest UAC again
        $out = & pwsh -NoProfile -ExecutionPolicy Bypass -File $ramScript `
            -Enable -InstallStartup -Backend $backend -SizeMB $SizeMB -CapMB $CapMB 2>&1 |
            ForEach-Object { "$_" }
        $out | ForEach-Object { Log $_ }
        if ($LASTEXITCODE -and $LASTEXITCODE -ne 0) {
            $detail = Join-Path $env:LOCALAPPDATA 'ACDF\osf-mount-detail.log'
            $extra = ''
            if (Test-Path $detail) {
                $extra = "`n--- osf-mount-detail.log ---`n" + ((Get-Content $detail -Raw))
            }
            throw ("RAM disk setup failed (exit {0}).{1}`n{2}" -f $LASTEXITCODE, $extra, (($out | Select-Object -Last 15) -join "`n"))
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
        try { & pwsh -NoProfile -ExecutionPolicy Bypass -File $ramScript -Disable -CopyBack } catch {}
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
