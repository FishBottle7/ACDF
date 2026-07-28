# ACDF: Codex logs_* on small store (RAM disk preferred) → SSD TBW from logs ≈ 0.
# Never touches state_*/goals_*/memories_*.
#
# Defaults: SizeMB=50, CapMB=40 (ring wipe). History disposable.
#
# Setup once:
#   .\codex-logs-ram.ps1 -Enable -InstallStartup
# Reboot / login (automatic):
#   scheduled task → -Ensure   (recreate disk + empty log links)
# Launcher also calls -Ensure before codex start.
#
# Backends:
#   Auto     — ImDisk / OSFMount if present, else Dir (see note)
#   ImDisk / OSFMount — real RAM disk (zero NAND for logs)
#   Dir      — folder store (for tests; still on SSD unless StoreRoot is RAM)
#
#   -Status -Enable -Disable -Ensure -Watch -RingOnce
#   -InstallStartup -UninstallStartup -TryCreateRamDisk
#   -Backend Auto|ImDisk|OSFMount|Dir  -StoreRoot <path>  -Drive R
#
# Symlinks: Developer Mode or Admin. Close Codex before -Enable/-Disable.

[CmdletBinding()]
param(
    [switch]$Status,
    [switch]$Enable,
    [switch]$Disable,
    [switch]$Ensure,
    [switch]$TryCreateRamDisk,
    [switch]$Watch,
    [switch]$RingOnce,
    [switch]$CopyBack,
    [switch]$InstallStartup,
    [switch]$UninstallStartup,
    [ValidateSet('Auto', 'ImDisk', 'OSFMount', 'Dir')]
    [string]$Backend = 'Auto',
    [char]$Drive = 'R',
    [int]$SizeMB = 50,
    [int]$CapMB = 40,
    [int]$WatchSec = 5,
    [string]$StoreRoot = '',
    [string]$CodexHome = $(Join-Path $env:USERPROFILE '.codex'),
    [string]$BackupRoot = $(Join-Path $env:LOCALAPPDATA 'ACDF\codex-backup')
)

$ErrorActionPreference = 'Stop'
$script:SelfPath = if ($PSCommandPath) { $PSCommandPath } else { $MyInvocation.MyCommand.Path }
$prefsPath = Join-Path $env:LOCALAPPDATA 'ACDF\codex-logs-ram.json'
$taskName = 'ACDF-CodexLogsRam'
$defaultDirStore = Join-Path $env:LOCALAPPDATA 'ACDF\logs-ram-store'

function Read-RamPrefs {
    $p = [ordered]@{
        Drive     = $Drive
        SizeMB    = $SizeMB
        CapMB     = $CapMB
        CodexHome = $CodexHome
        Backend   = $Backend
        StoreRoot = $StoreRoot
    }
    if (-not (Test-Path -LiteralPath $prefsPath)) { return $p }
    try {
        $j = Get-Content -LiteralPath $prefsPath -Raw -Encoding utf8 | ConvertFrom-Json
        if ($j.Drive) { $p.Drive = [char]([string]$j.Drive)[0] }
        if ($j.SizeMB) { $p.SizeMB = [int]$j.SizeMB }
        if ($j.CapMB) { $p.CapMB = [int]$j.CapMB }
        if ($j.CodexHome) { $p.CodexHome = [string]$j.CodexHome }
        if ($j.Backend) { $p.Backend = [string]$j.Backend }
        if ($j.StoreRoot) { $p.StoreRoot = [string]$j.StoreRoot }
    } catch {}
    return $p
}

$loadPrefs = $Ensure -or $InstallStartup -or $UninstallStartup -or $Watch -or $RingOnce -or $Disable
if ($loadPrefs -or ((Test-Path -LiteralPath $prefsPath) -and -not $Enable -and -not $Status -and -not $TryCreateRamDisk)) {
    $saved = Read-RamPrefs
    if (-not $PSBoundParameters.ContainsKey('Drive')) { $Drive = $saved.Drive }
    if (-not $PSBoundParameters.ContainsKey('SizeMB')) { $SizeMB = $saved.SizeMB }
    if (-not $PSBoundParameters.ContainsKey('CapMB')) { $CapMB = $saved.CapMB }
    if (-not $PSBoundParameters.ContainsKey('CodexHome') -and $saved.CodexHome) { $CodexHome = $saved.CodexHome }
    if (-not $PSBoundParameters.ContainsKey('Backend') -and $saved.Backend) { $Backend = $saved.Backend }
    if (-not $PSBoundParameters.ContainsKey('StoreRoot') -and $saved.StoreRoot) { $StoreRoot = $saved.StoreRoot }
}

