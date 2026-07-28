# DiskWatch GUI (WPF)
# 入口: pwsh -NoProfile -ExecutionPolicy Bypass -File lib\DiskWatch-GUI.ps1

[CmdletBinding()] param()

$ErrorActionPreference = 'Stop'
$libDir = Split-Path $MyInvocation.MyCommand.Path -Parent
$root   = Split-Path $libDir -Parent
$modPath = Join-Path $root 'DiskWatch.psm1'
if (-not (Test-Path -LiteralPath $modPath)) { throw "DiskWatch.psm1 不存在: $modPath" }

# 加载模块
Import-Module $modPath -Force
$cfg = Init-DiskWatch

# WPF 装配
Add-Type -AssemblyName PresentationFramework, PresentationCore, WindowsBase, System.Xaml

$xamlPath = Join-Path $libDir 'DiskWatch-GUI.xaml'
$xamlXml = Get-Content -LiteralPath $xamlPath -Raw -Encoding UTF8
$reader = [System.Xml.XmlReader]::Create([System.IO.StringReader]::new($xamlXml))
$window = [System.Windows.Markup.XamlReader]::Load($reader)
$reader.Close()

# ---- 控件引用 ----
$ui = @{}
$ui.StatusDot    = $window.FindName('StatusDot')
$ui.StatusText   = $window.FindName('StatusText')
$ui.StatusSub    = $window.FindName('StatusSubtext')
$ui.BtnStart     = $window.FindName('BtnStart')
$ui.BtnStop      = $window.FindName('BtnStop')
$ui.BtnShield    = $window.FindName('BtnShield')
$ui.BtnRestore   = $window.FindName('BtnRestore')
$ui.ChkPersist   = $window.FindName('ChkPersist')
$ui.WbpsText     = $window.FindName('WbpsText')
$ui.WbpsDetail   = $window.FindName('WbpsDetail')
$ui.RbpsText     = $window.FindName('RbpsText')
$ui.RbpsDetail   = $window.FindName('RbpsDetail')
$ui.AlertsText   = $window.FindName('AlertsText')
$ui.AlertsDetail = $window.FindName('AlertsDetail')
$ui.ProcList     = $window.FindName('ProcList')
$ui.ProcHint     = $window.FindName('ProcHint')
$ui.BucketCombo  = $window.FindName('BucketCombo')
$ui.RangeCombo   = $window.FindName('RangeCombo')
$ui.BucketList   = $window.FindName('BucketList')
$ui.BtnRefresh   = $window.FindName('BtnRefresh')
$ui.HistProcList = $window.FindName('HistProcList')
$ui.BtnRefreshProcs = $window.FindName('BtnRefreshProcs')
$ui.WlInput      = $window.FindName('WlInput')
$ui.BtnWlAdd     = $window.FindName('BtnWlAdd')
$ui.BtnWlRemove  = $window.FindName('BtnWlRemove')
$ui.BtnWlReload  = $window.FindName('BtnWlReload')
$ui.WlList       = $window.FindName('WlList')
$ui.CodexDirText = $window.FindName('CodexDirText')
$ui.LogPathText  = $window.FindName('LogPathText')

# ---- 全局状态 ----
$script:MonitorRS    = $null           # 后台监控 runspace
$script:MonitorPS   = $null           # PowerShell 实例
$script:MonitorHandle = $null
$script:MonitorAlerts = @{ write = 0; read = 0; lastAlertMax = 0 }
$script:LastSamples = @()             # 最近一段的快照, UI 渲染用
$script:StatsCheckpoint = [datetime]::MinValue
$script:ToastAppId = 'DiskWatch'

# ---- 工具 ----
function Format-Mbps {
    param([double]$bps)
    if ($bps -ge 1MB) { "{0:N1} MB/s" -f ($bps / 1MB) }
    else { "{0:N0} KB/s" -f ($bps / 1KB) }
}

function Update-Window {
    param([scriptblock]$Do)
    if ($window.Dispatcher.CheckAccess()) {
        & $Do
    } else {
        $window.Dispatcher.Invoke([Action]$Do, 'Normal') | Out-Null
    }
}

