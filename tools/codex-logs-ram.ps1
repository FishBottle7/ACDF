# ACDF: mount Codex logs_* on a RAM disk so SSD TBW stops climbing.
# Resident size on this machine historically ~12–17 MB (db+wal+shm); 512 MB is plenty.
#
# Goal: zero NAND wear from logs while Codex runs. NOT about saving disk space.
# Never touches state_*/goals_*/memories_*.
#
# Usage (Admin or Developer Mode for file symlinks):
#   .\codex-logs-ram.ps1 -Status
#   # create 512MB RAM disk as R: first (ImDisk / OSFMount / SoftPerfect), then:
#   .\codex-logs-ram.ps1 -Enable -Drive R
#   .\codex-logs-ram.ps1 -Disable -CopyBack   # optional restore to SSD
#   .\codex-logs-ram.ps1 -TryCreateRamDisk -Drive R -SizeMB 512   # if ImDisk/OSFMount CLI present
#
# After -Enable: start Codex as usual; writes hit RAM. Idle hard-shield still OK when count=0.

[CmdletBinding()]
param(
    [switch]$Status,
    [switch]$Enable,
    [switch]$Disable,
    [switch]$TryCreateRamDisk,
    [switch]$CopyBack,
    [char]$Drive = 'R',
    [int]$SizeMB = 512,
    [string]$CodexHome = $(Join-Path $env:USERPROFILE '.codex'),
    [string]$BackupRoot = $(Join-Path $env:LOCALAPPDATA 'ACDF\codex-backup')
)

