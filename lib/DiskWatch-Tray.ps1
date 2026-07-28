# DiskWatch Tray - 后台监控入口, 系统托盘 + Toast
# 用法: pwsh -NoProfile -WindowStyle Hidden -File lib\DiskWatch-Tray.ps1
#
# 功能:
#   - 启动后立刻在后台 runspace 运行 Start-DiskWatch
#   - 系统托盘显示图标 (绿/黄/红 表示状态)
#   - 双击托盘 = 重新启动 GUI
#   - 右键菜单: 启动/停止监控, 打开 GUI, 退出

[CmdletBinding()] param()

$ErrorActionPreference = 'Stop'
$libDir = Split-Path $MyInvocation.MyCommand.Path -Parent
$root   = Split-Path $libDir -Parent
$modPath = Join-Path $root 'DiskWatch.psm1'
Import-Module $modPath -Force
$cfg = Init-DiskWatch

# 装配 WPF / WinForms
Add-Type -AssemblyName PresentationFramework, PresentationCore, WindowsBase
Add-Type -AssemblyName System.Windows.Forms
Add-Type -AssemblyName System.Drawing

# 1) 后台监控 runspace
$monitorRS = [System.Management.Automation.Runspaces.RunspaceFactory]::CreateRunspace()
$monitorRS.ApartmentState = 'STA'
$monitorRS.ThreadOptions = 'ReuseThread'
$monitorRS.Open()

$monitorPS = [System.Management.Automation.PowerShell]::Create()
$monitorPS.Runspace = $monitorRS
$persistFlag = if ($cfg.PersistStats) { 'true' } else { 'false' }
$monitorPS.AddScript(@"
    Import-Module '$modPath' -Force
    Init-DiskWatch -UserConfig @{ PersistStats = $persistFlag } | Out-Null
    Start-DiskWatch
"@) | Out-Null
$monitorHandle = $monitorPS.BeginInvoke()
Write-WatchLog 'tray' "monitor runspace started"

# 2) 托盘图标 (状态指示)
$iconBytes = [byte[]]@(0,0,1,0,1,0,16,16,0,0,1,0,32,32,0,0,104,0,0,0,22,0,0,40,0,0,0,16,0,0,0,32,0,0,0,1,0,32,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,0,255,255,255,0,255,255,255,0,255,255,255,0,0,0,0,0,0,0,0,0,255,255,255,0,255,255,255,0,0,0,0,0,0,0,0,0,0,0,0,0,255,0,255,0)
# 简化: 直接使用系统内置绿圆图标
try {
    $icon = [System.Drawing.SystemIcons]::Information.Clone()
} catch {
    $icon = New-Object System.Drawing.Icon ([System.Drawing.SystemIcons]::Application) 16,16
}

$notify = New-Object System.Windows.Forms.NotifyIcon
$notify.Icon = $icon
$notify.Text = 'DiskWatch 监控中'
$notify.Visible = $true

# 3) 右键菜单
$menu = New-Object System.Windows.Forms.ContextMenuStrip

$mi_Gui = $menu.Items.Add('打开 GUI')
$mi_Stop = $menu.Items.Add('停止监控')
$mi_Start = $menu.Items.Add('启动监控')
$mi_Start.Enabled = $false
$mi_Sep = $menu.Items.Add('-')
$mi_Exit = $menu.Items.Add('退出')

$mi_Gui.Add_Click({
    Start-Process 'pwsh.exe' -ArgumentList @('-NoProfile','-ExecutionPolicy Bypass','-File',"`"$root\lib\DiskWatch-GUI.ps1`"")
})
$mi_Stop.Add_Click({
    if ($monitorHandle -and -not $monitorHandle.IsCompleted) {
        try { $monitorPS.Stop() } catch {}
        $notify.Text = 'DiskWatch 已停止'
        $mi_Stop.Enabled = $false
        $mi_Start.Enabled = $true
    }
})
$mi_Start.Add_Click({
    if (-not $monitorHandle -or $monitorHandle.IsCompleted) {
        $monitorPS.Commands.Clear()
        $monitorPS.AddScript("Start-DiskWatch") | Out-Null
        $monitorHandle = $monitorPS.BeginInvoke()
        $notify.Text = 'DiskWatch 监控中'
        $mi_Stop.Enabled = $true
        $mi_Start.Enabled = $false
    }
})
$mi_Exit.Add_Click({
    if ($monitorHandle -and -not $monitorHandle.IsCompleted) {
        try { $monitorPS.Stop() } catch {}
        try { $monitorPS.EndInvoke($monitorHandle) } catch {}
    }
    try { $monitorPS.Dispose() } catch {}
    try { $monitorRS.Close() } catch {}
    $notify.Visible = $false
    $notify.Dispose()
    Write-WatchLog 'tray' "exiting"
    [System.Environment]::Exit(0)
})

$notify.ContextMenuStrip = $menu
$notify.Add_DoubleClick({
    Start-Process 'pwsh.exe' -ArgumentList @('-NoProfile','-ExecutionPolicy Bypass','-File',"`"$root\lib\DiskWatch-GUI.ps1`"")
})

# 4) 双击托盘图标, 提示 + Toast
$notify.ShowBalloonTip(2000, 'DiskWatch 已启动', '高频写盘 / 扫盘监控在后台运行. 双击托盘打开 GUI.', 'Info')

# 5) 主消息循环 - WinForms Application.Run
[System.Windows.Forms.Application]::Run()
