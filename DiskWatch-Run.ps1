# ACDF (Anti Codex Disk Fxxk) 启动入口: 优先 Rust daemon, 回退 PS 监控
#   pwsh -File DiskWatch-Run.ps1
#   pwsh -File DiskWatch-Run.ps1 -NoPersist
#   pwsh -File DiskWatch-Run.ps1 -ForcePs

param(
    [switch]$NoPersist,
    [switch]$ForcePs
)

$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot
$rustDaemon = Join-Path $root 'rust\target\release\disk-watch-daemon.exe'
$rustDaemonDebug = Join-Path $root 'rust\target\debug\disk-watch-daemon.exe'
$daemon = $null
if (Test-Path -LiteralPath $rustDaemon) { $daemon = $rustDaemon }
elseif (Test-Path -LiteralPath $rustDaemonDebug) { $daemon = $rustDaemonDebug }

if (-not $ForcePs -and $daemon) {
    Write-Host "Starting ACDF Rust daemon: $daemon"
    if ($NoPersist) {
        Write-Host "(hint) PersistStats 请在 %LOCALAPPDATA%\ACDF\config.json 设置"
    }
    $p = Start-Process -FilePath $daemon -WorkingDirectory (Split-Path $daemon -Parent) -PassThru -WindowStyle Hidden
    Write-Host "disk-watch-daemon PID=$($p.Id)  IPC=127.0.0.1:17865"
    Write-Host "GUI: rust\target\release\disk-watch-gui.exe"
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
