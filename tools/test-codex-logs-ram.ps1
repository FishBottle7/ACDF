# Offline tests for codex-logs-ram (Backend=Dir, isolated CodexHome). No real Codex / no RAM driver required.
#   pwsh -File tools\test-codex-logs-ram.ps1

$ErrorActionPreference = 'Stop'
$ramScript = Join-Path $PSScriptRoot 'codex-logs-ram.ps1'
if (-not (Test-Path -LiteralPath $ramScript)) { throw "missing $ramScript" }

$pass = 0
$fail = 0
function Ok($msg) { $script:pass++; Write-Host "  PASS $msg" -ForegroundColor Green }
function Bad($msg) { $script:fail++; Write-Host "  FAIL $msg" -ForegroundColor Red }

$root = Join-Path $env:TEMP ("acdf-ram-test-" + [guid]::NewGuid().ToString('n'))
$codexHome = Join-Path $root 'codex-home'
$store = Join-Path $root 'store'
$backup = Join-Path $root 'backup'
New-Item -ItemType Directory -Path $codexHome, $store, $backup -Force | Out-Null

# isolate prefs so we don't clobber user install
$realLocal = $env:LOCALAPPDATA
$fakeLocal = Join-Path $root 'LocalAppData'
New-Item -ItemType Directory -Path (Join-Path $fakeLocal 'ACDF') -Force | Out-Null
$env:LOCALAPPDATA = $fakeLocal