if ($CapMB -ge $SizeMB) { $CapMB = [Math]::Max(8, $SizeMB - 8) }
$marker = Join-Path $CodexHome '.acdf-logs-on-ram'
$driveRoot = ('{0}:\' -f $Drive)

function Resolve-EffectiveBackend {
    if ($Backend -eq 'Dir') { return 'Dir' }
    if ($Backend -eq 'ImDisk' -or $Backend -eq 'OSFMount') { return $Backend }
    # Auto: real RAM only — never silently fall back to Dir (SSD wear)
    $osf = @(
        "${env:ProgramFiles}\OSFMount\OSFMount.com",
        "${env:ProgramFiles(x86)}\OSFMount\OSFMount.com"
    ) | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
    if ($osf) { return 'OSFMount' }
    if (Get-Command imdisk -ErrorAction SilentlyContinue) { return 'ImDisk' }
    throw 'No RAM disk tool (OSFMount/ImDisk). Run deploy-codex-protect.ps1 to winget-install OSFMount, or pass -Backend Dir for tests only.'
}

function Get-RamLogsDir {
    param([string]$EffBackend)
    if ($EffBackend -eq 'Dir') {
        $root = if ($StoreRoot) { $StoreRoot } else { $defaultDirStore }
        return (Join-Path $root 'acdf-codex-logs')
    }
    return ('{0}:\acdf-codex-logs' -f $Drive)
}

function Save-RamPrefs {
    param([string]$EffBackend, [string]$RamDir)
    $dir = Split-Path $prefsPath -Parent
    if (-not (Test-Path -LiteralPath $dir)) { New-Item -ItemType Directory -Path $dir -Force | Out-Null }
    $sr = if ($EffBackend -eq 'Dir') {
        if ($StoreRoot) { $StoreRoot } else { $defaultDirStore }
    } else { $StoreRoot }
    [ordered]@{
        Drive     = "$Drive"
        SizeMB    = $SizeMB
        CapMB     = $CapMB
        CodexHome = $CodexHome
        Backend   = $EffBackend
        StoreRoot = $sr
        ramDir    = $RamDir
        updated   = (Get-Date).ToString('o')
        auto      = $true
    } | ConvertTo-Json | Set-Content -LiteralPath $prefsPath -Encoding utf8
}

function Write-Marker([string]$EffBackend, [string]$RamDir, [string]$Backup = '') {
    Set-Content -LiteralPath $marker -Value @"
drive=$Drive
backend=$EffBackend
ramDir=$RamDir
sizeMB=$SizeMB
capMB=$CapMB
enabled=$(Get-Date -Format o)
backup=$Backup
"@ -Encoding utf8
}

function New-FileSymlink([string]$Link, [string]$Target) {
    if (Test-Path -LiteralPath $Link) {
        $item = Get-Item -LiteralPath $Link -Force
        if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
            Remove-Item -LiteralPath $Link -Force
        } elseif ($item.PSIsContainer) {
            Remove-Item -LiteralPath $Link -Recurse -Force
        } else {
            Remove-Item -LiteralPath $Link -Force
        }
    }
    try {
        New-Item -ItemType SymbolicLink -Path $Link -Target $Target -Force | Out-Null
    } catch {
        $null = cmd /c "mklink `"$Link`" `"$Target`""
        if (-not (Test-Path -LiteralPath $Link)) {
            throw "Symlink failed: $Link -> $Target (enable Developer Mode or run Admin). $_"
        }
    }
}

function Get-LogFiles([string]$Dir) {
    if (-not (Test-Path -LiteralPath $Dir)) { return @() }
    @(Get-ChildItem -LiteralPath $Dir -Force -ErrorAction SilentlyContinue |
        Where-Object {
            -not $_.PSIsContainer -and (
                $_.Name -like 'logs_*.sqlite' -or
                $_.Name -like 'logs_*.sqlite-wal' -or
                $_.Name -like 'logs_*.sqlite-shm'
            )
        })
}

