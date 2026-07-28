# ACDF 部署器 (用户安装 / 卸载)
#
# 用法 (普通用户权限即可):
#   pwsh -File Install.ps1                  # 交互式向导, 推荐
#   pwsh -File Install.ps1 -Silent -Persist # 静默安装并开启 PersistStats
#   pwsh -File Install.ps1 -Uninstall       # 卸载

[CmdletBinding()]
param(
    [switch]$Silent,
    [switch]$Persist,
    [switch]$Uninstall,
    [switch]$NoScheduledTask,
    [switch]$NoTray            # 不创建开机自启, 仅 GUI
)

$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot
$taskName = 'ACDF-Monitor'
$trayTaskName = 'ACDF-Tray'

# ============ scene helpers ============
function Write-Step([string]$msg) { Write-Host "  - $msg" -ForegroundColor Cyan }
function Write-Ok([string]$msg)  { Write-Host "  + $msg" -ForegroundColor Green }

# 1) 把 diskwatch:// 协议注册到 HKEY_CURRENT_USER\Software\Classes\diskwatch
function Register-Protocol {
    $handlerPath = Join-Path $root 'lib\handler-whitelist.ps1'
    if (-not (Test-Path -LiteralPath $handlerPath)) { throw "handler 不存在: $handlerPath" }
    $cmd = "pwsh -NoProfile -WindowStyle Hidden -ExecutionPolicy Bypass -File `"$handlerPath`" -Uri `"%1`""

    $regBase = 'HKCU:\Software\Classes\diskwatch'
    New-Item -Path $regBase -Force | Out-Null
    Set-ItemProperty -LiteralPath $regBase -Name '(Default)' -Value 'URL:ACDF whitelist handler'
    Set-ItemProperty -LiteralPath $regBase -Name 'URL Protocol' -Value ''
    New-Item -Path "$regBase\shell\open\command" -Force | Out-Null
    Set-ItemProperty -LiteralPath "$regBase\shell\open\command" -Name '(Default)' -Value $cmd
    Write-Ok "注册 diskwatch:// -> $handlerPath"
}

function Install-ToastModule {
    # BurntToast 不存在则装 (用户级, 无需管理员)
    if (Get-Module -ListAvailable -Name BurntToast) {
        Write-Step "BurntToast 已安装"
        return
    }
    if (-not $Silent) {
        Write-Host ""
        Write-Host "Toast 加白名单按钮需要 BurntToast 模块 (PowerShellGallery, 用户级)" -ForegroundColor Yellow
        $ans = Read-Host "  安装 BurntToast? [Y/N] (默认=Y)"
        if ($ans -eq 'N' -or $ans -eq 'n') {
            Write-Step "已跳过 BurntToast 安装, 通知将走 NotifyIcon 回退 (无按钮)"
            return
        }
    }
    try {
        Write-Step "安装 BurntToast (CurrentUser)..."
        Install-Module BurntToast -Scope CurrentUser -Force -AllowClobber -SkipPublisherCheck -ErrorAction Stop
        Write-Ok "BurntToast 安装成功"
    } catch {
        Write-Warning "BurntToast 安装失败: $($_.Exception.Message)"
        Write-Warning "通知将回退到 NotifyIcon (无按钮)"
    }
}

function Unregister-Protocol {
    Remove-Item -LiteralPath 'HKCU:\Software\Classes\diskwatch' -Recurse -Force -ErrorAction SilentlyContinue
    Write-Step "已移除 diskwatch:// 协议注册"
}