try {
    Write-Host "=== test root $root ===" -ForegroundColor Cyan

    # seed fake logs
    $db = Join-Path $codexHome 'logs_2.sqlite'
    $wal = Join-Path $codexHome 'logs_2.sqlite-wal'
    [IO.File]::WriteAllBytes($db, [byte[]](1..100))
    [IO.File]::WriteAllBytes($wal, [byte[]](1..50))
    # must never touch
    'state' | Set-Content (Join-Path $codexHome 'state_5.sqlite') -Encoding utf8

    Write-Host '-- Enable Dir backend'
    # Dir is test-only (SSD); production deploy refuses Dir without -AllowDir
    & pwsh -NoProfile -ExecutionPolicy Bypass -File $ramScript `
        -Enable -Backend Dir -StoreRoot $store -CodexHome $codexHome -BackupRoot $backup `
        -SizeMB 50 -CapMB 40
    if ($LASTEXITCODE -and $LASTEXITCODE -ne 0) { throw "Enable exit $LASTEXITCODE" }

    $link = Get-Item -LiteralPath $db -Force
    if ($link.Attributes -band [IO.FileAttributes]::ReparsePoint) { Ok 'logs_2.sqlite is symlink' }
    else { Bad 'logs_2.sqlite not symlink' }

    $target = $link.Target
    if ($target -is [array]) { $target = $target[0] }
    if ($target -and (Test-Path -LiteralPath $target) -and $target.StartsWith($store, [StringComparison]::OrdinalIgnoreCase)) {
        Ok "link target under store: $target"
    } else { Bad "bad target: $target" }

    if (-not (Test-Path -LiteralPath (Join-Path $codexHome 'logs_2.sqlite-wal'))) {
        Ok 'wal dropped or not plain on codex home'
    } else {
        $w = Get-Item (Join-Path $codexHome 'logs_2.sqlite-wal') -Force
        if ($w.Attributes -band [IO.FileAttributes]::ReparsePoint) { Ok 'wal is link' }
        else { Bad 'wal still plain file on codex home' }
    }

    $state = Join-Path $codexHome 'state_5.sqlite'
    if ((Get-Content $state -Raw) -match 'state') { Ok 'state_5.sqlite untouched' }
    else { Bad 'state file damaged' }

    $prefs = Join-Path $env:LOCALAPPDATA 'ACDF\codex-logs-ram.json'
    if (Test-Path $prefs) { Ok 'prefs written' } else { Bad 'prefs missing' }
    if (Test-Path (Join-Path $codexHome '.acdf-logs-on-ram')) { Ok 'marker written' } else { Bad 'marker missing' }

    Write-Host '-- Simulate reboot: wipe store files, keep broken links, run Ensure'
    $ramLogs = Join-Path $store 'acdf-codex-logs'
    Get-ChildItem $ramLogs -Force -ErrorAction SilentlyContinue | Remove-Item -Force -Recurse -ErrorAction SilentlyContinue
    # remove dir content but keep structure optional
    if (Test-Path $ramLogs) { Remove-Item $ramLogs -Recurse -Force }
    & pwsh -NoProfile -ExecutionPolicy Bypass -File $ramScript `
        -Ensure -Backend Dir -StoreRoot $store -CodexHome $codexHome -SizeMB 50 -CapMB 40
    if ($LASTEXITCODE -and $LASTEXITCODE -ne 0) { throw "Ensure exit $LASTEXITCODE" }

    $link2 = Get-Item -LiteralPath $db -Force
    $t2 = $link2.Target; if ($t2 -is [array]) { $t2 = $t2[0] }
    if ($link2.Attributes -band [IO.FileAttributes]::ReparsePoint -and (Test-Path -LiteralPath $t2)) {
        Ok 'Ensure recreated target + link'
    } else { Bad 'Ensure failed to fix link/target' }

    Write-Host '-- Ring trim: grow past CapMB'
    $big = Join-Path $ramLogs 'logs_2.sqlite'
    New-Item -ItemType Directory -Path $ramLogs -Force | Out-Null
    # 45 MB empty-ish file
    $fs = [IO.File]::Open($big, 'Create', 'Write')
    $fs.SetLength(45MB)
    $fs.Close()
    & pwsh -NoProfile -ExecutionPolicy Bypass -File $ramScript `
        -RingOnce -Backend Dir -StoreRoot $store -CodexHome $codexHome -CapMB 40 -SizeMB 50
    $after = (Get-Item $big -Force).Length
    if ($after -lt 1MB) { Ok "ring wiped big db ($after bytes)" }
    else { Bad "ring did not shrink ($after bytes)" }

    Write-Host '-- Disable without CopyBack'
    & pwsh -NoProfile -ExecutionPolicy Bypass -File $ramScript `
        -Disable -Backend Dir -StoreRoot $store -CodexHome $codexHome
    if (Test-Path $db) {
        $x = Get-Item $db -Force
        if ($x.Attributes -band [IO.FileAttributes]::ReparsePoint) { Bad 'link still present after Disable' }
        else { Ok 'plain or restored path after Disable' }
    } else {
        Ok 'link removed (no copyback)'
    }
    if ((Get-Content $state -Raw) -match 'state') { Ok 'state still ok after Disable' }
    else { Bad 'state broken after Disable' }

    Write-Host '-- Re-Enable + InstallStartup (task register)'
    [IO.File]::WriteAllBytes((Join-Path $codexHome 'logs_2.sqlite'), [byte[]](1..20))
    & pwsh -NoProfile -ExecutionPolicy Bypass -File $ramScript `
        -Enable -InstallStartup -Backend Dir -StoreRoot $store -CodexHome $codexHome -BackupRoot $backup `
        -SizeMB 50 -CapMB 40
    $task = Get-ScheduledTask -TaskName 'ACDF-CodexLogsRam' -ErrorAction SilentlyContinue
    if ($task) { Ok "startup task present ($($task.State))" }
    else { Bad 'startup task missing' }

    & pwsh -NoProfile -ExecutionPolicy Bypass -File $ramScript -UninstallStartup
    $task2 = Get-ScheduledTask -TaskName 'ACDF-CodexLogsRam' -ErrorAction SilentlyContinue
    if (-not $task2) { Ok 'startup task removed' } else { Bad 'startup task still there' }

    # cleanup enable artifacts on fake home
    & pwsh -NoProfile -ExecutionPolicy Bypass -File $ramScript `
        -Disable -Backend Dir -StoreRoot $store -CodexHome $codexHome -ErrorAction SilentlyContinue
}
catch {
    Bad $_.Exception.Message
    Write-Host $_.ScriptStackTrace -ForegroundColor DarkRed
}
finally {
    $env:LOCALAPPDATA = $realLocal
    # best-effort remove test task if left
    Unregister-ScheduledTask -TaskName 'ACDF-CodexLogsRam' -Confirm:$false -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath $root -Recurse -Force -ErrorAction SilentlyContinue
}

Write-Host ""
Write-Host "Result: $pass passed, $fail failed" -ForegroundColor $(if ($fail) { 'Red' } else { 'Green' })
if ($fail) { exit 1 } else { exit 0 }
