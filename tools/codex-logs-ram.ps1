# ACDF: put Codex logs_* on a real RAM disk (OSFMount/ImDisk) → SSD TBW from logs ≈ 0.
# Never touches state_*/goals_*/memories_*.
#
# Defaults: SizeMB=512 (OSFMount needs large empty RAM to format).
#
#   .\codex-logs-ram.ps1 -Status
#   .\codex-logs-ram.ps1 -Enable -InstallStartup
#   .\codex-logs-ram.ps1 -Ensure
#   .\codex-logs-ram.ps1 -Disable [-CopyBack]
#
# OSFMount requires Administrator. Non-admin -Enable will UAC-elevate osf-mount-ram.ps1 once.

[CmdletBinding()]
param(
    [switch]$Status,
    [switch]$Enable,
    [switch]$Disable,
    [switch]$Ensure,
    [switch]$TryCreateRamDisk,
    [switch]$DismountRamDisk,
    [switch]$Watch,
    [switch]$RingOnce,
    [switch]$CopyBack,
    [switch]$InstallStartup,
    [switch]$UninstallStartup,
    [ValidateSet('Auto', 'ImDisk', 'OSFMount', 'Dir')]
    [string]$Backend = 'Auto',
    [char]$Drive = 'R',
    [int]$SizeMB = 512,
    [int]$CapMB = 400,
    [int]$WatchSec = 5,
    [string]$StoreRoot = '',
    [string]$CodexHome = $(Join-Path $env:USERPROFILE '.codex'),
    [string]$BackupRoot = $(Join-Path $env:LOCALAPPDATA 'ACDF\codex-backup')
)

$ErrorActionPreference = 'Stop'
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

$script:SelfPath = if ($PSCommandPath) { $PSCommandPath } else { $MyInvocation.MyCommand.Path }
$script:ToolsDir = Split-Path $script:SelfPath -Parent
$prefsPath = Join-Path $env:LOCALAPPDATA 'ACDF\codex-logs-ram.json'
$taskName = 'ACDF-CodexLogsRam'
$defaultDirStore = Join-Path $env:LOCALAPPDATA 'ACDF\logs-ram-store'
$osfHelper = Join-Path $script:ToolsDir 'osf-mount-ram.ps1'
$osfResult = Join-Path $env:LOCALAPPDATA 'ACDF\osf-mount-result.txt'
$osfDetail = Join-Path $env:LOCALAPPDATA 'ACDF\osf-mount-detail.log'

