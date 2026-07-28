# ACDF — Anti Codex Disk Fxxk

Rust monitor + native GUI. **No process kill. No silent codex shield.**

| Crate | Role |
|-------|------|
| `disk-watch-core` | Config, PDH sample, alerts, whitelist, codex (confirm API) |
| `disk-watch-daemon` | Single-instance loop + log/stats + IPC |
| `disk-watch-cli` | `status` / `whitelist` |
| `disk-watch-gui` | **Main UI** (egui) |

Data dir: `%LOCALAPPDATA%\ACDF`  
Mutex: `Global\ACDF.Monitor`  
IPC: `127.0.0.1:17865`

## Build

```powershell
cd rust
cargo build --release -p disk-watch-daemon -p disk-watch-cli -p disk-watch-gui
```

## Run

```powershell
.\target\release\disk-watch-daemon.exe
.\target\release\disk-watch.exe status
.\target\release\disk-watch-gui.exe
```

Or: `pwsh -File ..\DiskWatch-Run.ps1` (starts daemon).

## Config

`%LOCALAPPDATA%\ACDF\config.json`

- `persist_stats` / `PersistStats`
- `codex_notify` / `CodexShield` → **notify only** in daemon; shield only in GUI with confirm

## Security

- No kill API / no kill URL protocol execution
- Codex file shield only after GUI confirm
