# DiskWatch 历史查询 (CLI)
# 用法:
#   pwsh -File query.ps1                         # 默认: 今日 + 按小时
#   pwsh -File query.ps1 -Range week -Bucket day
#   pwsh -File query.ps1 -Range all -Top 10

param(
    [ValidateSet('today','week','month','all')][string]$Range = 'today',
    [ValidateSet('minute','hour','day')][string]$Bucket = 'hour',
    [int]$Top = 10
)

$modPath = Join-Path $PSScriptRoot 'DiskWatch.psm1'
Import-Module $modPath -Force
$cfg = Init-DiskWatch

if (-not (Test-Path -LiteralPath $cfg.StatsPath) -or (Get-Item -LiteralPath $cfg.StatsPath).Length -eq 0) {
    Write-Host "尚未有统计记录. 请先以 PersistStats=$(~$cfg.PersistStats) 运行 DiskWatch-Run.ps1, 或在 GUI 中开启持久化."
    return
}

$since = switch ($Range) {
    'today' { (Get-Date).Date }
    'week'  { (Get-Date).AddDays(-7) }
    'month' { (Get-Date).AddDays(-30) }
    'all'   { [datetime]::MinValue }
}

$r = Read-Stats -Since $since -Bucket $Bucket

Write-Host ""
Write-Host "DiskWatch 历史: $Range / $Bucket  (since $($since.ToString('yyyy-MM-dd HH:mm')))"
Write-Host ""

if ($r) {
    Write-Host "---- 时段聚合 ----"
    $r.Buckets | Select-Object Bucket,
        @{N='W(MB/s)';E={[math]::Round($_.AvgWbps/1MB,2)}},
        @{N='R(MB/s)';E={[math]::Round($_.AvgRbps/1MB,2)}},
        @{N='IOPS';E={$_.AvgIops}}, Samples | Format-Table -AutoSize

    Write-Host "---- 进程累计 Top $Top (写盘) ----"
    $r.Procs | Select-Object -First $Top Name,
        @{N='W(MB)';E={$_.WriteMB}}, @{N='R(MB)';E={$_.ReadMB}} | Format-Table -AutoSize
} else {
    Write-Host "无记录"
}
