# ACDF (Anti Codex Disk Fxxk) - 高频写盘/扫盘监控 + codex 屏蔽(需确认)
#
# 设计原则:
#   1) 监控本身写盘强度严格 < 1 KB/分钟 (只在告警时落 stats, 平时全内存)
#   2) 默认 stats 持久化 OFF, 由 GUI 用户决定是否开
#   3) 不依赖任何第三方模块, 用 PS 自带能力 (Get-Counter / Get-Process / WPF / WinRT Toast)
#
# 模块结构见 README.md

$script:DefaultConfig = @{
    # 写盘告警 (任一持续窗口超过阈值)
    WriteBytesThreshold = 5MB
    WriteIopsThreshold  = 200
    WriteSustainSec    = 3
    # 扫盘告警
    ReadBytesThreshold  = 50MB
    ReadWriteRatio      = 5
    ReadSustainSec      = 3

    SampleInterval      = 1
    TriggerProcInterval = 2
    CooldownSec         = 60

    # 路径 (Init 时填充 default)
    DataDir             = $null
    LogPath             = $null
    StatsPath           = $null
    MaxLogSizeMB        = 5

    # 持久化统计开关 (默认 OFF, 进一步零写盘)
    PersistStats        = $false
    StatSampleEveryN    = 30       # 每 N 次循环持久一次 (开启时才生效)

    # codex 屏蔽 (默认 OFF; 仅用户确认后执行, Init/query/handler 永不自动 shield)
    CodexShield         = $false
    CodexHome           = Join-Path $env:USERPROFILE '.codex'
    CodexBackupDir      = $null
    # 只屏蔽 tracing 日志库, 绝不碰 state_*.sqlite (codex 启动必需)
    CodexShieldPatterns = @('logs_*.sqlite')
    CodexScanPeriod     = 60

    # 白名单
    WhitelistPath       = $null    # Init 时填充
    Whitelist           = @()      # 进程名小写, 如 ['aria2c','qBittorrent','Thunder']
}

function Init-DiskWatch {
    param([hashtable]$UserConfig = @{})
    $script:Config = @{} + $script:DefaultConfig

    # 路径先定, 再读 config.json
    if (-not $script:Config.DataDir) {
        $script:Config.DataDir = Join-Path $env:LOCALAPPDATA 'ACDF'
    }
    $dir = $script:Config.DataDir
    if (-not (Test-Path -LiteralPath $dir)) { New-Item -ItemType Directory -Path $dir -Force | Out-Null }

    # 加载 %LOCALAPPDATA%\ACDF\config.json (若存在)
    $cfgFile = Join-Path $dir 'config.json'
    if (Test-Path -LiteralPath $cfgFile) {
        try {
            $fileCfg = Get-Content -LiteralPath $cfgFile -Raw -Encoding UTF8 | ConvertFrom-Json
            foreach ($prop in $fileCfg.PSObject.Properties) {
                if ($script:Config.ContainsKey($prop.Name)) {
                    $script:Config[$prop.Name] = $prop.Value
                }
            }
        } catch {}
    }

    # UserConfig 覆盖文件与默认
    foreach ($k in $UserConfig.Keys) { $script:Config[$k] = $UserConfig[$k] }

    if (-not $script:Config.LogPath)    { $script:Config.LogPath    = Join-Path $dir 'acdf.log' }
    if (-not $script:Config.StatsPath)  { $script:Config.StatsPath  = Join-Path $dir 'stats.jsonl' }
    if (-not $script:Config.WhitelistPath) { $script:Config.WhitelistPath = Join-Path $dir 'whitelist.json' }

    # 加载白名单
    if (Test-Path -LiteralPath $script:Config.WhitelistPath) {
        try {
            $wl = Get-Content -LiteralPath $script:Config.WhitelistPath -Raw -Encoding UTF8 | ConvertFrom-Json
            $script:Config.Whitelist = @($wl)
        } catch { $script:Config.Whitelist = @() }
    }
    $script:Config.Whitelist = @($script:Config.Whitelist | ForEach-Object { "$_".ToLower() } | Select-Object -Unique)
    if (-not $script:Config.CodexBackupDir) {
        $script:Config.CodexBackupDir = Join-Path $dir 'codex-backup'
    }
    if (-not (Test-Path -LiteralPath $script:Config.CodexBackupDir)) {
        New-Item -ItemType Directory -Path $script:Config.CodexBackupDir -Force | Out-Null
    }
    # 禁止 Init 自动 Invoke-CodexShield
    return $script:Config
}

function Write-WatchLog {
    param([string]$Level = 'INFO', [string]$Msg)
    try {
        $p = $script:Config.LogPath
        if ((Test-Path -LiteralPath $p) -and (Get-Item -LiteralPath $p).Length -gt ($script:Config.MaxLogSizeMB * 1MB)) {
            Remove-Item -LiteralPath $p -Force
        }
        $ts = (Get-Date).ToString('yyyy-MM-dd HH:mm:ss')
        Add-Content -LiteralPath $p -Value "[$ts][$Level] $Msg" -Encoding UTF8
    } catch {}
}

