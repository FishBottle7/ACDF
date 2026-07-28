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
    if ($NoPersist) {
        Write-Host "(hint) PersistStats 请在 %LOCALAPPDATA%\ACDF\config.json 设置"
    }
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
