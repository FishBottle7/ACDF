# ACDF 部署器 (用户安装 / 卸载)
#
# 用法 (普通用户权限即可; ETW 最高权限任务需管理员同意一次):
#   pwsh -File Install.ps1                  # 交互式向导, 推荐 (ETW 默认开, 会 UAC 一次)
#   pwsh -File Install.ps1 -Silent -Persist # 静默安装并开启 PersistStats
#   pwsh -File Install.ps1 -NoEtwDisk       # 不开 ETW (普通权限, 无 UAC)
#   pwsh -File Install.ps1 -Uninstall       # 完整卸载 (停进程/任务/协议/PATH/文件)

[CmdletBinding()]
param(
    [switch]$Silent,
    [switch]$Persist,
    [switch]$Uninstall,
    [switch]$NoScheduledTask,
    [switch]$NoTray,           # 不创建开机自启, 仅 GUI
    [switch]$CodexLogsRam,     # 开启 logs_* → 小容量盘/内存后端 + 登录 Ensure
    [switch]$NoCodexLogsRam,
    [switch]$EtwDisk,
    [switch]$NoEtwDisk         # 关闭 ETW 磁盘追踪 (默认开启)
)

$ErrorActionPreference = 'Stop'
$root = $PSScriptRoot
$taskName = 'ACDF-Monitor'
$trayTaskName = 'ACDF-Tray'
$powerShellHost = (Get-Process -Id $PID -ErrorAction Stop).Path
if (-not $powerShellHost -or -not [IO.Path]::IsPathFullyQualified($powerShellHost) -or
    -not (Test-Path -LiteralPath $powerShellHost -PathType Leaf)) {
    throw '无法确定当前 PowerShell 的可信绝对路径'
}

# ============ scene helpers ============
function Write-Step([string]$msg) { Write-Host "  - $msg" -ForegroundColor Cyan }
function Write-Ok([string]$msg)  { Write-Host "  + $msg" -ForegroundColor Green }

# 1) 把 diskwatch:// 协议注册到 HKEY_CURRENT_USER\Software\Classes\diskwatch
function Register-Protocol {
    $handlerPath = Join-Path $root 'lib\handler-whitelist.ps1'
    if (-not (Test-Path -LiteralPath $handlerPath)) { throw "handler 不存在: $handlerPath" }
    $cmd = "`"$powerShellHost`" -NoProfile -WindowStyle Hidden -ExecutionPolicy Bypass -File `"$handlerPath`" -Uri `"%1`""

    $regBase = 'HKCU:\Software\Classes\diskwatch'
    New-Item -Path $regBase -Force | Out-Null
    Set-ItemProperty -LiteralPath $regBase -Name '(Default)' -Value 'URL:ACDF whitelist handler'
    Set-ItemProperty -LiteralPath $regBase -Name 'URL Protocol' -Value ''
    New-Item -Path "$regBase\shell\open\command" -Force | Out-Null
    Set-ItemProperty -LiteralPath "$regBase\shell\open\command" -Name '(Default)' -Value $cmd
    Write-Ok "注册 diskwatch:// -> $handlerPath"
}

