<p align="center">
  <img src="assets/hero.svg" alt="ACDF — Anti Codex Disk Fxxk" width="880">
</p>

<p align="center">
  <a href="README.zh-CN.md">中文</a> ·
  <a href="https://github.com/FishBottle/ACDF/releases">Download</a> ·
  <a href="LICENSE">MIT</a>
</p>

AI coding agents write to disk far more than you'd guess. ACDF sits in the notification
area and tells you how much, and which process is doing it.

<p align="center">
  <img src="assets/screenshot.png" alt="ACDF console" width="880">
</p>

## Features

- Live write/read throughput and IOPS, attributed per process.
- Alerts when a process stays over your threshold. The notification carries one
  action: add that process to the whitelist.
- A ranking of the heaviest writers, kept across sessions.
- Silent mode keeps measuring and recording, without the toasts.
- Optional Codex guardian: turns Codex's `logs_*.sqlite` inserts into no-ops, so
  agent chatter stops piling up on your SSD.

## Install

Windows 10/11 and PowerShell 7 (`pwsh`).

Unpack the zip from [Releases](https://github.com/FishBottle/ACDF/releases), then:

```powershell
pwsh -File Install.ps1
```

The wizard registers login autostart, Start-menu shortcuts, and the handler behind
the whitelist button. `pwsh -File Install.ps1 -Uninstall` takes it all back out.

## Build

```powershell
cd rust
cargo build --release
```

`rust/target/release` then holds `acdf-gui.exe` (console + tray),
`acdf-daemon.exe` (monitor), `acdf.exe` (CLI) and `acdf-guardian.exe`.

## CLI

`acdf.exe` sits next to the other binaries:

```powershell
.\acdf.exe status
.\acdf.exe whitelist add cursor.exe
.\acdf.exe guardian on
```

## Good to know

- Config, ranking and history live in `%LOCALAPPDATA%\ACDF`.
- Exact per-process bytes come from kernel ETW, which costs one UAC prompt at
  install time. Without it, ACDF falls back to performance counters.
- Windows 11 files every new tray icon into the hidden `^` flyout. Drag it onto
  the taskbar once and it stays.
- Build layout, icons and guardian details: [rust/README.md](rust/README.md).

## License

MIT © 2026 FishBottle