$ErrorActionPreference = 'Stop'
$driveRoot = ("{0}:\" -f $Drive)
$ramLogsDir = Join-Path $driveRoot 'acdf-codex-logs'
$marker = Join-Path $CodexHome '.acdf-logs-on-ram'

function Get-LogFiles {
    param([string]$Dir)
    if (-not (Test-Path -LiteralPath $Dir)) { return @() }
    Get-ChildItem -LiteralPath $Dir -Force -ErrorAction SilentlyContinue |
        Where-Object {
            $_.Name -like 'logs_*.sqlite' -or
            $_.Name -like 'logs_*.sqlite-wal' -or
            $_.Name -like 'logs_*.sqlite-shm'
        }
}

function Test-CodexRunning {
    try {
        $procs = Get-CimInstance Win32_Process -ErrorAction Stop
        foreach ($p in $procs) {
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
            return (Get-Item -LiteralPath $Path -Force).Target
        } catch {
            return '(reparse)'
        }
    }
    return $null
}

function Show-Status {
    $os = Get-CimInstance Win32_OperatingSystem
    $freeGb = [math]::Round($os.FreePhysicalMemory / 1MB, 2)
    $totalGb = [math]::Round($os.TotalVisibleMemorySize / 1MB, 2)
    Write-Host "RAM: ${freeGb} GB free / ${totalGb} GB total" -ForegroundColor Cyan
    Write-Host "CodexHome: $CodexHome"
    Write-Host "Codex running: $(Test-CodexRunning)"
    Write-Host "RAM-mode marker: $(Test-Path -LiteralPath $marker)"
    Write-Host "Drive ${Drive}: exists = $(Test-Path -LiteralPath $driveRoot)"
    if (Test-Path -LiteralPath $ramLogsDir) {
        $ramFiles = Get-LogFiles $ramLogsDir
        $ramSum = ($ramFiles | Measure-Object Length -Sum).Sum
        Write-Host ("RAM logs dir {0}: {1} files, {2:N2} MB" -f $ramLogsDir, $ramFiles.Count, ($ramSum / 1MB))
    } else {
        Write-Host "RAM logs dir missing: $ramLogsDir"
    }
    Write-Host ''
    Write-Host 'logs_* under CodexHome:'
    $logs = Get-LogFiles $CodexHome
    if (-not $logs) {
        Write-Host '  (none)'
    } else {
        foreach ($f in $logs) {
            $t = Get-LinkTarget $f.FullName
            $link = if ($t) { " -> $t" } else { '' }
            $mb = [math]::Round($f.Length / 1MB, 2)
            $kind = if ($f.Attributes -band [IO.FileAttributes]::Directory) { 'DIR ' } else { 'FILE' }
            Write-Host ("  [{0}] {1}  {2} MB{3}" -f $kind, $f.Name, $mb, $link)
        }
        $sum = ($logs | Where-Object { -not ($_.Attributes -band [IO.FileAttributes]::Directory) } | Measure-Object Length -Sum).Sum
        Write-Host ("  resident total (non-dir): {0:N2} MB  (500 MB RAM disk is ample)" -f ($sum / 1MB))
    }
    Write-Host ''
    Write-Host 'Install RAM disk (pick one), size 512 MB is enough:'
    Write-Host '  winget install PassMark.OSFMount'
    Write-Host '  winget install SoftPerfect.RAMDisk'
    Write-Host '  or ImDisk Toolkit — then: .\codex-logs-ram.ps1 -TryCreateRamDisk -Drive R -SizeMB 512'
}

function Try-CreateRamDisk {
    if (Test-Path -LiteralPath $driveRoot) {
        Write-Host "Drive ${Drive}: already exists — skip create." -ForegroundColor Yellow
        return
    }
    $imdisk = Get-Command imdisk -ErrorAction SilentlyContinue
    if ($imdisk) {
        Write-Host "Creating ${SizeMB}MB ImDisk at ${Drive}: ..."
        & imdisk -a -s "${SizeMB}M" -m "${Drive}:" -p '/fs:ntfs /q /y'
        if (-not (Test-Path -LiteralPath $driveRoot)) {
            throw 'ImDisk create failed (need Admin?).'
        }
        Write-Host 'OK (ImDisk).'
        return
    }
    $osf = @(
        "${env:ProgramFiles}\OSFMount\OSFMount.com",
        "${env:ProgramFiles(x86)}\OSFMount\OSFMount.com"
    ) | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
    if ($osf) {
        Write-Host "Creating ${SizeMB}MB OSFMount at ${Drive}: ..."
        # -t vm = virtual memory (RAM)
        & $osf -a -t vm -s "${SizeMB}M" -o format,hd -m "${Drive}:"
        Start-Sleep -Seconds 2
        if (-not (Test-Path -LiteralPath $driveRoot)) {
            throw 'OSFMount create failed. Use GUI once, or run elevated.'
        }
        Write-Host 'OK (OSFMount).'
        return
    }
    throw @"
No ImDisk/OSFMount CLI found. Install then re-run -TryCreateRamDisk:
  winget install PassMark.OSFMount
Or create ${SizeMB}MB RAM disk as ${Drive}: in SoftPerfect GUI, then -Enable.
"@
}

function Enable-RamLogs {
    if (Test-CodexRunning) {
        throw 'Codex is running — close all windows first (file handles block move/link).'
    }
    if (-not (Test-Path -LiteralPath $driveRoot)) {
        throw "Drive ${Drive}: not found. Create a ${SizeMB}MB RAM disk first (-TryCreateRamDisk or GUI)."
    }
    # Rough free space check on ram volume
    try {
        $vol = Get-PSDrive -Name $Drive -ErrorAction Stop
        $freeMB = [math]::Round($vol.Free / 1MB, 0)
        if ($freeMB -lt 64) {
            Write-Warning "Only ${freeMB} MB free on ${Drive}: — consider larger RAM disk."
        }
    } catch {}

    New-Item -ItemType Directory -Path $ramLogsDir -Force | Out-Null
    $stamp = Get-Date -Format 'yyyyMMdd-HHmmss'
    $bk = Join-Path $BackupRoot "ram-enable-$stamp"
    New-Item -ItemType Directory -Path $bk -Force | Out-Null

    $logs = @(Get-LogFiles $CodexHome)
    # Also handle hard-shield: main db is a directory
    Get-ChildItem -LiteralPath $CodexHome -Force -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -match '^logs_.*\.sqlite$' -and $_.PSIsContainer } |
        ForEach-Object {
            Write-Host "Removing hard-shield dir placeholder: $($_.Name)"
            Remove-Item -LiteralPath $_.FullName -Recurse -Force
        }

    $logs = @(Get-LogFiles $CodexHome)
    foreach ($f in $logs) {
        if ($f.Attributes -band [IO.FileAttributes]::ReparsePoint) {
            Write-Host "Already link, skip copy: $($f.Name)"
            continue
        }
        $dest = Join-Path $bk $f.Name
        Copy-Item -LiteralPath $f.FullName -Destination $dest -Force
        $ramDest = Join-Path $ramLogsDir $f.Name
        Copy-Item -LiteralPath $f.FullName -Destination $ramDest -Force
        Remove-Item -LiteralPath $f.FullName -Force
        # File symlink CodexHome\name -> R:\acdf-codex-logs\name
        $link = Join-Path $CodexHome $f.Name
        try {
            New-Item -ItemType SymbolicLink -Path $link -Target $ramDest -Force | Out-Null
        } catch {
            # Fallback cmd mklink
            $null = cmd /c "mklink `"$link`" `"$ramDest`""
            if (-not (Test-Path -LiteralPath $link)) {
                # rollback file onto SSD
                Copy-Item -LiteralPath $ramDest -Destination $link -Force
                throw "Symlink failed for $($f.Name). Enable Developer Mode or run as Admin. $_"
            }
        }
        Write-Host "Linked $($f.Name) -> $ramDest"
    }

    # Ensure at least main db path exists on RAM (empty file ok; Codex migrates)
    $mains = Get-ChildItem -LiteralPath $CodexHome -Force -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -match '^logs_.*\.sqlite$' -and $_.Name -notmatch '-wal|-shm' }
    if (-not $mains) {
        # discover version from ram or default logs_2
        $mainName = 'logs_2.sqlite'
        $ramMain = Join-Path $ramLogsDir $mainName
        if (-not (Test-Path -LiteralPath $ramMain)) {
            New-Item -ItemType File -Path $ramMain -Force | Out-Null
        }
        $link = Join-Path $CodexHome $mainName
        if (-not (Test-Path -LiteralPath $link)) {
            New-Item -ItemType SymbolicLink -Path $link -Target $ramMain -Force | Out-Null
            Write-Host "Created empty linked $mainName"
        }
    }

    Set-Content -LiteralPath $marker -Value @"
