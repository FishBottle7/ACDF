<p align="center">
  <img src="assets/hero.svg" alt="ACDF — Anti Codex Disk Fxxk" width="880">
</p>

<p align="center">
  <a href="README.zh-CN.md">中文</a> ·
  <a href="https://github.com/FishBottle7/ACDF/releases">Download</a> ·
  <a href="LICENSE">MIT</a>
</p>

<p align="center">
  <img src="https://img.shields.io/badge/Windows-10%20%7C%2011-0078D4?logo=windows&logoColor=white" alt="Windows 10 and 11">
  <img src="https://img.shields.io/badge/built%20with-Rust-CE412B?logo=rust&logoColor=white" alt="Built with Rust">
  <img src="https://img.shields.io/badge/UI-English%20%C2%B7%20%E4%B8%AD%E6%96%87-4f46e5" alt="English and Chinese interface">
  <a href="https://linux.do"><img src="https://img.shields.io/badge/community-linux.do-f5a623" alt="linux.do"></a>
  <img src="https://img.shields.io/badge/licence-MIT-0f766e" alt="MIT licence">
</p>

<p align="center">
  AI coding agents write to disk far more than you'd guess.<br>
  ACDF sits in the notification area and helps you easily locate the culprit.
</p>

<p align="center">
  <img src="assets/en/hero.png" alt="ACDF live monitor: throughput, IOPS and per-process attribution" width="920">
</p>

## What it actually tells you

When the program keeps writing or scanning the disk, it will trigger an alarm.  \
The alarm will record the process, the rate, and how long this rate has persisted. \
If the alerts from a certain program are too frequent and unnecessary, you can also add that program to the whitelist in the notification.

<p align="center">
  <img src="assets/en/feed.png" alt="Live process table and recent alerts" width="920">
</p>

The byte count of the process is obtained from the kernel ETW, which is similar to the data obtained by the resource manager. However, we have separated the disk writing and disk scanning processes.

## Where the bytes went

<table>
<tr>
<td width="50%" valign="top">
  <img src="assets/en/ranking.png" alt="Ranking of the heaviest writers and readers" width="100%">
  <p><b>Ranking</b><br>
  Totals per process over the last hour, day or week, kept across sessions.
  </p>
</td>
<td width="50%" valign="top">
  <img src="assets/en/codex.png" alt="Codex log protection page" width="100%">
  <p><b>Codex guardian</b><br>
  A SQLite trigger turns the <code>INSERT</code>s into Codex's
  <code>logs_*.sqlite</code> into no-ops and counts what it swallowed. The
  state, goals and memories databases are never modified.</p>
</td>
</tr>
</table>

## Settings, in either language

<p align="center">
  <img src="assets/en/settings.png" alt="ACDF settings: sampling, thresholds, language, startup" width="920">
</p>

Global thresholds and individual app thresholds can be configured separately, each with its own duration window.  \
Want to focus on work? Silent mode will continue collecting and recording data as usual, but without showing notifications.

## Install

Windows 10/11 and PowerShell are required:

```powershell
irm https://raw.githubusercontent.com/FishBottle7/ACDF/master/get.ps1 | iex
```

That pulls the latest release into `%LOCALAPPDATA%\Programs\ACDF` and starts the
wizard, which asks about history persistence and login autostart. Kernel-ETW
attribution is on by default: one UAC prompt at install time, none afterwards
(`-NoEtwDisk` opts out). Prefer manual? Unpack the zip from
[Releases](https://github.com/FishBottle7/ACDF/releases), then `pwsh -File Install.ps1`.
Either way, `acdf.exe` goes on your user PATH so the CLI works in any terminal,
and `Install.ps1 -Uninstall` takes it all back out — processes, tasks, protocol,
PATH entry, shortcuts and its own files. It asks before touching your data.

## Build

```powershell
cd rust
cargo build --release
```

`rust/target/release` then holds `acdf-gui.exe` (console + tray),
`acdf-daemon.exe` (monitor), `acdf.exe` (CLI) and `acdf-guardian.exe`.

## CLI

`acdf` is on your user PATH after install, so it works in any terminal:

```powershell
acdf status
acdf whitelist add cursor.exe
acdf guardian on
```

## Good to know

- Config, ranking and history live in `%LOCALAPPDATA%\ACDF`.
- Exact per-process bytes come from kernel ETW, which costs one UAC prompt at
  install time. Without it, ACDF falls back to performance counters.
- Windows 11 files every new tray icon into the hidden `^` flyout. Drag it onto
  the taskbar once and it stays.
- Build layout, icons and guardian details: [rust/README.md](rust/README.md).

## Friends

<a href="https://linux.do"><img src="assets/linuxdo.png" width="22" align="absmiddle" alt="linux.do"></a>&nbsp;&nbsp;<a href="https://linux.do">linux.do</a>

## License

MIT © 2026 FishBottle