function Get-LogsTotalBytes([string]$Dir) {
    $files = Get-LogFiles $Dir
    if (-not $files) { return [int64]0 }
    [int64]($files | Measure-Object Length -Sum).Sum
}

function Test-CodexRunning {
    try {
        foreach ($p in (Get-CimInstance Win32_Process -ErrorAction Stop)) {
            $n = $p.Name.ToLowerInvariant()
            if ($n -eq 'codex.exe' -or $n -eq 'codex') { return $true }
            if ($n -eq 'node.exe' -or $n -eq 'node') {
                $c = [string]$p.CommandLine
                if ($c -match '@openai\\codex|codex\\bin\\codex|codex\.js') { return $true }
            }
        }
    } catch {}
    return $false
}

function Get-LinkTarget([string]$Path) {
    if (-not (Test-Path -LiteralPath $Path)) { return $null }
    $item = Get-Item -LiteralPath $Path -Force
    if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) {
        try {
            $t = $item.Target
            if ($t -is [array]) { return [string]$t[0] }
            return [string]$t
        } catch { return '(reparse)' }
    }
    return $null
}

function New-EmptySqliteFile([string]$Path) {
    $parent = Split-Path $Path -Parent
    if ($parent -and -not (Test-Path -LiteralPath $parent)) {
        New-Item -ItemType Directory -Path $parent -Force | Out-Null
    }
    [IO.File]::WriteAllBytes($Path, [byte[]]@())
}

function Test-StoreReady([string]$EffBackend) {
    if ($EffBackend -eq 'Dir') {
        $root = if ($StoreRoot) { $StoreRoot } else { $defaultDirStore }
        return (Test-Path -LiteralPath $root)
    }
    return (Test-Path -LiteralPath $driveRoot)
}

function Ensure-Store {
    param([string]$EffBackend)
    if ($EffBackend -eq 'Dir') {
        $root = if ($StoreRoot) { $StoreRoot } else { $defaultDirStore }
        if (-not (Test-Path -LiteralPath $root)) {
            New-Item -ItemType Directory -Path $root -Force | Out-Null
        }
        $logs = Join-Path $root 'acdf-codex-logs'
        New-Item -ItemType Directory -Path $logs -Force | Out-Null
        Write-Host "Dir store ready: $logs" -ForegroundColor DarkGray
        if ($root -like (Join-Path $env:LOCALAPPDATA 'ACDF*')) {
            Write-Warning 'Backend=Dir on LOCALAPPDATA still writes SSD. Install OSFMount/ImDisk for real TBW protection.'
        }
        return
    }
    if (Test-Path -LiteralPath $driveRoot) {
        New-Item -ItemType Directory -Path (Get-RamLogsDir $EffBackend) -Force | Out-Null
        return
    }
    if ($EffBackend -eq 'ImDisk') {
        $imdisk = Get-Command imdisk -ErrorAction SilentlyContinue
        if (-not $imdisk) { throw 'ImDisk not found in PATH.' }
        Write-Host "Creating ${SizeMB}MB ImDisk at ${Drive}: ..."
        & imdisk -a -s "${SizeMB}M" -m "${Drive}:" -p '/fs:ntfs /q /y'
        if (-not (Test-Path -LiteralPath $driveRoot)) { throw 'ImDisk create failed (need Admin?).' }
        Write-Host 'OK (ImDisk).' -ForegroundColor Green
    } elseif ($EffBackend -eq 'OSFMount') {
        $osf = @(
            "${env:ProgramFiles}\OSFMount\OSFMount.com",
            "${env:ProgramFiles(x86)}\OSFMount\OSFMount.com"
        ) | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
        if (-not $osf) { throw 'OSFMount.com not found. winget install PassMark.OSFMount' }
        Write-Host "Creating ${SizeMB}MB OSFMount at ${Drive}: ..."
        & $osf -a -t vm -s "${SizeMB}M" -o format,hd -m "${Drive}:"
        Start-Sleep -Seconds 2
        if (-not (Test-Path -LiteralPath $driveRoot)) { throw 'OSFMount create failed.' }
        Write-Host 'OK (OSFMount).' -ForegroundColor Green
    } else {
        throw "Unknown backend $EffBackend"
    }
    New-Item -ItemType Directory -Path (Get-RamLogsDir $EffBackend) -Force | Out-Null
}

