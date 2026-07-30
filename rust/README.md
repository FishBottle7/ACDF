# ACDF — Anti Codex Disk Fxxk

Rust 监控服务 + 原生 GUI。**无静默 codex 屏蔽。杀进程需 PID+进程名校验。**

| Crate（内部包名） | 可执行文件 |
|-------------------|------------|
| `disk-watch-core` | 库 |
| `disk-watch-daemon` | **`acdf-daemon.exe`** |
| `disk-watch-guardian` | **`acdf-guardian.exe`** |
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

## 运行

```powershell
.\target\release\acdf-daemon.exe
.\target\release\acdf-gui.exe
.\target\release\acdf.exe status
.\target\release\acdf.exe guardian on
.\target\release\acdf.exe guardian status
```

`acdf-daemon.exe` 负责配置、IPC 与重启退避；`acdf-guardian.exe` 隔离管理
Frida 会话，正常情况下不需要手工启动。guardian 的 silent-drop 是实验功能：
它对 `logs_*.sqlite*` 写入返回假成功，可能造成 SQLite WAL/SHM 临时不一致。
若 Codex 报数据库 I/O 错误，先执行 `acdf.exe guardian off` 并退出被 Hook 的
旧 Codex 进程。统计值是被拦截的主机 API 调用和请求字节，不是 SSD NAND
物理写入或擦除次数。

或：`pwsh -File ..\ACDF-Run.ps1`

## 配置

`%LOCALAPPDATA%\ACDF\config.json`

- `persist_stats` — 是否落盘统计  
- `codex_notify` — 仅提示 logs 文件，**从不自动 shield**  