function Send-Toast {
    param(
        [string]$Title,
        [string]$Body,
        [string[]]$WhitelistCandidates = @()   # 这些进程名会出现 "加白名单" 按钮 (无 kill)
    )
    # 优先走 BurntToast (有按钮, 系统统一通知中心)
    if (-not $script:BurntToastChecked) {
        $script:BurntToastChecked = $true
        $script:BurntToastAvailable = $null -ne (Get-Module -ListAvailable -Name BurntToast)
        if ($script:BurntToastAvailable) {
            try { Import-Module BurntToast -ErrorAction Stop } catch { $script:BurntToastAvailable = $false }
        }
    }

    if ($script:BurntToastAvailable) {
        try {
            # 注册 AUMID DisplayName (进程须从带 AUMID 的 .lnk 启动, 左上角才会显示 DiskWatch)
            if (-not $script:AumidRegistered) {
                $script:AumidRegistered = $true
                $regBase = 'HKCU:\Software\Classes\AppUserModelId\ACDF.App'
                New-Item -Path $regBase -Force | Out-Null
                Set-ItemProperty -LiteralPath $regBase -Name 'DisplayName' -Value 'ACDF'
            }
            # 无 AppLogo = 文字贴左; Header 显示 ACDF; 仅加白按钮
            $bodyLines = @($Body -split "`n" | Where-Object { $_.Trim() } | Select-Object -First 2)
            $children = @((New-BTText -Text $Title)) + @($bodyLines | ForEach-Object { New-BTText -Text $_ })
            $bind = New-BTBinding -Children $children
            $vis = New-BTVisual -BindingGeneric $bind
            $hdr = New-BTHeader -Id 'ACDF' -Title 'ACDF'
            $btns = @()
            foreach ($proc in ($WhitelistCandidates | Select-Object -First 2)) {
                $arg = "diskwatch://whitelist?proc=$([System.Uri]::EscapeDataString($proc))"
                $btns += New-BTButton -Content "加白: $proc" -Arguments $arg -ActivationType Protocol
            }
            if ($btns.Count -gt 0) {
                $act = New-BTAction -Buttons $btns
                $content = New-BTContent -Visual $vis -Actions $act -Header $hdr
            } else {
                $content = New-BTContent -Visual $vis -Header $hdr
            }
            Submit-BTNotification -Content $content
            return
        } catch {
            Write-WatchLog 'toast' "BurntToast failed: $($_.Exception.Message), fallback to NotifyIcon"
        }
    }

    # 回退: NotifyIcon Balloon (无按钮, 但零依赖)
    try {
        Add-Type -AssemblyName System.Windows.Forms -ErrorAction SilentlyContinue
        Add-Type -AssemblyName System.Drawing -ErrorAction SilentlyContinue
        if (-not $script:NotifyIcon) {
            $script:NotifyForm = New-Object System.Windows.Forms.Form
            $script:NotifyForm.ShowInTaskbar = $false
            $script:NotifyForm.WindowState = 'Minimized'
            $script:NotifyForm.Opacity = 0
            $script:NotifyIcon = New-Object System.Windows.Forms.NotifyIcon
            $script:NotifyIcon.Icon = [System.Drawing.SystemIcons]::Information
            $script:NotifyIcon.Visible = $true
        }
        $script:NotifyIcon.ShowBalloonTip(5000, $Title, $Body, [System.Windows.Forms.ToolTipIcon]::Warning)
    } catch {
        Write-Host "[$Title] $Body" -ForegroundColor Yellow
    }
}

# ============ 白名单 (json file) ============
function Get-Whitelist {
    return @($script:Config.Whitelist)
}
function Add-Whitelist {
    [CmdletBinding()] param([Parameter(Mandatory)][string]$Name)
    $n = $Name.ToLower()
    if ($script:Config.Whitelist -notcontains $n) {
        $script:Config.Whitelist += $n
        Save-Whitelist
        Write-WatchLog 'whitelist' ("added: $n")
    }
}
function Remove-Whitelist {
    [CmdletBinding()] param([Parameter(Mandatory)][string]$Name)
    $n = $Name.ToLower()
    $script:Config.Whitelist = @($script:Config.Whitelist | Where-Object { $_ -ne $n })
    Save-Whitelist
    Write-WatchLog 'whitelist' ("removed: $n")
}
function Save-Whitelist {
    try {
        $script:Config.Whitelist | ConvertTo-Json -Compress | Set-Content -LiteralPath $script:Config.WhitelistPath -Encoding UTF8
    } catch {
        Write-WatchLog 'whitelist' ("save failed: $($_.Exception.Message)")
    }
}