function Test-IsAdmin {
    $id = [Security.Principal.WindowsIdentity]::GetCurrent()
    $p = [Security.Principal.WindowsPrincipal]::new($id)
    return $p.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

function Wait-DriveReady([char]$Letter, [int]$Sec = 30) {
    $root = '{0}:\' -f $Letter
    $deadline = (Get-Date).AddSeconds($Sec)
    while ((Get-Date) -lt $deadline) {
        if (Test-Path -LiteralPath $root) { return $true }
        Start-Sleep -Milliseconds 400
    }
    return (Test-Path -LiteralPath $root)
}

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

if ($CapMB -ge $SizeMB) { $CapMB = [Math]::Max(8, $SizeMB - 64) }
$marker = Join-Path $CodexHome '.acdf-logs-on-ram'
$driveRoot = '{0}:\' -f $Drive

function Resolve-EffectiveBackend {
    if ($Backend -eq 'Dir') { return 'Dir' }
    if ($Backend -eq 'ImDisk' -or $Backend -eq 'OSFMount') { return $Backend }
    $osf = @(
        "${env:ProgramFiles}\OSFMount\OSFMount.com",
        "${env:ProgramFiles(x86)}\OSFMount\OSFMount.com"
    ) | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
    if ($osf) { return 'OSFMount' }
    if (Get-Command imdisk -ErrorAction SilentlyContinue) { return 'ImDisk' }
    throw 'No RAM disk tool (OSFMount/ImDisk). Run deploy-codex-protect.ps1 first.'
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
            throw "Symlink failed: $Link -> $Target (enable Developer Mode or Admin). $_"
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

function Mount-OsfRamDisk {
    param([char]$Letter, [int]$SizeMb)
    if (-not (Test-Path -LiteralPath $osfHelper)) {
        throw "Missing helper: $osfHelper"
    }
    $size = [Math]::Max(512, $SizeMb)
    $root = '{0}:\' -f $Letter
    if (Test-Path -LiteralPath $root) {
        Write-Host "Drive ${Letter}: already exists"
        return
    }

    Remove-Item -LiteralPath $osfResult -Force -ErrorAction SilentlyContinue
    # MUST be string[] — a single concatenated string breaks Start-Process parsing
    $psiArgs = @(
        '-NoProfile',
        '-ExecutionPolicy', 'Bypass',
        '-File', $osfHelper,
        '-Drive', "$Letter",
        '-SizeMB', "$size",
        '-ResultFile', $osfResult
    )

    Write-Host "OSFMount: create ${size}M RAM disk (Administrator required)..."
    Write-Host "helper=$osfHelper"

    if (Test-IsAdmin) {
        Write-Host 'Already admin — mounting without UAC...'
        & pwsh @psiArgs
        $helperExit = $LASTEXITCODE
    } else {
        Write-Host 'UAC: click Yes to allow OSFMount RAM disk...'
        $p = Start-Process -FilePath 'pwsh.exe' -ArgumentList $psiArgs -Verb RunAs -Wait -PassThru -WindowStyle Hidden
        $helperExit = if ($null -ne $p.ExitCode) { [int]$p.ExitCode } else { 1 }
        if ($helperExit -ne 0 -and -not (Test-Path -LiteralPath $osfResult)) {
            throw "UAC cancelled or elevation failed (exit=$helperExit). You must click Yes."
        }
    }

    # Wait for result file + drive (elevated process may finish slightly after -Wait in edge cases)
    $deadline = (Get-Date).AddSeconds(60)
    while ((Get-Date) -lt $deadline) {
        if ((Test-Path -LiteralPath $osfResult) -and (Wait-DriveReady $Letter 1)) { break }
        if (Test-Path -LiteralPath $osfResult) {
            $txt = Get-Content $osfResult -Raw -ErrorAction SilentlyContinue
            if ($txt -match 'drive=([A-Z])') {
                $script:Drive = [char]$Matches[1]
                $Letter = $script:Drive
                $driveRoot = '{0}:\' -f $Drive
                if (Test-Path $driveRoot) { break }
            }
            if ($txt -match 'exit=0') { break }
            if ($txt -match 'exit=([1-9])') { break }
        }
        Start-Sleep -Milliseconds 500
    }

    $detail = if (Test-Path $osfDetail) { Get-Content $osfDetail -Raw -ErrorAction SilentlyContinue } else { '' }
    $res = if (Test-Path $osfResult) { Get-Content $osfResult -Raw -ErrorAction SilentlyContinue } else { '' }

    if ($res -match 'drive=([A-Z])') {
        $script:Drive = [char]$Matches[1]
        $Letter = $script:Drive
        $driveRoot = '{0}:\' -f $Drive
    }

    if (-not (Test-Path -LiteralPath ('{0}:\' -f $Letter))) {
        $msg = @"
OSFMount could not create drive ${Letter}:.

$result
--- osf-mount-detail.log ---
$detail

Fix:
1) On UAC dialog click Yes (must appear and be approved)
2) Or open elevated PowerShell and run:
   pwsh -File `"$osfHelper`" -Drive $Letter -SizeMB $size
3) Check OSFMount driver is healthy (Device Manager)
"@
        throw $msg.Trim()
    }
    Write-Host "OK: RAM disk ${Letter}: ready"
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
        Write-Host "Dir store ready: $logs"
        Write-Warning 'Dir backend still writes SSD (test only).'
        return
    }
    if (Test-Path -LiteralPath $driveRoot) {
        New-Item -ItemType Directory -Path (Get-RamLogsDir $EffBackend) -Force | Out-Null
        return
    }
    if ($EffBackend -eq 'OSFMount') {
        Mount-OsfRamDisk -Letter $Drive -SizeMb $SizeMB
        # Drive letter may have been reassigned by helper
        $driveRoot = '{0}:\' -f $Drive
    } elseif ($EffBackend -eq 'ImDisk') {
        $imdisk = (Get-Command imdisk -ErrorAction SilentlyContinue).Source
        if (-not $imdisk) { throw 'ImDisk not found' }
        $size = [Math]::Max(512, $SizeMB)
        if (Test-IsAdmin) {
            & $imdisk -a -s "${size}M" -m "${Drive}:" -p '/fs:ntfs /q /y'
        } else {
            $helper = Join-Path $env:TEMP ("acdf-imdisk-" + [guid]::NewGuid().ToString('n') + ".ps1")
            @"
& '$($imdisk.Replace("'","''"))' -a -s '${size}M' -m '${Drive}:' -p '/fs:ntfs /q /y'
if (Test-Path '${Drive}:\') { exit 0 } else { exit 1 }
"@ | Set-Content $helper -Encoding utf8
            try {
                $null = Start-Process pwsh -ArgumentList @('-NoProfile','-ExecutionPolicy','Bypass','-File',$helper) -Verb RunAs -Wait
            } finally {
                Remove-Item $helper -Force -ErrorAction SilentlyContinue
            }
        }
        if (-not (Wait-DriveReady $Drive 40)) {
            throw "ImDisk failed to create ${Drive}:"
        }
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

    $mainName = 'logs_2.sqlite'
    $existingMain = Get-ChildItem -LiteralPath $CodexHome -Force -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -match '^logs_.*\.sqlite$' -and $_.Name -notmatch '-wal|-shm' } |
        Select-Object -First 1
    if ($existingMain) { $mainName = $existingMain.Name }

    $ramMain = Join-Path $RamDir $mainName
    if (-not (Test-Path -LiteralPath $ramMain)) { New-EmptySqliteFile $ramMain }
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
        if ($t -and (Test-Path -LiteralPath $t)) {
            try {
                if ([IO.Path]::GetFullPath($t).Equals([IO.Path]::GetFullPath($ramMain), [StringComparison]::OrdinalIgnoreCase)) {
                    $need = $false
                }
            } catch {}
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
    $over = ($total -gt $capBytes)
    if (-not $over -and -not $Force) {
        return @{ trimmed = $false; totalMB = [math]::Round($total / 1MB, 2) }
    }
    Write-Host ("Ring: total={0:N2} MB cap={1} — wipe" -f ($total / 1MB), $CapMB)
    $alive = Test-CodexRunning
    foreach ($f in @(Get-LogFiles $RamDir)) {
        if ($f.Name -match '-wal$|-shm$') {
            Remove-Item -LiteralPath $f.FullName -Force -ErrorAction SilentlyContinue
        }
    }
    if (-not $alive) {
        foreach ($m in @(Get-LogFiles $RamDir | Where-Object { $_.Name -notmatch '-wal|-shm' })) {
            New-EmptySqliteFile $m.FullName
        }
    }
    return @{ trimmed = $true; totalMB = [math]::Round((Get-LogsTotalBytes $RamDir) / 1MB, 2) }
}

function Install-StartupTask {
    $pwsh = (Get-Command pwsh -ErrorAction SilentlyContinue).Source
    if (-not $pwsh) { $pwsh = 'pwsh.exe' }
    $arg = "-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File `"$($script:SelfPath)`" -Ensure"
    $action = New-ScheduledTaskAction -Execute $pwsh -Argument $arg
    $trigger = New-ScheduledTaskTrigger -AtLogOn -User "$env:USERDOMAIN\$env:USERNAME"
    $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries `
        -StartWhenAvailable -RestartCount 3 -RestartInterval (New-TimeSpan -Minutes 1)
    $principal = New-ScheduledTaskPrincipal -UserId $env:USERNAME -LogonType Interactive -RunLevel Highest
    $existing = Get-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue
    if ($existing) { Unregister-ScheduledTask -TaskName $taskName -Confirm:$false }
    try {
        Register-ScheduledTask -TaskName $taskName -Action $action -Trigger $trigger `
            -Settings $settings -Principal $principal -Description 'ACDF Codex logs RAM Ensure (elevated)' -Force | Out-Null
        Write-Host "Startup task: $taskName (Highest)"
    } catch {
        $principal2 = New-ScheduledTaskPrincipal -UserId $env:USERNAME -LogonType Interactive -RunLevel Limited
        Register-ScheduledTask -TaskName $taskName -Action $action -Trigger $trigger `
            -Settings $settings -Principal $principal2 -Force | Out-Null
        Write-Host "Startup task: $taskName (Limited — Ensure may need UAC)"
    }
}

function Uninstall-StartupTask {
    $existing = Get-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue
    if ($existing) {
        Unregister-ScheduledTask -TaskName $taskName -Confirm:$false
        Write-Host "Removed task: $taskName"
    }
}

function Show-Status {
    $eff = $null
    try { $eff = Resolve-EffectiveBackend } catch { $eff = "(none: $($_.Exception.Message))" }
    $ramDir = if ($eff -is [string] -and $eff -notmatch '^\(none') { Get-RamLogsDir $eff } else { '(no backend)' }
    Write-Host "Backend: $Backend -> $eff | SizeMB=$SizeMB CapMB=$CapMB"
    Write-Host "Admin: $(Test-IsAdmin) | Drive ${Drive}: $(Test-Path $driveRoot)"
    Write-Host "CodexHome: $CodexHome | running=$(Test-CodexRunning)"
    Write-Host "prefs: $(Test-Path $prefsPath) | marker: $(Test-Path $marker)"
    Write-Host "ramDir: $ramDir"
    if (Test-Path $osfDetail) {
        Write-Host '--- last OSFMount detail (tail) ---'
        Get-Content $osfDetail -Tail 15 -ErrorAction SilentlyContinue
    }
    Write-Host 'logs_* :'
    foreach ($f in (Get-LogFiles $CodexHome)) {
        $t = Get-LinkTarget $f.FullName
        $link = if ($t) { " -> $t" } else { '' }
        Write-Host ("  {0}  {1:N2} MB{2}" -f $f.Name, ($f.Length / 1MB), $link)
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
    Write-Host "Enabled backend=$eff drive=$Drive CapMB=$CapMB backup=$bk"
    if ($InstallStartup) { Install-StartupTask }
}

function Ensure-RamLogs {
    $eff = Resolve-EffectiveBackend
    Write-Host "Ensure backend=$eff ..."
    try {
        Ensure-Store -EffBackend $eff
    } catch {
        Write-Warning "Ensure store: $_"
        throw
    }
    $ramDir = Get-RamLogsDir $eff
    New-Item -ItemType Directory -Path $ramDir -Force | Out-Null
    if (Test-CodexRunning) {
        foreach ($f in (Get-LogFiles $CodexHome)) {
            $t = Get-LinkTarget $f.FullName
            if ($t -and -not (Test-Path -LiteralPath $t)) {
                New-EmptySqliteFile $t
            }
        }
        Write-Host 'Codex running: skipped full re-link'
    } else {
        $null = Link-MainLogs -RamDir $ramDir -SeedFromSsd
    }
    Save-RamPrefs -EffBackend $eff -RamDir $ramDir
    Write-Marker -EffBackend $eff -RamDir $ramDir
    $null = Invoke-RingTrim -RamDir $ramDir
    Write-Host 'Ensure complete.'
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
    if (Test-Path $marker) { Remove-Item $marker -Force }
    if ($UninstallStartup) { Uninstall-StartupTask }
    Write-Host 'Disabled RAM logs mode.'
}

function Dismount-RamDisk {
    # Bare dismount of the RAM volume — does NOT touch symlinks/startup/marker.
    # WARNING: any data currently on the disk is lost (RAM disk is volatile).
    # If logs_*.sqlite symlinks still point to it, they will dangle until redeploy.
    $eff = Resolve-EffectiveBackend
    $letter = $Drive
    $root = '{0}:\' -f $letter
    if (-not (Test-Path -LiteralPath $root)) {
        Write-Host "Drive ${letter}: not mounted (nothing to do)."
        return
    }
    if ($eff -eq 'OSFMount') {
        $osf = @(
            "${env:ProgramFiles}\OSFMount\OSFMount.com",
            "${env:ProgramFiles(x86)}\OSFMount\OSFMount.com"
        ) | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
        if (-not $osf) { throw 'OSFMount.com not found' }
        # Try soft dismount first; if a process holds a handle (exit=2 access denied),
        # fall back to force dismount (-D) which closes volume forcibly.
        foreach ($opt in @('-d', '-D')) {
            $cmdLine = '"{0}" {1} -m {2}:' -f $osf, $opt, $letter
            Write-Host "Dismount-RamDisk: $cmdLine"
            $out = & cmd.exe /c $cmdLine 2>&1 | ForEach-Object { "$_" }
            $code = if ($null -ne $LASTEXITCODE) { [int]$LASTEXITCODE } else { -1 }
            Write-Host ($out -join "`n")
            Write-Host "osfmount $opt exit=$code"
            if (-not (Test-Path -LiteralPath $root)) { break }
            if ($code -eq 0) { break }
            Start-Sleep -Milliseconds 500
        }
    } elseif ($eff -eq 'ImDisk') {
        $imdisk = (Get-Command imdisk -ErrorAction SilentlyContinue).Source
        if (-not $imdisk) { throw 'ImDisk not found' }
        $cmdLine = '"{0}" -D -m {1}:' -f $imdisk, $letter
        $out = & cmd.exe /c $cmdLine 2>&1 | ForEach-Object { "$_" }
        $code = if ($null -ne $LASTEXITCODE) { [int]$LASTEXITCODE } else { -1 }
        Write-Host ($out -join "`n")
        Write-Host "imdisk -D exit=$code"
    } else {
        throw "Dismount-RamDisk: backend $eff does not support dismount"
    }
    if (Test-Path -LiteralPath $root) {
        Write-Warning "Drive ${letter}: still present after dismount (exit=$code). Process holding a handle?"
    } else {
        Write-Host "Drive ${letter}: dismounted."
    }
}

# ---- dispatch ----
if ($UninstallStartup -and -not $Disable) {
    Uninstall-StartupTask
    return
}

if (-not ($Status -or $Enable -or $Disable -or $Ensure -or $TryCreateRamDisk -or $DismountRamDisk -or $Watch -or $RingOnce -or $InstallStartup)) {
    $Status = $true
}

if ($Status) { Show-Status }

if ($TryCreateRamDisk) {
    $eff = Resolve-EffectiveBackend
    if ($eff -eq 'Dir') { throw 'TryCreateRamDisk needs OSFMount/ImDisk' }
    Ensure-Store -EffBackend $eff
    Write-Host "Drive ready: $(Test-Path $driveRoot)"
}

if ($Enable) { Enable-RamLogs }
elseif ($InstallStartup -and -not $Enable) {
    $eff = Resolve-EffectiveBackend
    Save-RamPrefs -EffBackend $eff -RamDir (Get-RamLogsDir $eff)
    Install-StartupTask
}

if ($Ensure) { Ensure-RamLogs }

if ($RingOnce) {
    $eff = Resolve-EffectiveBackend
    $null = Invoke-RingTrim -RamDir (Get-RamLogsDir $eff)
}

if ($Watch) {
    $eff = Resolve-EffectiveBackend
    $ramDir = Get-RamLogsDir $eff
    while ($true) {
        $r = Invoke-RingTrim -RamDir $ramDir
        Write-Host ("[{0}] ~{1} MB trimmed={2}" -f (Get-Date -Format 'HH:mm:ss'), $r.totalMB, $r.trimmed)
        Start-Sleep -Seconds $WatchSec
    }
}

if ($Disable) { Disable-RamLogs }

if ($DismountRamDisk) { Dismount-RamDisk }