# 2) 计划任务: 开机自动启动 ACDF-Run.ps1
function Ensure-DiskWatchShortcut {
    # 带 AUMID 的 .lnk: 从它启动, Toast 左上角才显示 DiskWatch (无需重启系统)
    $assets = Join-Path $root 'assets'
    if (-not (Test-Path -LiteralPath $assets)) { New-Item -ItemType Directory -Path $assets -Force | Out-Null }
    $lnk = Join-Path $assets 'ACDF.lnk'
    $run = Join-Path $root 'ACDF-Run.ps1'
    $pwsh = (Get-Command pwsh -ErrorAction SilentlyContinue).Source
    if (-not $pwsh) { $pwsh = 'pwsh.exe' }
    $ico = Join-Path $assets 'icon.ico'

    $w = New-Object -ComObject WScript.Shell
    $s = $w.CreateShortcut($lnk)
    $s.TargetPath = $pwsh
    $s.Arguments = "-NoProfile -ExecutionPolicy Bypass -WindowStyle Minimized -File `"$run`""
    $s.WorkingDirectory = $root
    $s.Description = 'ACDF'
    if (Test-Path -LiteralPath $ico) { $s.IconLocation = $ico }
    $s.Save()

    # 写 System.AppUserModel.ID 到 .lnk
    try {
        $code = @'
using System;using System.Runtime.InteropServices;
[ComImport,Guid("886D8EEB-8CF2-4446-8D02-CDBA1DBDCF99"),InterfaceType(ComInterfaceType.InterfaceIsIUnknown)]
interface IPropertyStore{int GetCount(out uint c);int GetAt(uint i,out PROPERTYKEY k);int GetValue(ref PROPERTYKEY k,out PropVariant v);int SetValue(ref PROPERTYKEY k,ref PropVariant v);int Commit();}
[StructLayout(LayoutKind.Sequential,Pack=4)]struct PROPERTYKEY{public Guid fmtid;public uint pid;}
[StructLayout(LayoutKind.Sequential)]struct PropVariant{public ushort vt;public ushort w1,w2,w3;public IntPtr p;public int p2;}
public static class DWLnk{
  [DllImport("shell32.dll",CharSet=CharSet.Unicode,PreserveSig=false)]
  static extern void SHGetPropertyStoreFromParsingName(string path,IntPtr pbc,uint flags,[MarshalAs(UnmanagedType.LPStruct)]Guid riid,out IPropertyStore ppv);
  public static void Set(string lnk,string appId){
    var key=new PROPERTYKEY{fmtid=new Guid("9F4C2855-9F79-4B39-A8D0-E1D42DE1D5F3"),pid=5};
    IPropertyStore store; SHGetPropertyStoreFromParsingName(lnk,IntPtr.Zero,2,typeof(IPropertyStore).GUID,out store);
    var pv=new PropVariant{vt=31}; pv.p=Marshal.StringToCoTaskMemUni(appId);
    store.SetValue(ref key,ref pv); store.Commit(); Marshal.FreeCoTaskMem(pv.p);
  }
}
'@
        Add-Type -TypeDefinition $code -ErrorAction SilentlyContinue
        [DWLnk]::Set($lnk, 'ACDF.App')
    } catch {
        Write-Warning "AUMID 写入快捷方式失败: $($_.Exception.Message)"
    }

    $reg = 'HKCU:\Software\Classes\AppUserModelId\ACDF.App'
    New-Item -Path $reg -Force | Out-Null
    Set-ItemProperty -LiteralPath $reg -Name 'DisplayName' -Value 'ACDF'
    if (Test-Path -LiteralPath $ico) { Set-ItemProperty -LiteralPath $reg -Name 'IconUri' -Value $ico }
    Write-Ok "快捷方式 (AUMID=ACDF.App): $lnk"
    return $lnk
}

function Get-AcdfDaemonPath {
    $release = Join-Path $root 'rust\target\release\acdf-daemon.exe'
    $debug = Join-Path $root 'rust\target\debug\acdf-daemon.exe'
    if (Test-Path -LiteralPath $release) { return $release }
    if (Test-Path -LiteralPath $debug) { return $debug }
    return $null
}

function Get-AcdfGuiPath {
    $release = Join-Path $root 'rust\target\release\acdf-gui.exe'
    $debug = Join-Path $root 'rust\target\debug\acdf-gui.exe'
    if (Test-Path -LiteralPath $release) { return $release }
    if (Test-Path -LiteralPath $debug) { return $debug }
    return $null
}

function Register-ScheduledTaskDiskWatch {
    param([bool]$EnablePersist)
    $null = $EnablePersist  # config.json handles persist; daemon reads it

    $daemon = Get-AcdfDaemonPath
    if (-not $daemon) {
        Write-Warning "未找到 acdf-daemon.exe，请先: cd rust; cargo build -p disk-watch-daemon --release"
        Write-Warning "回退: 使用 ACDF-Run.ps1"
        $run = Join-Path $root 'ACDF-Run.ps1'
        $action = New-ScheduledTaskAction -Execute 'pwsh.exe' -Argument "-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File `"$run`""
    } else {
        # 直接启动 Rust daemon (进程内 AUMID → Toast 发送者为 ACDF)
        $action = New-ScheduledTaskAction -Execute $daemon -WorkingDirectory (Split-Path $daemon -Parent)
        Write-Ok "监控目标: $daemon"
    }

    $trigger = New-ScheduledTaskTrigger -AtLogOn -User "$env:USERDOMAIN\$env:USERNAME"
    $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries `
        -DontStopIfGoingOnBatteries -StartWhenAvailable -RestartCount 3 -RestartInterval (New-TimeSpan -Minutes 1)
    $principal = New-ScheduledTaskPrincipal -UserId $env:USERNAME -LogonType Interactive -RunLevel Limited

    try {
        $existing = Get-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue
        if ($existing) {
            Unregister-ScheduledTask -TaskName $taskName -Confirm:$false
            Write-Step "覆盖旧的 ACDF 监控任务"
        }
        Register-ScheduledTask -TaskName $taskName -Action $action -Trigger $trigger `
            -Settings $settings -Principal $principal -Force | Out-Null
        Write-Ok "已注册计划任务: $taskName (开机自启)"
        Start-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue
        # Also start daemon now if not running
        if ($daemon -and -not (Get-Process -Name acdf-daemon -ErrorAction SilentlyContinue)) {
            Start-Process -FilePath $daemon -WorkingDirectory (Split-Path $daemon -Parent) -WindowStyle Hidden
            Write-Step "已启动 daemon"
        }
    } catch {
        Write-Warning "计划任务注册失败: $($_.Exception.Message)"
    }
}

