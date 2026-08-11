# ACDF 启动入口: 优先 Rust daemon
#   pwsh -File ACDF-Run.ps1
#   pwsh -File ACDF-Run.ps1 -NoPersist
#   pwsh -File ACDF-Run.ps1 -ForcePs

param(
    [switch]$NoPersist,
    [switch]$ForcePs
)

$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot

# ETW-enabled installs must start the already-authorized Highest task. Starting
# a normal-user daemon here first would win the global mutex and make the ETW
# task fail with access denied after a restart.
$cfgPath = Join-Path $env:LOCALAPPDATA 'ACDF\config.json'
if ($NoPersist) {
    try {
        $cfgDir = Split-Path $cfgPath -Parent
        if (-not (Test-Path -LiteralPath $cfgDir)) {
            New-Item -ItemType Directory -Path $cfgDir -Force | Out-Null
        }
        if (Test-Path -LiteralPath $cfgPath) {
            $cfgForPersist = Get-Content -LiteralPath $cfgPath -Raw -Encoding UTF8 | ConvertFrom-Json
        } else {
            $cfgForPersist = [pscustomobject]@{}
        }
        if ($cfgForPersist.PSObject.Properties['persist_stats']) {
            $cfgForPersist.persist_stats = $false
        } else {
            $cfgForPersist | Add-Member -NotePropertyName persist_stats -NotePropertyValue $false
        }
        $cfgForPersist | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath $cfgPath -Encoding UTF8
    } catch {
        Write-Warning "无法应用 -NoPersist: $($_.Exception.Message)"
        exit 1
    }
}
if (-not $ForcePs -and (Test-Path -LiteralPath $cfgPath)) {
    try {
        $cfg = Get-Content -LiteralPath $cfgPath -Raw -Encoding UTF8 | ConvertFrom-Json
        if ([bool]$cfg.etw_disk) {
            $run = Start-Process -FilePath 'schtasks.exe' -ArgumentList @('/Run', '/TN', 'ACDF-Monitor') `
                -WindowStyle Hidden -PassThru -Wait
            if ($run.ExitCode -eq 0) {
                Write-Host 'ETW enabled: requested ACDF-Monitor highest task.'
                exit 0
            }
            Write-Warning "ACDF-Monitor task could not be started (exit $($run.ExitCode)); not starting a limited daemon."
            exit 1
        }
    } catch {
        Write-Warning "读取 ETW 配置失败: $($_.Exception.Message)"
    }
}

function Find-AcdfDaemon {
    foreach ($rel in @(
        'rust\target\release\acdf-daemon.exe',
        'rust\target\debug\acdf-daemon.exe',
        'rust\target\release\disk-watch-daemon.exe',
        'rust\target\debug\disk-watch-daemon.exe'
    )) {
        $p = Join-Path $root $rel
        if (Test-Path -LiteralPath $p) { return $p }
    }
    return $null
}

$daemon = Find-AcdfDaemon
if (-not $ForcePs -and $daemon) {
    Write-Host "Starting ACDF daemon: $daemon"
    $p = Start-Process -FilePath $daemon -WorkingDirectory (Split-Path $daemon -Parent) -PassThru -WindowStyle Hidden
    Write-Host "acdf-daemon PID=$($p.Id)  IPC=127.0.0.1:17865"
    Write-Host "GUI: rust\target\release\acdf-gui.exe"
    try { Wait-Process -Id $p.Id } catch {}
    exit 0
}

Write-Host "Rust daemon not found or -ForcePs; using PowerShell monitor"
Write-Host "Build: cd rust; cargo build -p disk-watch-daemon -p disk-watch-gui --release"

$modPath = Join-Path $root 'DiskWatch.psm1'
Import-Module $modPath -Force
$user = @{}
if ($NoPersist) { $user['PersistStats'] = $false }
$cfg = Init-DiskWatch -UserConfig $user
Write-Host "PS monitor DataDir=$($cfg.DataDir) PersistStats=$($cfg.PersistStats)"
Start-DiskWatch