function Remove-HardShieldDirs {
    Get-ChildItem -LiteralPath $CodexHome -Force -ErrorAction SilentlyContinue |
        Where-Object { $_.PSIsContainer -and $_.Name -match '^logs_.*\.sqlite$' } |
        ForEach-Object {
            Write-Host "Removing hard-shield dir: $($_.Name)"
            Remove-Item -LiteralPath $_.FullName -Recurse -Force
        }
}

function Link-MainLogs {
    param([string]$RamDir, [switch]$SeedFromSsd, [string]$BackupDir)
    Remove-HardShieldDirs
    $linked = 0
    if ($SeedFromSsd) {
        $pre = Get-LogsTotalBytes $CodexHome
        foreach ($f in (Get-LogFiles $CodexHome)) {
            if ($f.Attributes -band [IO.FileAttributes]::ReparsePoint) {
                # refresh link target to current ram dir
                $ramDest = Join-Path $RamDir $f.Name
                if (-not (Test-Path -LiteralPath $ramDest)) { New-EmptySqliteFile $ramDest }
                New-FileSymlink -Link $f.FullName -Target $ramDest
                $linked++
                continue
            }
            if ($BackupDir) {
                Copy-Item -LiteralPath $f.FullName -Destination (Join-Path $BackupDir $f.Name) -Force
            }
            $ramDest = Join-Path $RamDir $f.Name
            $isSide = $f.Name -match '-wal$|-shm$'
            if ($isSide -or ($pre -gt ([int64]$CapMB * 1MB) -and $f.Length -gt 8MB)) {
                if ($isSide) {
                    Remove-Item -LiteralPath $f.FullName -Force
                    Write-Host "Dropped $($f.Name) (side file)"
                    continue
                }
                New-EmptySqliteFile $ramDest
            } else {
                Copy-Item -LiteralPath $f.FullName -Destination $ramDest -Force
            }
            New-FileSymlink -Link (Join-Path $CodexHome $f.Name) -Target $ramDest
            Write-Host "Linked $($f.Name) -> $ramDest"
            $linked++
        }
    }

    # Ensure at least logs_2.sqlite link after reboot (empty is fine)
    $mainName = 'logs_2.sqlite'
    $existingMain = Get-ChildItem -LiteralPath $CodexHome -Force -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -match '^logs_.*\.sqlite$' -and $_.Name -notmatch '-wal|-shm' } |
        Select-Object -First 1
    if ($existingMain) { $mainName = $existingMain.Name }

    $ramMain = Join-Path $RamDir $mainName
    if (-not (Test-Path -LiteralPath $ramMain)) { New-EmptySqliteFile $ramMain }
    # drop orphan wal/shm on codex home if plain files
    foreach ($side in @("$mainName-wal", "$mainName-shm")) {
        $p = Join-Path $CodexHome $side
        if (Test-Path -LiteralPath $p) {
            $it = Get-Item -LiteralPath $p -Force
            if (-not ($it.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
                Remove-Item -LiteralPath $p -Force -ErrorAction SilentlyContinue
            }
        }
    }
    $linkMain = Join-Path $CodexHome $mainName
    $need = $true
    if (Test-Path -LiteralPath $linkMain) {
        $t = Get-LinkTarget $linkMain
        if ($t -and (Test-Path -LiteralPath $t) -and ($t -eq $ramMain -or $t.Equals($ramMain, [StringComparison]::OrdinalIgnoreCase))) {
            $need = $false
        }
    }
    if ($need) {
        New-FileSymlink -Link $linkMain -Target $ramMain
        Write-Host "Ensured link $mainName -> $ramMain"
        $linked++
    }
    return $linked
}

