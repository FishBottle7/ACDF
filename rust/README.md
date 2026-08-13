# ACDF — Anti Codex Disk Fxxk

Rust 监控服务 + 原生 GUI。**通知只提供可逆的加白操作，不提供远程杀进程入口。**

| Crate（内部包名） | 可执行文件 |
|-------------------|------------|
| `disk-watch-core` | 库 |
| `acdf-mark` | 库（图标） |
| `disk-watch-daemon` | **`acdf-daemon.exe`** |
| `disk-watch-guardian` | **`acdf-guardian.exe`**、**`acdf-etw-verify.exe`** |
| `disk-watch-gui` | **`acdf-gui.exe`** |
| `disk-watch-cli` | **`acdf.exe`** |

数据目录：`%LOCALAPPDATA%\ACDF`  
互斥锁：`Global\ACDF.Monitor`  
IPC：`127.0.0.1:17865`

## 构建

```powershell
cd rust
cargo build --release -p disk-watch-daemon -p disk-watch-guardian -p disk-watch-gui -p disk-watch-cli
```

### 图标

ACDF 标志（圆角蓝底 + 白圈 + 白点）由 `acdf-mark` 按几何绘制，不存位图：

- 每个 exe 的 build script 生成 16–256 px 多尺寸 `.ico` 并嵌入 Win32 资源（需要 Windows SDK 的 `rc.exe`，缺失时只告警不中断构建）；
- 窗口/任务栏图标与托盘图标运行时现画，托盘按 `SM_CXSMICON` 出图；
- 快捷方式与 Toast 用的 `assets/icon.ico`、`icon.png` 由同一处生成：

```powershell
cargo run -p acdf-mark --example gen-icons
```

## 运行

```powershell
.\target\release\acdf-daemon.exe
.\target\release\acdf-gui.exe
.\target\release\acdf.exe status
.\target\release\acdf.exe guardian status
```

### 登录自启与托盘

设置页保存启动选项时，会同步两个当前用户的登录计划任务：

- `ACDF-Monitor`：启动 `acdf-daemon.exe`。开启 ETW 时使用 `Highest`，登录延迟 5 秒；关闭 ETW 时使用普通权限。
- `ACDF-Tray`：启动 `acdf-gui.exe --tray`，登录延迟 8 秒。此时只运行原生托盘消息泵，不初始化 GUI；首次点击“显示 ACDF”才创建窗口。

关闭主窗口只会隐藏到托盘。左键托盘图标、选择“显示 ACDF”或再次启动 GUI 都会唤回同一实例，选择“退出”才会结束进程。托盘“静默模式”会继续采集、排行和记录，但禁止 daemon 发送系统通知。

Windows 11 会把首次见到的托盘图标放进「隐藏图标」浮出层（`^`），这不是图标缺失。要固定到任务栏上：把它从浮出层拖到任务栏，或在「设置 → 个性化 → 任务栏 → 其他系统托盘图标」里打开 ACDF。系统没有提供让程序自己完成这件事的 API。

ETW 生效时，单应用读写超过各自阈值会独立报警。整盘写入和整盘读取报警分别由
`full_disk_write_alert`、`full_disk_read_alert` 控制，二者默认都关闭；因此默认不会
用整盘总量替代单应用归因。

首次开启 ETW 需要在设置页保存并同意一次 UAC；之后由 `ACDF-Monitor` 以已授权的最高权限启动。ETW 配置下 `ACDF-Run.ps1` 和 GUI 都只请求该任务，不会先启动普通权限 daemon 抢占互斥锁。

`acdf-daemon.exe` 负责配置与 IPC；`acdf-guardian.exe` 自动选择数字版本最高的
`logs_N.sqlite`，安装并验证下面的持久 SQLite trigger：

```sql
CREATE TRIGGER acdf_drop_logs_before_insert
BEFORE INSERT ON logs
BEGIN
  SELECT RAISE(IGNORE);
END;
```

trigger 让日志 `INSERT` 正常返回成功但不保留行。它只位于 `logs_N.sqlite`，不会
打开或修改 `state_*`、goals、memories。验证成功后 Guardian 才会给 Codex 挂载
`observe_log_inserts.js`；该 Frida 脚本只观察日志构造路径，不替换 `WriteFile`、
`NtWriteFile` 或 SQLite 返回值。

Guardian 同时维护两组不同口径的常驻计数：

- `observed_log_entries/bytes`：Codex 到达日志 `INSERT` 构造路径的逻辑条数和
  `estimated_bytes`；用于证明 trigger 生效期间确实有日志被尝试写入。
- `observed_log_write_calls/bytes/flush_calls/mapped_views`：对已识别
  `logs_N.sqlite/-wal/-shm` 句柄的用户态 NT I/O 调用进行纯观察。它们表示写请求
  被 NT API 接受、flush 返回成功或建立过映射，不等于数据已到 SSD。

累计值先在 RAM 中保存，每 10 分钟及正常退出时写入
`%LOCALAPPDATA%\ACDF\guardian-stats.json`。数据库文件的已分配大小也可能不立即
缩小，单看文件大小或行数都不能判断有没有发生文件系统写请求。

```powershell
.\target\release\acdf.exe guardian on
.\target\release\acdf.exe guardian status
```

`guardian off` 会停止自动验证和观察器，但不会删除已安装的持久 trigger。旧的
`tools/exp-write-hook/drop_logs_writes.js` 只保留作破坏性历史实验，正式入口不会
加载它。

## 管理员 ETW 文件级验证

需要确认缓存写或映射回写时，以管理员 PowerShell 运行一次独立验证器：

```powershell
.\target\release\acdf-etw-verify.exe --seconds 30
# 只看一个 Codex：
.\target\release\acdf-etw-verify.exe --seconds 30 --pid 1234
```

它监听 `Microsoft-Windows-Kernel-File`，通过 `FileKey/FileObject` 关联目标文件；
还会只读复制 Codex 已打开的句柄来预填 `FileObject` 映射，因此通常不需要为了
验证而重启 Codex。`targetWrites/targetWriteBytes` 是内核文件系统层看到的写请求
和请求字节，仍然不是 SSD NAND 写入量或擦除次数。只有输出包含目标映射、全局
Write 事件且 `targetWrites=0` 时，才能表述为“该观察窗口内没有捕获到目标文件的
Kernel-File Write 事件”，不能外推为永久零写入。

或：`pwsh -File ..\ACDF-Run.ps1`

## 配置

`%LOCALAPPDATA%\ACDF\config.json`

- `persist_stats` — 是否落盘统计  
- `codex_notify` — 仅提示 logs 文件，**从不自动 shield**  
- `full_disk_write_alert` — 是否允许整盘总写入超过阈值时报警，默认关闭
- `full_disk_read_alert` — 是否允许整盘总读取超过阈值时报警，默认关闭
- `start_gui_at_login` — 是否注册 `ACDF-Tray`，默认开启；任务以 `--tray` 隐藏启动 GUI
- `etw_disk` — 是否启用 ETW 磁盘追踪；开启后 `ACDF-Monitor` 使用最高权限任务
