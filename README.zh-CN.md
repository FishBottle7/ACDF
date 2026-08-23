<p align="center">
  <img src="assets/hero.svg" alt="ACDF — Anti Codex Disk Fxxk" width="880">
</p>

<p align="center">
  <a href="README.md">English</a> ·
  <a href="https://github.com/FishBottle7/ACDF/releases">下载</a> ·
  <a href="LICENSE">MIT</a>
</p>

<p align="center">
  <img src="https://img.shields.io/badge/Windows-10%20%7C%2011-0078D4?logo=windows&logoColor=white" alt="Windows 10 与 11">
  <img src="https://img.shields.io/badge/built%20with-Rust-CE412B?logo=rust&logoColor=white" alt="用 Rust 写的">
  <img src="https://img.shields.io/badge/%E7%95%8C%E9%9D%A2-%E4%B8%AD%E6%96%87%20%C2%B7%20English-4f46e5" alt="中英双语界面">
  <a href="https://linux.do"><img src="https://img.shields.io/badge/%E5%8F%8B%E9%93%BE-linux.do-f5a623" alt="linux.do"></a>
  <img src="https://img.shields.io/badge/licence-MIT-0f766e" alt="MIT 许可">
</p>

<p align="center">
  我的硬盘健康度一直在掉！<br>
  ACDF 常驻托盘，帮你抓出罪魁祸首。
</p>

<p align="center">
  <img src="assets/zh/hero.png" alt="ACDF 实时监控：读写速率、IOPS 和按进程归因" width="920">
</p>

## 现在硬盘很贵知不知道？

当程序持续写盘扫盘会触发告警，告警会写清进程、速率，以及这个速率持续了多久。 \
当某个程序告警太过于频繁无用，你也可以在通知中将该程序加入白名单


<p align="center">
  <img src="assets/zh/feed.png" alt="当前进程表和最近告警" width="920">
</p>

按进程的字节数来自内核 ETW，接近资源管理器得到的数据，但是我们把写盘和扫盘分开了。

## 排行榜与防护

<table>
<tr>
<td width="50%" valign="top">
  <img src="assets/zh/ranking.png" alt="写入和读取排行榜" width="100%">
  <p><b>排行榜</b><br>
  按进程统计最近一小时、一天、一周的总量，数据跨会话保留，也可以清零。
  </p>
</td>
<td width="50%" valign="top">
  <img src="assets/zh/codex.png" alt="Codex 日志防护页" width="100%">
  <p><b>Codex 防护</b><br>
  用一个 SQLite 触发器把写进 Codex <code>logs_*.sqlite</code> 的
  <code>INSERT</code> 变成空操作，并统计吞掉了多少。
  state、goals、memories 三个库不会被改动。</p>
</td>
</tr>
</table>

## 设置

<p align="center">
  <img src="assets/zh/settings.png" alt="ACDF 设置：采样、阈值、语言、自启" width="920">
</p>

整盘阈值和单应用阈值分开设随意配置，各有自己的持续时间窗口。\
想专注于工作？静默模式将照常采集和记录，只是不弹通知。

## 安装

需要 Windows 10/11 和 PowerShell：

```powershell
irm https://raw.githubusercontent.com/FishBottle7/ACDF/master/get.ps1 | iex
```

脚本会拉取最新版到 `%LOCALAPPDATA%\Programs\ACDF` 并启动安装向导：向导里可以勾选
开机自启、选择是否持久化历史。按进程的内核 ETW 归因默认开启——安装时同意一次 UAC，
之后不再弹窗（`-NoEtwDisk` 可关掉）。想手动装就从
[Releases](https://github.com/FishBottle7/ACDF/releases) 下载解压，再 `pwsh -File Install.ps1`。
两种方式都会把 `acdf.exe` 写进用户 PATH，任何终端直接可用。\
卸载用`Install.ps1 -Uninstall`

## 构建

```powershell
cd rust
cargo build --release
```

`rust/target/release` 下会得到 `acdf-gui.exe`（控制台 + 托盘）、
`acdf-daemon.exe`（监控）、`acdf.exe`（CLI）和 `acdf-guardian.exe`。

## CLI

安装后 `acdf` 在用户 PATH 里，任何终端直接可用：

```powershell
acdf status
acdf whitelist add cursor.exe
acdf guardian on
```

## 须知

- 配置、排行和历史都在 `%LOCALAPPDATA%\ACDF`。
- 精确的按进程字节数来自内核 ETW，需要在安装时同意一次 UAC；不开则回退到性能计数器。
- Windows 11 会把新出现的托盘图标收进 `^` 浮出层，拖到任务栏上一次就固定了。
- 构建细节、图标和 guardian 说明见 [rust/README.md](rust/README.md)。

## 友链

<a href="https://linux.do"><img src="assets/linuxdo.png" width="22" align="absmiddle" alt="linux.do"></a>&nbsp;&nbsp;<a href="https://linux.do">linux.do</a>

## 许可

MIT © 2026 FishBottle