drive=$Drive
ramDir=$ramLogsDir
enabled=$(Get-Date -Format o)
backup=$bk
"@ -Encoding utf8
    Write-Host "Enabled. Backup: $bk" -ForegroundColor Green
    Write-Host 'Start Codex; logs writes go to RAM (SSD TBW for logs ~= 0).'
    Write-Host 'Note: reboot clears RAM disk contents unless tool persists image — re-run -Enable after recreating disk.'
}

function Disable-RamLogs {
    if (Test-CodexRunning) {
        throw 'Codex is running — close all windows first.'
    }
    $logs = Get-ChildItem -LiteralPath $CodexHome -Force -ErrorAction SilentlyContinue |
        Where-Object {
            ($_.Name -like 'logs_*.sqlite' -or $_.Name -like 'logs_*.sqlite-wal' -or $_.Name -like 'logs_*.sqlite-shm')
        }
    foreach ($f in $logs) {
        $isLink = [bool]($f.Attributes -band [IO.FileAttributes]::ReparsePoint)
        $ramSide = Join-Path $ramLogsDir $f.Name
        if ($isLink) {
            Remove-Item -LiteralPath $f.FullName -Force
            if ($CopyBack -and (Test-Path -LiteralPath $ramSide)) {
                Copy-Item -LiteralPath $ramSide -Destination (Join-Path $CodexHome $f.Name) -Force
                Write-Host "Restored $($f.Name) to SSD"
            } else {
                Write-Host "Removed link $($f.Name) (no -CopyBack; SSD has no logs file now)"
            }
        }
    }
    if (Test-Path -LiteralPath $marker) {
        Remove-Item -LiteralPath $marker -Force
    }
    Write-Host 'Disabled RAM logs mode.' -ForegroundColor Green
    if (-not $CopyBack) {
        Write-Host 'Tip: without -CopyBack, next Codex start may recreate logs on SSD unless you -Enable again or hard-shield.'
    }
}

# default to Status if no action
if (-not ($Status -or $Enable -or $Disable -or $TryCreateRamDisk)) {
    $Status = $true
}

if ($Status) { Show-Status }
if ($TryCreateRamDisk) { Try-CreateRamDisk }
if ($Enable) { Enable-RamLogs }
if ($Disable) { Disable-RamLogs }
