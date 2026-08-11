# Measure ~/.codex logs_* allocated file size. Size alone does not prove whether
# the ACDF trigger is dropping new rows; SQLite/WAL files may retain allocation.
#   pwsh -File tools\exp-write-hook\measure-logs.ps1
#   pwsh -File tools\exp-write-hook\measure-logs.ps1 -Watch -Seconds 5

[CmdletBinding()]
param(
    [switch]$Watch,
    [int]$Seconds = 5,
    [string]$CodexHome = $(Join-Path $env:USERPROFILE '.codex')
)

function Get-LogsSnapshot {
    $files = @(Get-ChildItem -LiteralPath $CodexHome -Force -ErrorAction SilentlyContinue |
        Where-Object {
            -not $_.PSIsContainer -and (
                $_.Name -like 'logs_*.sqlite' -or
                $_.Name -like 'logs_*.sqlite-wal' -or
                $_.Name -like 'logs_*.sqlite-shm'
            )
        })
    $sum = [int64]($files | Measure-Object Length -Sum).Sum
    [pscustomobject]@{
        Time    = Get-Date
        TotalMB = [math]::Round($sum / 1MB, 3)
        Files   = @($files | ForEach-Object {
            '{0}={1:N2}MB' -f $_.Name, ($_.Length / 1MB)
        })
    }
}

$s0 = Get-LogsSnapshot
Write-Host ("[{0}] logs total {1} MB  {2}" -f $s0.Time.ToString('HH:mm:ss'), $s0.TotalMB, ($s0.Files -join ', '))

if (-not $Watch) { return }

$prev = $s0
while ($true) {
    Start-Sleep -Seconds $Seconds
    $s = Get-LogsSnapshot
    $delta = $s.TotalMB - $prev.TotalMB
    $sign = if ($delta -ge 0) { '+' } else { '' }
    Write-Host ("[{0}] logs total {1} MB  ({2}{3:N3} MB / {4}s)  {5}" -f `
        $s.Time.ToString('HH:mm:ss'), $s.TotalMB, $sign, $delta, $Seconds, ($s.Files -join ', '))
    $prev = $s
}
