# 写盘压测脚本
# 用法: pwsh -File test-write-storm.ps1 [-MbPerSec 8] [-Duration 30]

param(
    [int]$MbPerSec = 8,
    [int]$Duration = 30
)

$ErrorActionPreference = 'Stop'
$path = Join-Path $env:TEMP 'diskwatch-storm.bin'
$chunk = New-Object byte[] (1MB)
[System.Security.Cryptography.RandomNumberGenerator]::Create().GetBytes($chunk)

Write-Host "压测: 写 $MbPerSec MB/s 持续 $Duration s 到 $path"

$end = (Get-Date).AddSeconds($Duration)
$total = 0
try {
    $fs = [System.IO.File]::Open($path, [System.IO.FileMode]::Create, [System.IO.FileAccess]::Write, [System.IO.FileShare]::None)
    while ((Get-Date) -lt $end) {
        $tickStart = [System.Diagnostics.Stopwatch]::GetTimestamp()
        # 这一秒内写 $MbPerSec 次 1MB
        for ($i = 0; $i -lt $MbPerSec; $i++) {
            $fs.Write($chunk, 0, $chunk.Length)
            $total++
        }
        $fs.Flush($true)
        # 余下时间 sleep 到下一秒边界
        $tickEnd = [System.Diagnostics.Stopwatch]::GetTimestamp()
        $usedMs = [int](($tickEnd - $tickStart) / [System.Diagnostics.Stopwatch]::Frequency * 1000)
        $remainMs = 1000 - $usedMs
        if ($remainMs -gt 0) { Start-Sleep -Milliseconds $remainMs }
    }
} finally {
    if ($fs) { $fs.Close() }
    Start-Sleep -Seconds 1
    Remove-Item -LiteralPath $path -Force -ErrorAction SilentlyContinue
}
Write-Host ("完成: 写入 {0} MB" -f $total)