function Get-DiskStatSnapshot {
    # OS 内存中的计数器, 不产生盘 I/O
    $cnt = Get-Counter -Counter `
        '\PhysicalDisk(_Total)\Disk Write Bytes/sec', `
        '\PhysicalDisk(_Total)\Disk Writes/sec', `
        '\PhysicalDisk(_Total)\Disk Read Bytes/sec' `
        -SampleInterval $script:Config.SampleInterval -MaxSamples 1 -ErrorAction SilentlyContinue
    if (-not $cnt) { return $null }
    $wb = ($cnt.CounterSamples | Where-Object Path -match 'write bytes').CookedValue
    $wi = ($cnt.CounterSamples | Where-Object Path -match 'writes/sec' ).CookedValue
    $rb = ($cnt.CounterSamples | Where-Object Path -match 'read bytes' ).CookedValue
    [PSCustomObject]@{
        Ts    = (Get-Date)
        WBps  = $wb
        WIops = $wi
        RBps  = $rb
    }
}

function Get-TopIoProcs {
    <#
        优先用法: Get-Counter '\Process(*)\IO Write Bytes/sec'
            - OS 内核维护, 零文件 I/O, 拿到每个进程用户态写速率
            - 包含走 System Cache Manager 的进程依然归到原进程名 (这才是真凶)
        回退: Get-Process 取累计差值
    #>
    param(
        [int]$Top = 5,
        [int]$Interval = 2,
        [switch]$ReadMode
    )

    $counterName = if ($ReadMode) { '\Process(*)\IO Read Bytes/sec' } else { '\Process(*)\IO Write Bytes/sec' }
    try {
        $c1 = Get-Counter -Counter $counterName -SampleInterval 1 -MaxSamples 1 -ErrorAction Stop
    } catch { $c1 = $null }

    if ($c1) {
        # 转成对象列表并排序
        $list = foreach ($s in $c1.CounterSamples) {
            if ($s.InstanceName -eq '_total' -or $s.InstanceName -eq 'idle') { continue }
            if ($s.CookedValue -le 0) { continue }
            $procName = ($s.InstanceName -split '_')[0]   # pid 后缀去掉, 取进程名
            if (-not $procName) { continue }
            [PSCustomObject]@{
                Pid     = 0   # 性能计数器实例不带 PID, 需额外匹配; 此处填 0, GUI 用名字
                Name    = $procName
                WriteMB = if (-not $ReadMode) { [math]::Round($s.CookedValue / 1MB, 2) } else { 0 }
                ReadMB  = if ($ReadMode)      { [math]::Round($s.CookedValue / 1MB, 2) } else { 0 }
                Bps     = $s.CookedValue
            }
        }
        # 对同名多实例求和
        $grouped = $list | Group-Object -Property Name | ForEach-Object {
            $sumBps = ($_.Group | Measure-Object -Property Bps -Sum).Sum
            [PSCustomObject]@{
                Pid     = 0
                Name    = $_.Name
                WriteMB = if (-not $ReadMode) { [math]::Round($sumBps / 1MB, 2) } else { 0 }
                ReadMB  = if ($ReadMode)      { [math]::Round($sumBps / 1MB, 2) } else { 0 }
            }
        } | Sort-Object { if ($ReadMode) { $_.ReadMB } else { $_.WriteMB } } -Descending |
          Select-Object -First $Top

        # 补 PID: 通过 Get-Process 把名字 -> PID 取一个 (要把多个 PID 合到一行)
        $procsById = Get-Process -ErrorAction SilentlyContinue
        foreach ($g in $grouped) {
            $matching = $procsById | Where-Object { $_.Name -eq $g.Name }
            if ($matching) {
                $g.Pid = ($matching.Id -join ',')
            }
        }
        return $grouped
    }

    # 回退: Get-Process 累计差值 (旧版实现, 准确度低)
    $s1 = Get-Process | ForEach-Object {
        [PSCustomObject]@{ Pid = $_.Id; Name = $_.Name; W = $_.IO.WriteBytes; R = $_.IO.ReadBytes }
    }
    Start-Sleep -Seconds $Interval
    $s2 = Get-Process | ForEach-Object {
        [PSCustomObject]@{ Pid = $_.Id; Name = $_.Name; W = $_.IO.WriteBytes; R = $_.IO.ReadBytes }
    }
    $res = foreach ($p2 in $s2) {
        $p1 = $s1 | Where-Object { $_.Pid -eq $p2.Pid -and $_.Name -eq $p2.Name } | Select-Object -First 1
        if ($null -ne $p1) {
            [PSCustomObject]@{
                Pid     = $p2.Pid
                Name    = $p2.Name
                WriteMB = if ($Interval -gt 0) { [math]::Round(($p2.W - $p1.W)/1MB / $Interval, 2) } else { 0 }
                ReadMB  = if ($Interval -gt 0) { [math]::Round(($p2.R - $p1.R)/1MB / $Interval, 2) } else { 0 }
            }
        }
    }
    $field = if ($ReadMode) { 'ReadMB' } else { 'WriteMB' }
    $res | Where-Object { $_.Name -and $_.$field -gt 0 } |
          Sort-Object $field -Descending |
          Select-Object -First $Top
}