function Unregister-ScheduledTaskDiskWatch {
    foreach ($name in @($taskName, $trayTaskName)) {
        $existing = Get-ScheduledTask -TaskName $name -ErrorAction SilentlyContinue
        if ($existing) {
            Unregister-ScheduledTask -TaskName $name -Confirm:$false
            Write-Step "已删除计划任务: $name"
        }
    }
}

# 3) 开始菜单快捷方式
function New-Shortcut {
    param([string]$Path, [string]$Target, [string]$Args = '')
    $shellApp = New-Object -ComObject WScript.Shell
    $shellApp.CreateShortcut($Path) | ForEach-Object {
        $_.TargetPath = $Target
        $_.Arguments  = $Args
        $_.IconLocation = "$Target,0"
        $_.Save()
        Write-Ok "已创建快捷方式: $Path"
    }
}

function Install-Shortcuts {
    $menuDir = Join-Path ([Environment]::GetFolderPath('Programs')) 'ACDF'
    if (-not (Test-Path -LiteralPath $menuDir)) { New-Item -ItemType Directory -Path $menuDir -Force | Out-Null }

    $guiExe = Get-AcdfGuiPath
    $daemon = Get-AcdfDaemonPath
    $cli = Join-Path $root 'rust\target\release\acdf.exe'
    if (-not (Test-Path $cli)) { $cli = Join-Path $root 'rust\target\debug\acdf.exe' }
    $runScript = Join-Path $root 'ACDF-Run.ps1'
    $queryScript = Join-Path $root 'query.ps1'
    $legacyGui = Join-Path $root 'lib\DiskWatch-GUI.ps1'

    if ($guiExe) {
        New-Shortcut -Path (Join-Path $menuDir 'ACDF.lnk') -Target $guiExe
        New-Shortcut -Path (Join-Path $menuDir 'ACDF 控制台.lnk') -Target $guiExe
    } elseif (Test-Path -LiteralPath $legacyGui) {
        New-Shortcut -Path (Join-Path $menuDir 'ACDF GUI (PS 旧版).lnk') `
                    -Target 'pwsh.exe' `
                    -Args "-NoProfile -ExecutionPolicy Bypass -File `"$legacyGui`""
    }

    if ($daemon) {
        New-Shortcut -Path (Join-Path $menuDir 'ACDF 监控服务.lnk') -Target $daemon
    } else {
        New-Shortcut -Path (Join-Path $menuDir 'ACDF 监控服务.lnk') `
                    -Target 'pwsh.exe' `
                    -Args "-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File `"$runScript`""
    }

    if (Test-Path -LiteralPath $cli) {
        New-Shortcut -Path (Join-Path $menuDir 'ACDF 状态.lnk') -Target $cli -Args "status"
    }
    if (Test-Path -LiteralPath $queryScript) {
        New-Shortcut -Path (Join-Path $menuDir '查询历史.lnk') `
                    -Target 'pwsh.exe' `
                    -Args "-NoProfile -ExecutionPolicy Bypass -File `"$queryScript`""
    }
    return $menuDir
}

function Uninstall-Shortcuts {
    $menuDir = Join-Path ([Environment]::GetFolderPath('Programs')) 'ACDF'
    if (Test-Path -LiteralPath $menuDir) {
        Remove-Item -LiteralPath $menuDir -Recurse -Force
        Write-Step "已删除开始菜单 ACDF 目录"
    }
}

# ============ 主流程 ============
if ($Uninstall) {
    Write-Host "ACDF 卸载中..." -ForegroundColor Yellow
    Unregister-ScheduledTaskDiskWatch
    Unregister-Protocol
    Uninstall-Shortcuts
    Write-Host ""
    Write-Host "卸载完成. 数据文件保留在:`n  $env:LOCALAPPDATA\ACDF`n如需彻底删除, 手动删除该目录." -ForegroundColor Green
    return
}

Write-Host "ACDF 部署" -ForegroundColor Green
Write-Host "源代码目录: $root"
Write-Host ""

if (-not $Silent -and -not $Persist) {
    Write-Host "是否开启历史统计持久化?" -ForegroundColor Yellow
    Write-Host "  开启: 每 30s 落地一条记录(~600 字节/分钟, 一年~200MB)"
    Write-Host "        GUI 与 query.ps1 才能查到历史"
    Write-Host "  不开启: 监控自身零写盘, 但你查不到历史"
    $answer = Read-Host "  开启统计持久化? [Y/N] (默认=Y)"
    $Persist = ($answer -ne 'N' -and $answer -ne 'n')
}

# codex_notify: 仅 toast 提示；codex_auto_guard: 退出后硬屏蔽 + 建议用 tools/codex-acdf.ps1 启动
if (-not $Silent) {
    Write-Host ""
    Write-Host "是否开启 codex 日志文件检测提示? (仅通知)" -ForegroundColor Yellow
    $shield = Read-Host "  开启提示? [Y/N] (默认=N)"
    $shieldOn = ($shield -eq 'Y' -or $shield -eq 'y')
    Write-Host ""
    Write-Host "是否开启 Codex 自动守卫? (退出后硬屏蔽 logs；启动请用 tools\codex-acdf.ps1 先解锁)" -ForegroundColor Yellow
    $ag = Read-Host "  开启自动守卫? [Y/N] (默认=N)"
    $autoGuard = ($ag -eq 'Y' -or $ag -eq 'y')
} else {
    $shieldOn = $false
    $autoGuard = $false
}

Write-Host ""
Write-Step "0. (可选) BurntToast — 仅 handler 反馈 toast 可能用到; daemon 用原生 WinRT"
if (-not $Silent) { Install-ToastModule } else { Write-Step "静默安装跳过 BurntToast 提示" }

Write-Step "1. 注册 diskwatch:// 协议 (Toast 加白/杀进程按钮)"
Register-Protocol

Write-Step "2. 计划任务 / 开机自启 (Rust daemon)"
if (-not $NoScheduledTask) {
    Register-ScheduledTaskDiskWatch -EnablePersist $Persist
} else {
    Write-Step "已跳过 (-NoScheduledTask)"
}

Write-Step "3. 开始菜单快捷方式"
$menuDir = Install-Shortcuts

Write-Step "4. 写入配置 %LOCALAPPDATA%\ACDF\config.json"
$cfgDir = Join-Path $env:LOCALAPPDATA 'ACDF'
if (-not (Test-Path -LiteralPath $cfgDir)) { New-Item -ItemType Directory -Path $cfgDir -Force | Out-Null }
$cfgPath = Join-Path $cfgDir 'config.json'
# Merge: do not clobber unknown keys if file exists
$cfgObj = [ordered]@{
    persist_stats     = [bool]$Persist
    codex_notify      = [bool]$shieldOn
    codex_auto_guard  = [bool]$autoGuard
    InstalledAt       = (Get-Date).ToString('o')
    InstallDir        = $root
}
if (Test-Path -LiteralPath $cfgPath) {
    try {
        $old = Get-Content -LiteralPath $cfgPath -Raw -Encoding UTF8 | ConvertFrom-Json
        foreach ($p in $old.PSObject.Properties) {
            if (-not $cfgObj.Contains($p.Name) -and $p.Name -notin @('CodexShield','PersistStats')) {
                $cfgObj[$p.Name] = $p.Value
            }
        }
    } catch {}
}
($cfgObj | ConvertTo-Json) | Set-Content -LiteralPath $cfgPath -Encoding UTF8
Write-Ok "已写入: $cfgPath"

$gui = Get-AcdfGuiPath
$daemon = Get-AcdfDaemonPath
Write-Host ""
Write-Host "ACDF (Anti Codex Disk Fxxk) 部署完成." -ForegroundColor Green
Write-Host "  配置:     $cfgPath"
Write-Host "  数据:     $cfgDir"
Write-Host "  计划任务: $taskName"
Write-Host "  daemon:   $(if ($daemon) { $daemon } else { '(未编译)' })"
Write-Host "  GUI:      $(if ($gui) { $gui } else { '(未编译)' })"
Write-Host "  开始菜单: $menuDir"
Write-Host ""
Write-Host "打开 GUI:"
if ($gui) {
    Write-Host "  $gui"
    Write-Host "  或: 开始菜单 -> ACDF -> ACDF"
} else {
    Write-Host "  cd rust; cargo build -p disk-watch-gui --release"
}
Write-Host "Codex 启动包装 (先解锁再跑, 防 hard-shield 起不来):"
Write-Host "  pwsh -File `"$(Join-Path $root 'tools\codex-acdf.ps1')`" -- %*"
Write-Host "  或把 tools 目录前置 PATH 后用 codex-acdf"
Write-Host "卸载: pwsh -File `"$(Join-Path $root 'Install.ps1')`" -Uninstall"
