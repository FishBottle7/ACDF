# ACDF — Anti Codex Disk Fxxk

Rust 监控服务 + 原生 GUI。**无静默 codex 屏蔽。杀进程需 PID+进程名校验。**

| Crate（内部包名） | 可执行文件 |
|-------------------|------------|
| `disk-watch-core` | 库 |
| `disk-watch-daemon` | **`acdf-daemon.exe`** |
| `disk-watch-gui` | **`acdf-gui.exe`** |
| `disk-watch-cli` | **`acdf.exe`** |

数据目录：`%LOCALAPPDATA%\ACDF`  
互斥锁：`Global\ACDF.Monitor`  
IPC：`127.0.0.1:17865`

## 构建

```powershell
cd rust
cargo build --release -p disk-watch-daemon -p disk-watch-gui -p disk-watch-cli
```

## 运行

```powershell
.\target\release\acdf-daemon.exe
.\target\release\acdf-gui.exe
.\target\release\acdf.exe status
```

或：`pwsh -File ..\ACDF-Run.ps1`

## 配置

`%LOCALAPPDATA%\ACDF\config.json`

- `persist_stats` — 是否落盘统计  
- `codex_notify` — 仅提示 logs 文件，**从不自动 shield**  