function Invoke-RingTrim {
    param([string]$RamDir, [switch]$Force)
    $capBytes = [int64]$CapMB * 1MB
    $total = Get-LogsTotalBytes $RamDir
    $freeMB = $null
    $eff = Resolve-EffectiveBackend
    if ($eff -ne 'Dir' -and (Test-Path -LiteralPath $driveRoot)) {
        try { $freeMB = [math]::Round((Get-PSDrive -Name $Drive).Free / 1MB, 1) } catch {}
    } elseif ($eff -eq 'Dir' -and (Test-Path -LiteralPath $RamDir)) {
        try {
            $driveLetter = ([IO.Path]::GetPathRoot($RamDir)).TrimEnd('\').TrimEnd(':')
            if ($driveLetter.Length -eq 1) {
                $freeMB = [math]::Round((Get-PSDrive -Name $driveLetter).Free / 1MB, 1)
            }
        } catch {}
    }

    $over = ($total -gt $capBytes) -or ($null -ne $freeMB -and $freeMB -lt 3)
    if (-not $over -and -not $Force) {
        return @{ trimmed = $false; totalMB = [math]::Round($total / 1MB, 2); freeMB = $freeMB }
    }

    Write-Host ("Ring: total={0:N2} MB cap={1} MB free={2} — wipe" -f ($total / 1MB), $CapMB, $freeMB) -ForegroundColor Yellow
    $alive = Test-CodexRunning
    $targets = @(Get-LogFiles $RamDir)

    foreach ($f in @($targets)) {
        if ($f.Name -match '-wal$|-shm$') {
            try {
                Remove-Item -LiteralPath $f.FullName -Force -ErrorAction Stop
                Write-Host "  removed $($f.Name)"
            } catch {
                Write-Host "  locked $($f.Name)" -ForegroundColor DarkYellow
            }
        }
    }

    $total2 = Get-LogsTotalBytes $RamDir
    if (($total2 -gt $capBytes -or $Force) -and -not $alive) {
        foreach ($m in @(Get-LogFiles $RamDir | Where-Object { $_.Name -notmatch '-wal|-shm' })) {
            try {
                New-EmptySqliteFile $m.FullName
                Write-Host "  reset $($m.Name)"
            } catch {
                Write-Host "  reset fail $($m.Name): $_" -ForegroundColor Red
            }
        }
        Get-LogFiles $RamDir | Where-Object { $_.Name -match '-wal$|-shm$' } | ForEach-Object {
            Remove-Item -LiteralPath $_.FullName -Force -ErrorAction SilentlyContinue
        }
    } elseif ($total2 -gt $capBytes -and $alive) {
        Write-Host '  Codex running: partial trim only (wal/shm).' -ForegroundColor DarkYellow
    }

    return @{
        trimmed = $true
        totalMB = [math]::Round((Get-LogsTotalBytes $RamDir) / 1MB, 2)
        freeMB  = $freeMB
        codex   = $alive
    }
}

function Install-StartupTask {
    $pwsh = (Get-Command pwsh -ErrorAction SilentlyContinue).Source
    if (-not $pwsh) { $pwsh = 'pwsh.exe' }
    $arg = "-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File `"$($script:SelfPath)`" -Ensure"
    $action = New-ScheduledTaskAction -Execute $pwsh -Argument $arg
    # No delay: race with early Codex. Launcher also -Ensure; task is belt-and-suspenders.
    $trigger = New-ScheduledTaskTrigger -AtLogOn -User "$env:USERDOMAIN\$env:USERNAME"
    $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries `
        -StartWhenAvailable -RestartCount 3 -RestartInterval (New-TimeSpan -Minutes 1)
    $principal = New-ScheduledTaskPrincipal -UserId $env:USERNAME -LogonType Interactive -RunLevel Limited
    $existing = Get-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue
    if ($existing) { Unregister-ScheduledTask -TaskName $taskName -Confirm:$false }
    Register-ScheduledTask -TaskName $taskName -Action $action -Trigger $trigger `
        -Settings $settings -Principal $principal -Description 'ACDF recreate Codex logs RAM store at logon' -Force | Out-Null
    Write-Host "Startup task registered: $taskName (AtLogOn immediate → -Ensure)" -ForegroundColor Green
}

function Uninstall-StartupTask {
    $existing = Get-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue
    if ($existing) {
        Unregister-ScheduledTask -TaskName $taskName -Confirm:$false
        Write-Host "Removed task: $taskName"
    } else {
        Write-Host "Task $taskName not present"
    }
}

function Show-Status {
    $eff = $null
    try { $eff = Resolve-EffectiveBackend } catch { $eff = "(none: $($_.Exception.Message))" }
    $ramDir = if ($eff -is [string] -and $eff -notmatch '^\(none') { Get-RamLogsDir $eff } else { '(no backend)' }
    $os = Get-CimInstance Win32_OperatingSystem
    Write-Host ("RAM host: {0:N2} GB free / {1:N2} GB total" -f ($os.FreePhysicalMemory / 1MB), ($os.TotalVisibleMemorySize / 1MB)) -ForegroundColor Cyan
    Write-Host "Backend: $Backend -> effective $eff | SizeMB=$SizeMB CapMB=$CapMB"
    Write-Host "CodexHome: $CodexHome | running=$(Test-CodexRunning)"
    Write-Host "prefs: $(Test-Path -LiteralPath $prefsPath) | marker: $(Test-Path -LiteralPath $marker)"
    $ready = $false
    try { if ($eff -is [string] -and $eff -notmatch '^\(none') { $ready = Test-StoreReady $eff } } catch {}
    Write-Host "store ready: $ready | ramDir: $ramDir"
    $task = Get-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue
    Write-Host "startup task ${taskName}: $(if ($task) { $task.State } else { 'missing' })"
    if ($eff -eq 'OSFMount' -or $eff -eq 'ImDisk') {
        Write-Host "Drive ${Drive}: exists=$(Test-Path -LiteralPath $driveRoot)"
    }
    if ($ramDir -ne '(no backend)' -and (Test-Path -LiteralPath $ramDir)) {
        Write-Host ("RAM logs bytes: {0:N2} MB" -f ((Get-LogsTotalBytes $ramDir) / 1MB))
    }
    Write-Host 'logs_* CodexHome:'
    foreach ($f in (Get-LogFiles $CodexHome)) {
        $t = Get-LinkTarget $f.FullName
        $link = if ($t) { " -> $t" } else { '' }
        Write-Host ("  {0}  {1:N2} MB{2}" -f $f.Name, ($f.Length / 1MB), $link)
    }
    if ("$eff" -eq 'Dir') {
        Write-Host 'Dir = 仍写 SSD，不能防 TBW。' -ForegroundColor Red
    }
}

function Enable-RamLogs {
    if (Test-CodexRunning) { throw 'Close all Codex windows first.' }
    $eff = Resolve-EffectiveBackend
    Ensure-Store -EffBackend $eff
    $ramDir = Get-RamLogsDir $eff
    New-Item -ItemType Directory -Path $ramDir -Force | Out-Null

    $stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
    $bk = Join-Path $BackupRoot "ram-enable-$stamp"
    New-Item -ItemType Directory -Path $bk -Force | Out-Null

    $null = Link-MainLogs -RamDir $ramDir -SeedFromSsd -BackupDir $bk
    $null = Invoke-RingTrim -RamDir $ramDir
    Save-RamPrefs -EffBackend $eff -RamDir $ramDir
    Write-Marker -EffBackend $eff -RamDir $ramDir -Backup $bk
    Write-Host "Enabled backend=$eff CapMB=$CapMB backup=$bk" -ForegroundColor Green
    if ($InstallStartup) { Install-StartupTask }
    else { Write-Host 'Tip: -InstallStartup for reboot auto -Ensure' }
}

function Test-PlainSsdLogs {
    foreach ($f in (Get-LogFiles $CodexHome)) {
        if (-not ($f.Attributes -band [IO.FileAttributes]::ReparsePoint)) {
            if ($f.Name -notmatch '-wal$|-shm$') { return $true }
        }
    }
    return $false
}

function Ensure-RamLogs {
    # Idempotent: logon task + launcher. If Codex already open on plain SSD files, cannot re-link until exit.
    $eff = Resolve-EffectiveBackend
    Write-Host "Ensure backend=$eff ..." -ForegroundColor Cyan
    try {
        Ensure-Store -EffBackend $eff
    } catch {
        Write-Warning "Ensure store failed: $_"
        throw
    }
    $ramDir = Get-RamLogsDir $eff
    New-Item -ItemType Directory -Path $ramDir -Force | Out-Null

    $alive = Test-CodexRunning
    $plain = Test-PlainSsdLogs

    if ($alive -and $plain) {
        Write-Warning @"
Codex is already running with plain logs on SSD (opened before Ensure).
Cannot move/relink while handles are open — this session still wears the SSD.
Next start: use tools\codex-acdf.ps1 (Ensure runs first), or close Codex and re-run -Ensure.
"@
        foreach ($f in (Get-LogFiles $CodexHome)) {
            $t = Get-LinkTarget $f.FullName
            if ($t -and -not (Test-Path -LiteralPath $t)) {
                try { New-EmptySqliteFile $t } catch {}
            }
        }
    } elseif ($alive) {
        foreach ($f in (Get-LogFiles $CodexHome)) {
            $t = Get-LinkTarget $f.FullName
            if ($t -and -not (Test-Path -LiteralPath $t)) {
                New-EmptySqliteFile $t
                Write-Host "Recreated missing target $t"
            }
        }
        Write-Host 'Codex running: links OK or targets fixed; skipped re-link.'
    } else {
        $null = Link-MainLogs -RamDir $ramDir -SeedFromSsd
    }

    Save-RamPrefs -EffBackend $eff -RamDir $ramDir
    Write-Marker -EffBackend $eff -RamDir $ramDir
    $null = Invoke-RingTrim -RamDir $ramDir
    Write-Host 'Ensure complete.' -ForegroundColor Green
}

function Disable-RamLogs {
    if (Test-CodexRunning) { throw 'Close all Codex windows first.' }
    $eff = Resolve-EffectiveBackend
    $ramDir = Get-RamLogsDir $eff
    foreach ($f in (Get-LogFiles $CodexHome)) {
        if (-not ($f.Attributes -band [IO.FileAttributes]::ReparsePoint)) { continue }
        $ramSide = Join-Path $ramDir $f.Name
        Remove-Item -LiteralPath $f.FullName -Force
        if ($CopyBack -and (Test-Path -LiteralPath $ramSide)) {
            Copy-Item -LiteralPath $ramSide -Destination (Join-Path $CodexHome $f.Name) -Force
            Write-Host "Restored $($f.Name)"
        } else {
            Write-Host "Removed link $($f.Name)"
        }
    }
    if (Test-Path -LiteralPath $marker) { Remove-Item -LiteralPath $marker -Force }
    if (Test-Path -LiteralPath $prefsPath) {
        # keep prefs for backend settings but mark disabled
        try {
            $j = Get-Content $prefsPath -Raw | ConvertFrom-Json
            $j | Add-Member -NotePropertyName enabled -NotePropertyValue $false -Force
            $j | ConvertTo-Json | Set-Content $prefsPath -Encoding utf8
        } catch {}
    }
    if ($UninstallStartup) { Uninstall-StartupTask }
    Write-Host 'Disabled RAM logs mode.' -ForegroundColor Green
}

# ---- dispatch ----
if ($UninstallStartup -and -not $Disable) {
    Uninstall-StartupTask
    return
}

if (-not ($Status -or $Enable -or $Disable -or $Ensure -or $TryCreateRamDisk -or $Watch -or $RingOnce -or $InstallStartup)) {
    $Status = $true
}

if ($Status) { Show-Status }

if ($TryCreateRamDisk) {
    $eff = Resolve-EffectiveBackend
    if ($eff -eq 'Dir') { throw 'TryCreateRamDisk needs ImDisk/OSFMount. Install PassMark.OSFMount or use -Backend Dir -Enable.' }
    Ensure-Store -EffBackend $eff
}

if ($Enable) { Enable-RamLogs }
elseif ($InstallStartup -and -not $Enable) {
    # prefs-only startup install
    $eff = Resolve-EffectiveBackend
    Save-RamPrefs -EffBackend $eff -RamDir (Get-RamLogsDir $eff)
    Install-StartupTask
}

if ($Ensure) { Ensure-RamLogs }

if ($RingOnce) {
    $eff = Resolve-EffectiveBackend
    $ramDir = Get-RamLogsDir $eff
    $r = Invoke-RingTrim -RamDir $ramDir
    if (-not $r.trimmed) {
        Write-Host ("Under cap ({0} MB <= {1})." -f $r.totalMB, $CapMB)
    }
}

if ($Watch) {
    $eff = Resolve-EffectiveBackend
    $ramDir = Get-RamLogsDir $eff
    Write-Host "Watch every ${WatchSec}s CapMB=$CapMB Ctrl+C stop" -ForegroundColor Cyan
    while ($true) {
        $r = Invoke-RingTrim -RamDir $ramDir
        Write-Host ("[{0}] ~{1} MB free={2} trimmed={3}" -f (Get-Date -Format 'HH:mm:ss'), $r.totalMB, $r.freeMB, $r.trimmed)
        Start-Sleep -Seconds $WatchSec
    }
}

if ($Disable) { Disable-RamLogs }