# ---- 启动监控 ----
function Start-Monitor {
    Write-Host "Starting monitor runspace..."
    $rs = [System.Management.Automation.Runspaces.RunspaceFactory]::CreateRunspace()
    $rs.ApartmentState = 'STA'
    $rs.ThreadOptions = 'ReuseThread'
    $rs.Open()

    # 注入模块路径到 runspace sessionstate
    $ps = [System.Management.Automation.PowerShell]::Create()
    $ps.Runspace = $rs

    $persistFlag = if ($ui.ChkPersist.IsChecked) { $true } else { $false }
    $ps.AddScript(@"
        Import-Module '$modPath' -Force
        `$cfg = Init-DiskWatch -UserConfig @{ PersistStats = `$$persistFlag }
        Set-Variable -Name DiskWatch_GuiSyncHash -Scope Global -Value `$null
        Start-DiskWatch
"@) | Out-Null

    $script:MonitorRS = $rs
    $script:MonitorPS = $ps
    $script:MonitorHandle = $ps.BeginInvoke()

    $ui.StatusDot.Fill = '#22C55E'
    $ui.StatusText.Text = '监控运行中'
    $ui.StatusSub.Text  = "采样 $($cfg.SampleInterval)s · 持续窗口 $($cfg.WriteSustainSec)s · 冷却 $($cfg.CooldownSec)s"
    $ui.BtnStart.IsEnabled = $false
    $ui.BtnStop.IsEnabled  = $true
    Write-WatchLog 'GUI' "monitor started (PersistStats=$persistFlag)"
}

function Stop-Monitor {
    if ($script:MonitorHandle) {
        try { $script:MonitorPS.Stop() } catch {}
        try { $script:MonitorPS.EndInvoke($script:MonitorHandle) } catch {}
        try { $script:MonitorPS.Dispose() } catch {}
        try { $script:MonitorRS.Close() } catch {}
        $script:MonitorHandle = $null
        $script:MonitorPS = $null
        $script:MonitorRS = $null
    }
    $ui.StatusDot.Fill = '#EF4444'
    $ui.StatusText.Text = '监控已停止'
    $ui.StatusSub.Text  = "点击 启动监控 继续"
    $ui.BtnStart.IsEnabled = $true
    $ui.BtnStop.IsEnabled  = $false
    Write-WatchLog 'GUI' 'monitor stopped'
}

# ---- 实时面板刷新 ----
function Update-Realtime {
    try {
        $snap = Get-DiskStatSnapshot
        if ($null -eq $snap) { return }
        Update-Window {
            $ui.WbpsText.Text   = Format-Mbps $snap.WBps
            $ui.WbpsDetail.Text = "{0:N0} IOPS" -f $snap.WIops
            $ui.RbpsText.Text   = Format-Mbps $snap.RBps
            $ratio = if ($snap.WBps -gt 0) { [math]::Round($snap.RBps / [Math]::Max($snap.WBps,1), 2) } else { 0 }
            $ui.RbpsDetail.Text = "读/写 $ratio"
        }
    } catch {}
}

function Update-ProcList {
    # 取 1 秒窗口的 Top 进程差值
    try {
        $tops = Get-TopIoProcs -Top 8 -Interval 1 -ErrorAction SilentlyContinue
        if (-not $tops) { return }
        $list = $tops | ForEach-Object {
            [PSCustomObject]@{
                Name    = $_.Name
                Pid     = $_.Pid
                WriteMB = $_.WriteMB
                ReadMB  = $_.ReadMB
            }
        }
        Update-Window {
            $ui.ProcList.ItemsSource = $list
            $ui.ProcHint.Text = "{0} 进程 / 写盘 Top {1}" -f $list.Count, $list.Count
        }
    } catch {}
}

function Update-AlertsBadge {
    try {
        $records = Read-Stats -Since (Get-Date).Date -Bucket hour
        if (-not $records) { return }
        $wbTotal = 0
        $rbTotal = 0
        foreach ($b in $records.Buckets) {
            $wbTotal += $b.AvgWbps
            $rbTotal += $b.AvgRbps
        }
        Update-Window {
            $ui.AlertsText.Text = "$($script:MonitorAlerts.write + $script:MonitorAlerts.read)"
            $ui.AlertsDetail.Text = "写 $($script:MonitorAlerts.write) · 扫 $($script:MonitorAlerts.read)"
        }
    } catch {}
}

function Refresh-Buckets {
    try {
        $since = switch ($ui.RangeCombo.SelectedIndex) {
            0 { (Get-Date).Date }
            1 { (Get-Date).AddDays(-7) }
            2 { (Get-Date).AddDays(-30) }
            3 { [datetime]::MinValue }
            default { (Get-Date).Date }
        }
        $bucket = switch ($ui.BucketCombo.SelectedIndex) {
            0 { 'minute' } 1 { 'hour' } 2 { 'day' } default { 'hour' }
        }
        $r = Read-Stats -Since $since -Bucket $bucket
        if (-not $r) {
            Update-Window { $ui.BucketList.ItemsSource = @(); $ui.HistProcList.ItemsSource = @() }
            return
        }
        $bView = $r.Buckets | ForEach-Object {
            [PSCustomObject]@{
                Bucket   = $_.Bucket
                AvgWbps  = [math]::Round($_.AvgWbps/1MB, 2)   # MB/s
                AvgRbps  = [math]::Round($_.AvgRbps/1MB, 2)
                AvgIops  = $_.AvgIops
                Samples  = $_.Samples
            }
        }
        $pView = $r.Procs | Select-Object -First 20 | ForEach-Object {
            [PSCustomObject]@{
                Name    = $_.Name
                WriteMB = $_.WriteMB
                ReadMB  = $_.ReadMB
            }
        }
        Update-Window {
            $ui.BucketList.ItemsSource   = $bView
            $ui.HistProcList.ItemsSource = $pView
        }
    } catch { Update-Window { $ui.BucketList.ItemsSource = @() } }
}

function Refresh-Whitelist {
    $wl = Get-Whitelist
    $running = Get-Process | Select-Object -ExpandProperty Name -Unique | ForEach-Object { $_.ToLower() }
    $view = foreach ($name in $wl) {
        [PSCustomObject]@{
            Name   = $name
            Status = if ($running -contains $name) { '运行中' } else { '未运行' }
        }
    }
    Update-Window { $ui.WlList.ItemsSource = $view }
}

# ---- 事件 ----
$ui.BtnStart.Add_Click({ Start-Monitor })
$ui.BtnStop.Add_Click({ Stop-Monitor })
$ui.BtnShield.Add_Click({
    $preview = Invoke-CodexShield -DryRun
    if (-not $preview -or $preview.Count -eq 0) {
        [System.Windows.MessageBox]::Show("没有需要屏蔽的新文件.","codex 屏蔽", 'OK', 'Information') | Out-Null
        return
    }
    $names = ($preview | ForEach-Object { $_.Name }) -join ', '
    $confirm = [System.Windows.MessageBox]::Show(
        "将备份并占位以下 codex 文件 (会停止 codex 进程):`n$names`n是否继续?",
        "确认 codex 屏蔽", 'YesNo', 'Warning')
    if ($confirm -ne [System.Windows.MessageBoxResult]::Yes) { return }
    $new = Invoke-CodexShield -Force
    if ($new) {
        [System.Windows.MessageBox]::Show(
        "已屏蔽: $(($new | ForEach-Object { $_.Name }) -join ', ')",
        "codex 屏蔽", 'OK', 'Information') | Out-Null
    } else {
        [System.Windows.MessageBox]::Show("没有需要屏蔽的新文件.","codex 屏蔽", 'OK', 'Information') | Out-Null
    }
})
$ui.BtnRestore.Add_Click({
    $confirm = [System.Windows.MessageBox]::Show(
        "将从最新备份还原 codex 写盘文件. 是否继续?",
        "确认还原", 'YesNo', 'Warning')
    if ($confirm -ne [System.Windows.MessageBoxResult]::Yes) { return }
    Restore-DiskWatchCodex -Force
    [System.Windows.MessageBox]::Show("已从备份还原 codex 写盘文件.","还原", 'OK', 'Information') | Out-Null
})
$ui.ChkPersist.Add_Checked({
    $script:Config.PersistStats = $true
    if ($script:Config.DataDir) {
        $script:Config.WhitelistPath = Join-Path $script:Config.DataDir 'whitelist.json'
    }
    Write-WatchLog 'GUI' "PersistStats -> true"
})
$ui.ChkPersist.Add_Unchecked({
    $script:Config.PersistStats = $false
    Write-WatchLog 'GUI' "PersistStats -> false"
})
$ui.BtnRefresh.Add_Click({ Refresh-Buckets })
$ui.BtnRefreshProcs.Add_Click({ Refresh-Buckets })  # 同一份数据, 共享刷新

$ui.BtnWlAdd.Add_Click({
    $name = $ui.WlInput.Text.Trim()
    if (-not $name) { return }
    Add-Whitelist -Name $name
    $ui.WlInput.Text = ''
    Refresh-Whitelist
})
$ui.BtnWlRemove.Add_Click({
    $sel = $ui.WlList.SelectedItem
    if ($sel) {
        Remove-Whitelist -Name $sel.Name
        Refresh-Whitelist
    }
})
$ui.BtnWlReload.Add_Click({ Refresh-Whitelist })

# 进程列表中"加白"按钮 (DataTemplate Click)
$OnAddWhitelistClick = {
    param($s, $e)
    $row = $s.DataContext
    if ($row -and $row.Name) {
        Add-Whitelist -Name $row.Name
        Refresh-Whitelist
        [System.Windows.MessageBox]::Show("已将 $($row.Name) 加入白名单.","白名单", 'OK', 'Information') | Out-Null
    }
}
# DataTemplate 内 Click 必须用 Add_Click 注册 (XAML Click= 字符串只能调首层 method)
# 所以 XAML 中写的 Click="OnAddWhitelistClick" 实际无效, 我们这里用 Loaded 时遍历挂事件:
# 简化: 改用按钮 Click 的 Tag 必须能被获取 -> 用 AttachedProperty
# 折中: 提供"右键 -> 加白" 菜单

$ui.ProcList.Add_MouseRightButtonDown({
    param($src,$e)
    if ($e.RightButton -eq 'Right') {
        $row = $ui.ProcList.SelectedItem
        if ($row) {
            Add-Whitelist -Name $row.Name
            Refresh-Whitelist
        }
    }
})

# 确保 OnAddWhitelistClick 函数被引用 (XAML Click="OnAddWhitelistClick" 在 PS 中走不通)
$null = $OnAddWhitelistClick

# ---- 启动默认状态 ----
$ui.ChkPersist.IsChecked = $cfg.PersistStats
$ui.CodexDirText.Text = $cfg.CodexBackupDir
$ui.LogPathText.Text  = $cfg.LogPath

# ---- 启动后再刷新 ----
Refresh-Whitelist
Refresh-Buckets

# ---- UI 后台刷新定时器 ----
$uiTimer = [System.Windows.Threading.DispatcherTimer]::new()
$uiTimer.Interval = [TimeSpan]::FromSeconds(2)
$uiTimer.Add_Tick({
    Update-Realtime
    Update-ProcList
})
$uiTimer.Start()

$histTimer = [System.Windows.Threading.DispatcherTimer]::new()
$histTimer.Interval = [TimeSpan]::FromSeconds(15)
$histTimer.Add_Tick({
    Update-AlertsBadge
    try { Refresh-Whitelist } catch {}
})
$histTimer.Start()

# ---- 窗口关闭清理 ----
$window.Add_Closed({
    $uiTimer.Stop()
    $histTimer.Stop()
    Stop-Monitor
})

# ---- 显示窗口 ----
$null = $window.ShowDialog()