function Report-ToastModule {
    if (Get-Module -ListAvailable -Name BurntToast) {
        Write-Step "检测到 BurntToast；handler 可显示加白完成反馈"
    } else {
        Write-Step "未安装 BurntToast；主通知与加白仍可用，仅无二次反馈"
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
    $ico = Join-Path $assets 'icon.ico'

    $w = New-Object -ComObject WScript.Shell
    $s = $w.CreateShortcut($lnk)
    $s.TargetPath = $powerShellHost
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

function Test-IsAdmin {
    $id = [Security.Principal.WindowsIdentity]::GetCurrent()
    $p = [Security.Principal.WindowsPrincipal]::new($id)
    return $p.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
}

function Test-AcdfDaemonRunning([string]$DaemonPath) {
    if (-not $DaemonPath) { return $false }
    try { $fullPath = [IO.Path]::GetFullPath($DaemonPath) } catch { return $false }
    foreach ($process in @(Get-Process -Name 'acdf-daemon' -ErrorAction SilentlyContinue)) {
        try {
            if ($process.Path -and ([IO.Path]::GetFullPath($process.Path) -ieq $fullPath)) {
                return $true
            }
        } catch {}
    }
    return $false
}

function Register-ScheduledTaskDiskWatch {
    param(
        [bool]$EnablePersist,
        # Highest = 登录后以提升令牌跑 daemon（Kernel ETW 需要）；只在安装时 UAC 一次
        [ValidateSet('Limited', 'Highest')]
        [string]$RunLevel = 'Limited'
    )
    $null = $EnablePersist  # config.json handles persist; daemon reads it

    $daemon = Get-AcdfDaemonPath
    if (-not $daemon) {
        Write-Warning "未找到 acdf-daemon.exe，请先: cd rust; cargo build -p disk-watch-daemon --release"
        Write-Warning "回退: 使用 ACDF-Run.ps1"
        $run = Join-Path $root 'ACDF-Run.ps1'
        $action = New-ScheduledTaskAction -Execute $powerShellHost -Argument "-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File `"$run`""
    } else {
        $action = New-ScheduledTaskAction -Execute $daemon -WorkingDirectory (Split-Path $daemon -Parent)
        Write-Ok "监控目标: $daemon"
    }

    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $account = $identity.Name
    $trigger = New-ScheduledTaskTrigger -AtLogOn -User $account
    $trigger.Delay = 'PT5S'
    $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries `
        -DontStopIfGoingOnBatteries -StartWhenAvailable -RestartCount 3 `
        -RestartInterval (New-TimeSpan -Minutes 1) -ExecutionTimeLimit ([TimeSpan]::Zero)
    $rl = if ($RunLevel -eq 'Highest') {
        [Microsoft.PowerShell.Cmdletization.GeneratedTypes.ScheduledTask.RunLevelEnum]::Highest
    } else {
        [Microsoft.PowerShell.Cmdletization.GeneratedTypes.ScheduledTask.RunLevelEnum]::Limited
    }
    $principal = New-ScheduledTaskPrincipal -UserId $account -LogonType Interactive -RunLevel $rl

    if ($RunLevel -eq 'Highest' -and -not (Test-IsAdmin)) {
        Write-Warning "Highest 计划任务需要管理员注册一次。将弹出 UAC…"
        $daemonEsc = $daemon -replace "'", "''"
        $wd = if ($daemon) { Split-Path $daemon -Parent } else { $root }
        $wdEsc = $wd -replace "'", "''"
        $accountEsc = $account -replace "'", "''"
        $rootEsc = $root -replace "'", "''"
        $powerShellHostEsc = $powerShellHost -replace "'", "''"
        $regBody = @"
`$ErrorActionPreference = 'Stop'
`$taskName = '$taskName'
`$daemon = '$daemonEsc'
`$wd = '$wdEsc'
`$account = '$accountEsc'
`$powerShellHost = '$powerShellHostEsc'
if (`$daemon -and (Test-Path -LiteralPath `$daemon)) {
  `$action = New-ScheduledTaskAction -Execute `$daemon -WorkingDirectory `$wd
} else {
  `$run = Join-Path '$rootEsc' 'ACDF-Run.ps1'
  `$action = New-ScheduledTaskAction -Execute `$powerShellHost -Argument "-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File ``"`$run``""
}
`$trigger = New-ScheduledTaskTrigger -AtLogOn -User `$account
`$trigger.Delay = 'PT5S'
`$settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -StartWhenAvailable -RestartCount 3 -RestartInterval (New-TimeSpan -Minutes 1) -ExecutionTimeLimit ([TimeSpan]::Zero)
`$principal = New-ScheduledTaskPrincipal -UserId `$account -LogonType Interactive -RunLevel Highest
Register-ScheduledTask -TaskName `$taskName -Action `$action -Trigger `$trigger -Settings `$settings -Principal `$principal -Description 'ACDF monitoring daemon' -Force | Out-Null
Start-ScheduledTask -TaskName `$taskName -EA SilentlyContinue
"@
        $encodedCommand = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes($regBody))
        try {
            $elevated = Start-Process -FilePath $powerShellHost -Verb RunAs -ArgumentList @(
                '-NoProfile', '-ExecutionPolicy', 'Bypass', '-EncodedCommand', $encodedCommand
            ) -Wait -PassThru
            if ($elevated.ExitCode -eq 0) {
                Write-Ok "已注册计划任务: $taskName (登录自启 · 最高权限 · 此后无 UAC)"
            } else {
                Write-Warning "Highest 任务注册失败 (exit $($elevated.ExitCode))；未回退普通权限，避免 ETW 配置与权限不一致。"
            }
        } catch {
            Write-Warning "提升注册失败: $($_.Exception.Message)"
        }
        return
    }

    try {
        $existing = Get-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue
        if ($existing) {
            Write-Step "更新现有 ACDF 监控任务"
        }
        Register-ScheduledTask -TaskName $taskName -Action $action -Trigger $trigger `
            -Settings $settings -Principal $principal -Description 'ACDF monitoring daemon' -Force | Out-Null
        $lvl = if ($RunLevel -eq 'Highest') { '最高权限(ETW)' } else { '普通用户' }
        Write-Ok "已注册计划任务: $taskName (开机自启 · $lvl)"
        Start-ScheduledTask -TaskName $taskName -ErrorAction SilentlyContinue
        if ($daemon -and -not (Test-AcdfDaemonRunning $daemon)) {
            if ($RunLevel -eq 'Highest') {
                # Task already started elevated; avoid double limited instance
                Write-Step "已通过计划任务启动 daemon (Highest)"
            } else {
                Start-Process -FilePath $daemon -WorkingDirectory (Split-Path $daemon -Parent) -WindowStyle Hidden
                Write-Step "已启动 daemon"
            }
        }
    } catch {
        Write-Warning "计划任务注册失败: $($_.Exception.Message)"
    }
}

function Unregister-ScheduledTaskDiskWatch {
    foreach ($name in @($taskName, $trayTaskName, 'ACDF-CodexLogsRam')) {
        $existing = Get-ScheduledTask -TaskName $name -ErrorAction SilentlyContinue
        if ($existing) {
            Unregister-ScheduledTask -TaskName $name -Confirm:$false
            Write-Step "已删除计划任务: $name"
        }
    }
}

function Register-ScheduledTaskTray {
    param([bool]$Enable = $true)

    $gui = Get-AcdfGuiPath
    if (-not $Enable) {
        $existing = Get-ScheduledTask -TaskName $trayTaskName -ErrorAction SilentlyContinue
        if ($existing) {
            Unregister-ScheduledTask -TaskName $trayTaskName -Confirm:$false
            Write-Step "已关闭托盘 GUI 登录自启"
        }
        return
    }
    if (-not $gui) {
        Write-Warning "未找到 acdf-gui.exe，跳过托盘自启（先 cargo build --release）"
        return
    }
    $identity = [Security.Principal.WindowsIdentity]::GetCurrent()
    $account = $identity.Name
    $action = New-ScheduledTaskAction -Execute $gui -Argument '--tray' `
        -WorkingDirectory (Split-Path $gui -Parent)
    $trigger = New-ScheduledTaskTrigger -AtLogOn -User $account
    $trigger.Delay = 'PT8S'
    $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries `
        -DontStopIfGoingOnBatteries -StartWhenAvailable -RestartCount 3 `
        -RestartInterval (New-TimeSpan -Minutes 1) -ExecutionTimeLimit ([TimeSpan]::Zero)
    $principal = New-ScheduledTaskPrincipal -UserId $account -LogonType Interactive -RunLevel Limited
    Register-ScheduledTask -TaskName $trayTaskName -Action $action -Trigger $trigger `
        -Settings $settings -Principal $principal -Description 'ACDF notification area GUI' -Force | Out-Null
    Write-Ok "已注册计划任务: $trayTaskName (登录托盘自启)"
}

function Install-CodexLogsRam {
    $deploy = Join-Path $root 'tools\deploy-codex-protect.ps1'
    if (-not (Test-Path -LiteralPath $deploy)) {
        Write-Warning "缺少 $deploy"
        return $false
    }
    Write-Step "一键 Codex 防护：logs 存储 + 登录 Ensure + PATH codex 包装 + 快捷方式"
    try {
        & $powerShellHost -NoProfile -ExecutionPolicy Bypass -File $deploy
        if ($LASTEXITCODE -and $LASTEXITCODE -ne 0) {
            Write-Warning "deploy-codex-protect 退出码 $LASTEXITCODE"
            return $false
        }
        Write-Ok "Codex 防护已部署（GUI Codex 页也可一键部署/撤销）"
        return $true
    } catch {
        Write-Warning "deploy 失败: $($_.Exception.Message)"
        return $false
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
    if ($guiExe) {
        New-Shortcut -Path (Join-Path $menuDir 'ACDF.lnk') -Target $guiExe
        New-Shortcut -Path (Join-Path $menuDir 'ACDF 控制台.lnk') -Target $guiExe
    }

    if ($daemon) {
        New-Shortcut -Path (Join-Path $menuDir 'ACDF 监控服务.lnk') -Target $daemon
    } else {
        New-Shortcut -Path (Join-Path $menuDir 'ACDF 监控服务.lnk') `
                    -Target $powerShellHost `
                    -Args "-NoProfile -ExecutionPolicy Bypass -WindowStyle Hidden -File `"$runScript`""
    }

    if (Test-Path -LiteralPath $cli) {
        New-Shortcut -Path (Join-Path $menuDir 'ACDF 状态.lnk') -Target $cli -Args "status"
    }
    if (Test-Path -LiteralPath $queryScript) {
        New-Shortcut -Path (Join-Path $menuDir '查询历史.lnk') `
                    -Target $powerShellHost `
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

# 用户级 PATH: 让 acdf.exe 在任何终端直接可用
function Get-AcdfCliDir {
    foreach ($rel in @('rust\target\release', 'rust\target\debug')) {
        $dir = Join-Path $root $rel
        if (Test-Path -LiteralPath (Join-Path $dir 'acdf.exe')) { return $dir }
    }
    return $null
}

function Add-AcdfToPath {
    param([string]$Dir)
    if (-not $Dir) { Write-Step "未找到 acdf.exe, 跳过 PATH 注册"; return }
    $userPath = [string][Environment]::GetEnvironmentVariable('Path', 'User')
    $parts = @($userPath -split ';' | Where-Object { $_ })
    if ($parts -icontains $Dir) { Write-Step "用户 PATH 已包含 $Dir"; return }
    $new = (@($parts) + $Dir) -join ';'
    [Environment]::SetEnvironmentVariable('Path', $new, 'User')
    Write-Ok "已写入用户 PATH: $Dir"
    Write-Host "        新开的终端可直接运行 acdf.exe (已经开着的窗口要重开)" -ForegroundColor DarkGray
}

function Remove-AcdfFromPath {
    param([string]$Dir)
    if (-not $Dir) { return }
    $userPath = [string][Environment]::GetEnvironmentVariable('Path', 'User')
    $entries = @($userPath -split ';' | Where-Object { $_ })
    $kept = @($entries | Where-Object { $_.TrimEnd('\') -ine $Dir.TrimEnd('\') })
    if ($kept.Count -eq $entries.Count) { return }
    [Environment]::SetEnvironmentVariable('Path', ($kept -join ';'), 'User')
    Write-Step "已从用户 PATH 移除: $Dir"
}

# ============ 主流程 ============
if ($Uninstall) {
    Write-Host "ACDF 卸载中..." -ForegroundColor Yellow

    # 先停进程, 否则文件被占用
    foreach ($proc in @(Get-Process -Name 'acdf-daemon', 'acdf-gui', 'acdf-guardian' -ErrorAction SilentlyContinue)) {
        try {
            Stop-Process -Id $proc.Id -Force -ErrorAction Stop
            Write-Step "已停止 $($proc.ProcessName) (pid $($proc.Id))"
        } catch {}
    }

    $deploy = Join-Path $root 'tools\deploy-codex-protect.ps1'
    if (Test-Path -LiteralPath $deploy) {
        try {
            & $powerShellHost -NoProfile -ExecutionPolicy Bypass -File $deploy -Undo
        } catch {
            Write-Warning "protect undo: $($_.Exception.Message)"
        }
    }
    Unregister-ScheduledTaskDiskWatch
    Unregister-Protocol

    $aumid = 'HKCU:\Software\Classes\AppUserModelId\ACDF.App'
    if (Test-Path -LiteralPath $aumid) {
        Remove-Item -LiteralPath $aumid -Recurse -Force
        Write-Step "已移除 Toast AUMID 注册"
    }

    Uninstall-Shortcuts
    Remove-AcdfFromPath -Dir (Get-AcdfCliDir)

    # 删除程序文件 (源码检出保留, 只清发布布局)
    if (Test-Path -LiteralPath (Join-Path $root 'rust\Cargo.toml')) {
        Write-Step "检测到源码目录, 保留文件: $root"
    } else {
        try {
            Set-Location -LiteralPath ([IO.Path]::GetTempPath())
            Remove-Item -LiteralPath $root -Recurse -Force -ErrorAction Stop
            Write-Step "已删除程序目录: $root"
        } catch {
            Write-Warning "删除程序目录失败: $($_.Exception.Message)"
        }
    }

    $dataDir = Join-Path $env:LOCALAPPDATA 'ACDF'
    $purgeData = $false
    if (-not $Silent) {
        $ans = Read-Host "是否同时删除数据与历史 ($dataDir)? [y/N]"
        $purgeData = ($ans -eq 'Y' -or $ans -eq 'y')
    }
    if ($purgeData) {
        Remove-Item -LiteralPath $dataDir -Recurse -Force -ErrorAction SilentlyContinue
        Write-Step "已删除数据目录: $dataDir"
    } else {
        Write-Host ""
        Write-Host "卸载完成. 数据保留在:`n  $dataDir`n如需彻底清理, 手动删除该目录." -ForegroundColor Green
    }
    return
}

Write-Host "ACDF 部署" -ForegroundColor Green
Write-Host "源代码目录: $root"
Write-Host ""

if (-not $Silent -and -not $Persist) {
    Write-Host "是否开启历史统计持久化?" -ForegroundColor Yellow
    Write-Host "  开启: 每 30s 落地一条记录(~600 字节/分钟, 一年~200MB)"
    Write-Host "        GUI 与 query.ps1 才能查到历史"
    Write-Host "  不开启: 不写 stats.jsonl；运行日志与排行仍有少量落盘"
    $answer = Read-Host "  开启统计持久化? [Y/N] (默认=Y)"
    $Persist = ($answer -ne 'N' -and $answer -ne 'n')
}

# 开机自启勾选 (-Silent 默认自启; -NoScheduledTask / -NoTray 强制关闭)
$autostart = $true
if (-not $Silent) {
    Write-Host ""
    Write-Host "是否开机自启? (登录后自动启动监控 daemon 与托盘 GUI)" -ForegroundColor Yellow
    $as = Read-Host "  开机自启? [Y/N] (默认=Y)"
    if ($as -eq 'N' -or $as -eq 'n') { $autostart = $false }
}
if (-not $autostart) {
    $NoScheduledTask = $true
    $NoTray = $true
}

# codex_notify / logs ram / etw (no hard shield)
$logsRamOn = $false
if ($CodexLogsRam) { $logsRamOn = $true }
if ($NoCodexLogsRam) { $logsRamOn = $false }
$etwOn = $true                    # ETW 默认开启
if ($NoEtwDisk) { $etwOn = $false }

if (-not $Silent) {
    Write-Host ""
    Write-Host "是否开启 codex 日志文件检测提示? (仅通知，不屏蔽)" -ForegroundColor Yellow
    $shield = Read-Host "  开启提示? [Y/N] (默认=N)"
    $shieldOn = ($shield -eq 'Y' -or $shield -eq 'y')
    if (-not $CodexLogsRam -and -not $NoCodexLogsRam) {
        Write-Host ""
        Write-Host "是否一键部署 Codex logs 防护? (推荐)" -ForegroundColor Yellow
        Write-Host "  · logs 转小容量存储 + 登录 Ensure"
        Write-Host "  · PATH 包装 codex → 启动前 Ensure"
        Write-Host "  · 改写常见 Codex 快捷方式"
        Write-Host "  真·停 SSD 磨损需 OSFMount/ImDisk；否则 Dir 后端仍写盘"
        $lr = Read-Host "  一键部署? [Y/N] (默认=Y)"
        $logsRamOn = ($lr -ne 'N' -and $lr -ne 'n')
    }
    if (-not $EtwDisk -and -not $NoEtwDisk) {
        Write-Host ""
        Write-Host "是否开启 ETW 磁盘追踪? (更准的字节排行, 默认开)" -ForegroundColor Yellow
        Write-Host "  需要: 安装时 UAC 一次 → 计划任务「最高权限」登录自启，之后不再弹 UAC"
        Write-Host "  关闭: 普通用户 PDH 即可；ETW 失败也会自动回退 PDH"
        $ew = Read-Host "  开启 ETW + 最高权限自启? [Y/N] (默认=Y)"
        $etwOn = ($ew -ne 'N' -and $ew -ne 'n')
    }
} else {
    $shieldOn = $false
    if (-not $CodexLogsRam -and -not $NoCodexLogsRam) { $logsRamOn = $false }
}

Write-Host ""
Write-Step "0. 检查可选 BurntToast（不自动下载；daemon 使用原生 WinRT）"
Report-ToastModule

Write-Step "1. 注册 diskwatch:// 协议 (Toast 加白按钮)"
Register-Protocol

# Write the ETW/autostart configuration before starting either scheduled task.
# Otherwise a fresh -EtwDisk install could briefly launch the daemon with the
# default ETW-off config and claim Global\ACDF.Monitor first.
$cfgDir = Join-Path $env:LOCALAPPDATA 'ACDF'
if (-not (Test-Path -LiteralPath $cfgDir)) { New-Item -ItemType Directory -Path $cfgDir -Force | Out-Null }
$cfgPath = Join-Path $cfgDir 'config.json'
# Merge: do not clobber unknown keys if file exists
$cfgObj = [ordered]@{
    persist_stats      = [bool]$Persist
    codex_notify       = [bool]$shieldOn
    codex_logs_ram     = [bool]$logsRamOn
    etw_disk           = [bool]$etwOn
    start_gui_at_login = [bool](-not $NoTray)
    sample_interval_ms = 500
    InstalledAt        = (Get-Date).ToString('o')
    InstallDir         = $root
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

Write-Step "2. 计划任务 / 开机自启 (Rust daemon)"
if (-not $NoScheduledTask) {
    $rl = if ($etwOn) { 'Highest' } else { 'Limited' }
    Register-ScheduledTaskDiskWatch -EnablePersist $Persist -RunLevel $rl
} else {
    Write-Step "已跳过 (-NoScheduledTask)"
}
if (-not $NoTray) {
    Register-ScheduledTaskTray -Enable $true
} else {
    Register-ScheduledTaskTray -Enable $false
}

Write-Step "3. 开始菜单快捷方式"
$menuDir = Install-Shortcuts

Write-Step "4. 用户 PATH (acdf.exe 全局可用)"
Add-AcdfToPath -Dir (Get-AcdfCliDir)

Write-Step "5. Codex logs RAM / 自动 Ensure"
if ($logsRamOn) {
    $null = Install-CodexLogsRam
} else {
    Write-Step "已跳过 logs RAM (可用 -CodexLogsRam 或 tools\codex-logs-ram.ps1 -Enable -InstallStartup)"
}

Write-Step "6. 确认配置 %LOCALAPPDATA%\ACDF\config.json"
Write-Ok "已写入: $cfgPath"

$gui = Get-AcdfGuiPath
$daemon = Get-AcdfDaemonPath
Write-Host ""
Write-Host "ACDF (Anti Codex Disk Fxxk) 部署完成." -ForegroundColor Green
Write-Host "  配置:     $cfgPath"
Write-Host "  数据:     $cfgDir"
Write-Host "  计划任务: $taskName  $(if ($etwOn) { '(Highest/ETW)' } else { '(Limited)' })"
Write-Host "  etw_disk: $($etwOn)"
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
Write-Host "Codex 启动包装 (Ensure logs 存储 + unlock + 真 codex):"
Write-Host "  pwsh -File `"$(Join-Path $root 'tools\codex-acdf.ps1')`" -- %*"
Write-Host "logs RAM 状态: pwsh -File `"$(Join-Path $root 'tools\codex-logs-ram.ps1')`" -Status"
Write-Host "仅补开 ETW 自启: pwsh -File Install.ps1 -EtwDisk -NoScheduledTask:`$false  (会 UAC 一次)"
Write-Host "卸载: pwsh -File `"$(Join-Path $root 'Install.ps1')`" -Uninstall"
Write-Host ""
Write-Host "权限说明: 默认 Limited 普通用户常驻; ETW 用 Highest 任务 = 安装时同意一次, 登录后自动提升、不再弹 UAC。" -ForegroundColor DarkGray