function Get-RecentChangedFiles {
    param([int]$Count = 8)
    try {
        $raw = fsutil usn readjournal C: 2>$null | Select-Object -Last ($Count * 4)
        $raw | Select-String -Pattern 'FileName:\s*(.+)' |
              ForEach-Object { $_.Matches[0].Groups[1].Value } |
              Where-Object { $_ -notmatch '^\$' -and $_ -notmatch '\\\.\\' } |
              Select-Object -First $Count -Unique
    } catch { @() }
}

function Add-Stat {
    param(
        [datetime]$Ts,
        [double]$WBps, [double]$WIops, [double]$RBps,
        [System.Collections.Generic.List[object]]$TopProcs
    )
    if (-not $script:Config.PersistStats) { return }   # 默认 OFF -> 零写盘
    $rec = [ordered]@{
        ts    = $Ts.ToString('o')
        wbps  = [math]::Round($WBps, 1)
        wiops = [int]$WIops
        rbps  = [math]::Round($RBps, 1)
        top   = $TopProcs | ForEach-Object { @{ n = $_.Name; p = $_.Pid; w = $_.WriteMB; r = $_.ReadMB } }
    }
    try {
        Add-Content -LiteralPath $script:Config.StatsPath -Value (ConvertTo-Json $rec -Compress -Depth 4) -Encoding UTF8
        if ((Test-Path -LiteralPath $script:Config.StatsPath) -and `
            (Get-Item -LiteralPath $script:Config.StatsPath).Length -gt 50MB) {
            $lines = Get-Content -LiteralPath $script:Config.StatsPath -Tail 100000
            Set-Content -LiteralPath $script:Config.StatsPath -Value $lines -Encoding UTF8
        }
    } catch {}
}

function Read-Stats {
    param(
        [datetime]$Since = [datetime]::MinValue,
        [ValidateSet('minute','hour','day')][string]$Bucket = 'hour'
    )
    if (-not (Test-Path -LiteralPath $script:Config.StatsPath)) { return $null }
    $fmt = switch ($Bucket) {
        'minute' { 'yyyy-MM-dd HH:mm' }
        'hour'   { 'yyyy-MM-dd HH:00' }
        'day'    { 'yyyy-MM-dd' }
    }
    $agg = @{}
    $procAgg = @{}
    foreach ($line in Get-Content -LiteralPath $script:Config.StatsPath -Encoding UTF8) {
        if (-not $line.Trim()) { continue }
        try { $r = $line | ConvertFrom-Json -ErrorAction Stop } catch { continue }
        $t = [datetime]::Parse($r.ts)
        if ($t -lt $Since) { continue }
        $key = $t.ToString($fmt)
        if (-not $agg.ContainsKey($key)) { $agg[$key] = @{ wb=0; rb=0; iops=0; n=0 } }
        $agg[$key].wb  += $r.wbps
        $agg[$key].rb  += $r.rbps
        $agg[$key].iops += $r.wiops
        $agg[$key].n++
        if ($r.top) {
            foreach ($p in $r.top) {
                if (-not $procAgg.ContainsKey($p.n)) { $procAgg[$p.n] = @{ w=0; r=0 } }
                $procAgg[$p.n].w += $p.w
                $procAgg[$p.n].r += $p.r
            }
        }
    }
    [PSCustomObject]@{
        Buckets = $agg.Keys | Sort-Object | ForEach-Object {
            [PSCustomObject]@{
                Bucket  = $_
                AvgWbps = if ($agg[$_].n -gt 0) { [math]::Round($agg[$_].wb / $agg[$_].n, 1) } else { 0 }
                AvgRbps = if ($agg[$_].n -gt 0) { [math]::Round($agg[$_].rb / $agg[$_].n, 1) } else { 0 }
                AvgIops = if ($agg[$_].n -gt 0) { [math]::Round($agg[$_].iops / $agg[$_].n, 0) } else { 0 }
                Samples = $agg[$_].n
            }
        }
        Procs = $procAgg.Keys | ForEach-Object {
            [PSCustomObject]@{
                Name    = $_
                WriteMB = [math]::Round($procAgg[$_].w, 1)
                ReadMB  = [math]::Round($procAgg[$_].r, 1)
            }
        } | Sort-Object WriteMB -Descending
    }
}

function Test-DiskWatchConfirm {
    <#
      用户确认: GUI 可用时 MessageBox, 否则 Read-Host.
      非交互 (无控制台且无 GUI) 时拒绝, 除非调用方已 -Force 并显式确认.
    #>
    param(
        [string]$Title = 'ACDF',
        [string]$Message,
        [switch]$Force
    )
    if ($Force) { return $true }

    # 尝试 WPF/WinForms MessageBox
    try {
        Add-Type -AssemblyName PresentationFramework -ErrorAction SilentlyContinue
        $r = [System.Windows.MessageBox]::Show(
            $Message, $Title,
            [System.Windows.MessageBoxButton]::YesNo,
            [System.Windows.MessageBoxImage]::Warning
        )
        return ($r -eq [System.Windows.MessageBoxResult]::Yes)
    } catch {}

    # 控制台 Read-Host
    try {
        if ([Environment]::UserInteractive -and $Host.Name -ne 'ServerRemoteHost') {
            $ans = Read-Host "$Message [Y/N]"
            return ($ans -eq 'Y' -or $ans -eq 'y')
        }
    } catch {}

    Write-WatchLog 'codex' 'confirm refused: non-interactive without -Force'
    return $false
}

function Invoke-CodexShield {
    [CmdletBinding(SupportsShouldProcess, ConfirmImpact = 'High')]
    param(
        [switch]$DryRun,
        [switch]$Restore,
        [switch]$Force   # 调用方已完成确认后传入; 非交互路径必须 -Force
    )
    $home2 = $script:Config.CodexHome
    if (-not (Test-Path -LiteralPath $home2)) { return @() }

    if ($Restore) {
        # 确认由 Restore-DiskWatchCodex / GUI 负责; 此处 -Force 或内置确认
        $ok = Test-DiskWatchConfirm -Title 'ACDF: 还原 codex' `
            -Message "将从最新备份还原 codex 写盘文件到:`n$home2`n是否继续?" -Force:$Force
        if (-not $ok) { Write-WatchLog 'codex' 'restore cancelled by user'; return }

        $bk = $script:Config.CodexBackupDir
        if (-not (Test-Path -LiteralPath $bk)) { Write-WatchLog 'codex' 'restore: no backup dir'; return }
        $subdirs = Get-ChildItem -LiteralPath $bk -Directory | Sort-Object Name -Descending
        if (-not $subdirs) { Write-WatchLog 'codex' 'restore: no backups'; return }
        $latest = $subdirs[0].FullName
        Write-WatchLog 'codex' "restoring from $latest"
        Get-ChildItem -LiteralPath $latest -File | ForEach-Object {
            $dst = Join-Path $home2 $_.Name
            if (Test-Path -LiteralPath $dst) {
                if ((Get-Item -LiteralPath $dst) -is [System.IO.DirectoryInfo]) {
                    Remove-Item -LiteralPath $dst -Force -Recurse
                } else {
                    Set-ItemProperty -LiteralPath $dst -Name IsReadOnly -Value $false
                    Remove-Item -LiteralPath $dst -Force
                }
            }
            Copy-Item -LiteralPath $_.FullName -Destination $dst -Force
        }
        return
    }

    $matched = foreach ($pattern in $script:Config.CodexShieldPatterns) {
        Get-ChildItem -LiteralPath $home2 -Filter $pattern -File -ErrorAction SilentlyContinue
    }
    $actions = @()
    foreach ($f in $matched) {
        $p = $f.FullName
        if (Test-Path -LiteralPath $p -PathType Container) { continue }
        if ((-not (Get-Item -LiteralPath $p).PSIsContainer) -and (Get-Item -LiteralPath $p).IsReadOnly -and $f.Length -lt 10KB) { continue }
        $actions += [PSCustomObject]@{ Path = $p; Name = $f.Name; SizeMB = [math]::Round($f.Length/1MB, 2) }
    }
    if (-not $actions) { return @() }
    if ($DryRun) { return $actions }

    $names = ($actions | ForEach-Object { $_.Name }) -join ', '
    $ok = Test-DiskWatchConfirm -Title 'ACDF: codex 屏蔽' `
        -Message "将备份并占位以下 codex 文件 (会停止 codex 进程):`n$names`n是否继续?" -Force:$Force
    if (-not $ok) {
        Write-WatchLog 'codex' 'shield cancelled by user'
        return @()
    }

    $bkSub = Join-Path $script:Config.CodexBackupDir (Get-Date -Format yyyyMMdd-HHmmss)
    New-Item -ItemType Directory -Path $bkSub -Force | Out-Null

    $codexProcs = Get-Process -Name 'codex' -ErrorAction SilentlyContinue
    if ($codexProcs) {
        foreach ($p in $codexProcs) {
            try { Stop-Process -Id $p.Id -Force -ErrorAction Stop } catch {}
        }
        Write-WatchLog 'codex' ("killed codex PIDs: " + ($codexProcs.Id -join ','))
    }

    foreach ($a in $actions) {
        try {
            Copy-Item -LiteralPath $a.Path -Destination $bkSub -Force
            if ((Get-Item -LiteralPath $a.Path) -is [System.IO.FileInfo]) {
                Set-ItemProperty -LiteralPath $a.Path -Name IsReadOnly -Value $false -ErrorAction SilentlyContinue
                Remove-Item -LiteralPath $a.Path -Force
            }
            New-Item -ItemType Directory -Path $a.Path -Force | Out-Null
            Write-WatchLog 'codex' ("shielded: $($a.Name) (was $($a.SizeMB) MB)")
        } catch {
            Write-WatchLog 'codex' ("shield FAILED $($a.Name): $($_.Exception.Message)")
        }
    }

    Send-Toast -Title 'ACDF: codex 写盘已屏蔽' `
               -Body ("已占位: $names`n备份: $bkSub`nGUI 里可还原")
    return $actions
}

function Restore-DiskWatchCodex {
    [CmdletBinding()]
    param([switch]$Force)
    if (-not $Force) {
        $ok = Test-DiskWatchConfirm -Title 'ACDF: 还原 codex' `
            -Message "将从最新备份还原 codex 写盘文件. 是否继续?"
        if (-not $ok) { Write-WatchLog 'codex' 'restore cancelled by user'; return }
    }
    Invoke-CodexShield -Restore -Force
    Send-Toast -Title 'ACDF' -Body 'codex 写盘文件已从备份还原'
}

function Start-DiskWatch {
    [CmdletBinding()] param()

    # 单实例 mutex
    $createdNew = $false
    try {
        $mutex = New-Object System.Threading.Mutex($true, 'Global\ACDF.Monitor', [ref]$createdNew)
    } catch {
        Write-Host "ACDF: 无法创建单实例互斥锁: $($_.Exception.Message)"
        return
    }
    if (-not $createdNew) {
        Write-Host "ACDF: 已有监控实例在运行 (Global\ACDF.Monitor), 退出."
        Write-WatchLog 'main' 'single-instance: another monitor holds mutex, exit'
        try { $mutex.Dispose() } catch {}
        return
    }
    $script:DiskWatchMutex = $mutex

    $writeBufSize = [Math]::Max(2, [int]$script:Config.WriteSustainSec)
    $readBufSize  = [Math]::Max(2, [int]$script:Config.ReadSustainSec)
    $maxBuf       = [Math]::Max($writeBufSize, $readBufSize)
    $win = New-Object System.Collections.Queue
    $writeHit = 0; $readHit = 0
    $lastWriteAlert = [datetime]::MinValue
    $lastReadAlert  = [datetime]::MinValue
    $lastCodexScan  = [datetime]::MinValue
    $lastWlReload   = [datetime]::MinValue
    $lastCodexNotify = [datetime]::MinValue
    $firstWriteHit  = [datetime]::MinValue    # 告警窗口首次命中时刻
    $firstReadHit   = [datetime]::MinValue
    $statTick = 0
    $wlReloadPeriod = [Math]::Max(30, [int]$script:Config.CodexScanPeriod)

    Write-WatchLog 'main' ("started sample=$($script:Config.SampleInterval)s writeSustain=$writeBufSize readSustain=$readBufSize persistStats=$($script:Config.PersistStats)")

    try {
    while ($true) {
        try {
            # 白名单热加载
            if (((Get-Date) - $lastWlReload).TotalSeconds -ge $wlReloadPeriod) {
                $lastWlReload = Get-Date
                if ($script:Config.WhitelistPath -and (Test-Path -LiteralPath $script:Config.WhitelistPath)) {
                    try {
                        $wl = Get-Content -LiteralPath $script:Config.WhitelistPath -Raw -Encoding UTF8 | ConvertFrom-Json
                        $script:Config.Whitelist = @($wl | ForEach-Object { "$_".ToLower() } | Select-Object -Unique)
                    } catch {}
                }
            }

            $snap = Get-DiskStatSnapshot
            if ($null -eq $snap) { Start-Sleep -Seconds 5; continue }

            $win.Enqueue($snap)
            while ($win.Count -gt $maxBuf) { $win.Dequeue() | Out-Null }
            $writeSamples = @($win | Select-Object -Last $writeBufSize)
            $readSamples  = @($win | Select-Object -Last $readBufSize)
            $avgW = ($writeSamples | ForEach-Object { $_.WBps } | Measure-Object -Average).Average
            $avgI = ($writeSamples | ForEach-Object { $_.WIops } | Measure-Object -Average).Average
            $avgR = ($readSamples  | ForEach-Object { $_.RBps } | Measure-Object -Average).Average

            # 写盘判定 (WriteSustainSec 窗口)
            if ($avgW -gt $script:Config.WriteBytesThreshold -or $avgI -gt $script:Config.WriteIopsThreshold) {
                if ($writeHit -eq 0) { $firstWriteHit = (Get-Date) }
                $writeHit++
                $durSec = [int]((Get-Date) - $firstWriteHit).TotalSeconds
                if ($writeHit -ge $writeBufSize -and `
                    ((Get-Date) - $lastWriteAlert).TotalSeconds -gt $script:Config.CooldownSec) {
                    $tops = Get-TopIoProcs -Top 5 -Interval $script:Config.TriggerProcInterval
                    $nonWl = @($tops | Where-Object {
                        $script:Config.Whitelist -notcontains $_.Name.ToLower()
                    })
                    $displayedTops = @($nonWl | Where-Object { $_.WriteMB -ge 0.1 })

                    if ($tops.Count -gt 0 -and $displayedTops.Count -eq 0) {
                        Write-WatchLog 'SUPPRESS' "WRITE avg=$([math]::Round($avgW/1MB,1))MB/s top=$(($tops | ForEach-Object { "$($_.Name)=$($_.WriteMB)" }) -join ',') below threshold/whitelisted"
                        $lastWriteAlert = Get-Date
                    } elseif ($tops.Count -eq 0 -or $displayedTops.Count -eq 0) {
                        Write-WatchLog 'ALERT' "WRITE avg=$([math]::Round($avgW/1MB,1))MB/s iops=$([math]::Round($avgI,0)) dur=${durSec}s no-fugitive"
                        $body = "写盘 {0:N1}MB/s {1:N0}IOPS  已持续 {2}s`n未抓到发起进程 (可能走 System Cache)" -f ($avgW/1MB), $avgI, $durSec
                        Send-Toast -Title 'ACDF: 写盘告警 (真凶未抓到)' -Body $body -WhitelistCandidates @()
                        Add-Stat -Ts $snap.Ts -WBps $avgW -WIops $avgI -RBps $avgR -TopProcs $tops
                        $lastWriteAlert = Get-Date
                    } else {
                        $topCnt = $displayedTops.Count
                        $top1 = if ($topCnt -ge 1) { "$($displayedTops[0].Name) $($displayedTops[0].WriteMB)MB/s" } else { '' }
                        $top2 = if ($topCnt -ge 2) { "$($displayedTops[1].Name) $($displayedTops[1].WriteMB)MB/s" } else { '' }
                        $body = "写盘 {0:N1}MB/s 持续 {1}s" -f ($avgW/1MB), $durSec
                        if ($top1) { $body += "`nTop: $top1" }
                        if ($top2) { $body += " | $top2" }
                        $wlCands = @($displayedTops | Select-Object -First 1 | ForEach-Object { $_.Name })
                        Send-Toast -Title 'ACDF: 高频写盘' -Body $body -WhitelistCandidates $wlCands
                        Add-Stat -Ts $snap.Ts -WBps $avgW -WIops $avgI -RBps $avgR -TopProcs $displayedTops
                        $topsStr = ($displayedTops | ForEach-Object { "$($_.Name)=$($_.WriteMB)MB/s" }) -join ','
                        Write-WatchLog 'ALERT' "WRITE avg=$([math]::Round($avgW/1MB,1))MB/s iops=$([math]::Round($avgI,0)) dur=${durSec}s top=$topsStr"
                        $lastWriteAlert = Get-Date
                    }
                    $writeHit = 0
                }
            } else { $writeHit = 0; $firstWriteHit = [datetime]::MinValue }

            # 扫盘判定 (ReadSustainSec 窗口)
            if ($avgR -gt $script:Config.ReadBytesThreshold -and `
                ($avgR / [Math]::Max($avgW, 1)) -ge $script:Config.ReadWriteRatio) {
                if ($readHit -eq 0) { $firstReadHit = (Get-Date) }
                $readHit++
                $durSec = [int]((Get-Date) - $firstReadHit).TotalSeconds
                if ($readHit -ge $readBufSize -and `
                    ((Get-Date) - $lastReadAlert).TotalSeconds -gt $script:Config.CooldownSec) {
                    $tops = Get-TopIoProcs -Top 5 -Interval $script:Config.TriggerProcInterval -ReadMode
                    $nonWl = @($tops | Where-Object {
                        $script:Config.Whitelist -notcontains $_.Name.ToLower()
                    })
                    $displayedTops = @($nonWl | Where-Object { $_.ReadMB -ge 0.1 })

                    if ($tops.Count -gt 0 -and $displayedTops.Count -eq 0) {
                        Write-WatchLog 'SUPPRESS' "READ avg=$([math]::Round($avgR/1MB,1))MB/s top=$(($tops | ForEach-Object { "$($_.Name)=$($_.ReadMB)" }) -join ',') below threshold/whitelisted"
                        $lastReadAlert = Get-Date
                    } elseif ($tops.Count -eq 0 -or $displayedTops.Count -eq 0) {
                        Write-WatchLog 'ALERT' "READ avg=$([math]::Round($avgR/1MB,1))MB/s dur=${durSec}s no-fugitive"
                        $body = "扫盘 {0:N1}MB/s  已持续 {1}s`n未抓到发起进程 (可能走 System Cache)" -f ($avgR/1MB), $durSec
                        Send-Toast -Title 'ACDF: 扫盘告警 (真凶未抓到)' -Body $body -WhitelistCandidates @()
                        Add-Stat -Ts $snap.Ts -WBps $avgW -WIops $avgI -RBps $avgR -TopProcs $tops
                        $lastReadAlert = Get-Date
                    } else {
                        $topCnt = $displayedTops.Count
                        $top1 = if ($topCnt -ge 1) { "$($displayedTops[0].Name) $($displayedTops[0].ReadMB)MB/s" } else { '' }
                        $top2 = if ($topCnt -ge 2) { "$($displayedTops[1].Name) $($displayedTops[1].ReadMB)MB/s" } else { '' }
                        $body = "扫盘 读 {0:N1}MB/s 持续 {1}s" -f ($avgR/1MB), $durSec
                        if ($top1) { $body += "`nTop: $top1" }
                        if ($top2) { $body += " | $top2" }
                        $wlCands = @($displayedTops | Select-Object -First 1 | ForEach-Object { $_.Name })
                        Send-Toast -Title 'ACDF: 检测到扫盘' -Body $body -WhitelistCandidates $wlCands
                        Add-Stat -Ts $snap.Ts -WBps $avgW -WIops $avgI -RBps $avgR -TopProcs $displayedTops
                        Write-WatchLog 'ALERT' "READ avg=$([math]::Round($avgR/1MB,1))MB/s dur=${durSec}s top=$(($displayedTops | ForEach-Object { "$($_.Name)=$($_.ReadMB)MB/s" }) -join ',')"
                        $lastReadAlert = Get-Date
                    }
                    $readHit = 0
                }
            } else { $readHit = 0; $firstReadHit = [datetime]::MinValue }

            # codex 周期扫描: 仅 DryRun 检测, 发现则 Toast/log 提示, 绝不自动 shield
            if ($script:Config.CodexShield -and `
                ((Get-Date) - $lastCodexScan).TotalSeconds -gt $script:Config.CodexScanPeriod) {
                $lastCodexScan = Get-Date
                $found = Invoke-CodexShield -DryRun
                if ($found -and $found.Count -gt 0) {
                    $names = ($found | ForEach-Object { $_.Name }) -join ','
                    Write-WatchLog 'codex' ("log files detected (no auto-shield): $names")
                    if (((Get-Date) - $lastCodexNotify).TotalSeconds -gt $script:Config.CooldownSec) {
                        $lastCodexNotify = Get-Date
                        Send-Toast -Title 'ACDF: codex 日志文件' `
                            -Body "检测到 codex 写盘文件: $names`n请打开 GUI 手动屏蔽 (不会自动处理)"
                    }
                }
            }

            # stats 持久化 (默认 OFF, 需用户在 GUI 中开启)
            if ($script:Config.PersistStats) {
                $statTick++
                if ($statTick -ge $script:Config.StatSampleEveryN) {
                    $statTick = 0
                    $topLite = [System.Collections.Generic.List[object]]::new()
                    $s1 = Get-Process | Sort-Object { $_.IO.WriteBytes } -Descending | Select-Object -First 5
                    Start-Sleep -Milliseconds 100
                    foreach ($p in $s1) {
                        $p2 = Get-Process -Id $p.Id -ErrorAction SilentlyContinue
                        if ($p2) {
                            $topLite.Add([PSCustomObject]@{
                                Name    = $p2.Name; Pid = $p2.Id
                                WriteMB = [math]::Round(($p2.IO.WriteBytes - $p.IO.WriteBytes)/1MB, 2)
                                ReadMB  = [math]::Round(($p2.IO.ReadBytes  - $p.IO.ReadBytes )/1MB, 2)
                            })
                        }
                    }
                    Add-Stat -Ts $snap.Ts -WBps $snap.WBps -WIops $snap.WIops -RBps $snap.RBps -TopProcs $topLite
                }
            }
        } catch {
            $msg = $_.Exception.Message + "`n" + $_.ScriptStackTrace
            Write-WatchLog 'ERR' $msg
            Write-Host "[$((Get-Date).ToString('HH:mm:ss'))] DiskWatch loop err: $msg" -ForegroundColor Red
            Start-Sleep -Seconds 5
        }
    }
    } finally {
        try {
            if ($script:DiskWatchMutex) {
                $script:DiskWatchMutex.ReleaseMutex()
                $script:DiskWatchMutex.Dispose()
                $script:DiskWatchMutex = $null
            }
        } catch {}
    }
}

Export-ModuleMember -Function Init-DiskWatch, Start-DiskWatch, Get-DiskStatSnapshot, `
                              Get-TopIoProcs, Read-Stats, Invoke-CodexShield, Restore-DiskWatchCodex, `
                              Send-Toast, Write-WatchLog, Get-Whitelist, Add-Whitelist, Remove-Whitelist
