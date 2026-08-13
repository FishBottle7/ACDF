<p align="center">
  <img src="assets/hero.svg" alt="ACDF — Anti Codex Disk Fxxk" width="880">
</p>

<p align="center">
  <a href="README.md">English</a> ·
  <a href="https://github.com/FishBottle/ACDF/releases">下载</a> ·
  <a href="LICENSE">MIT</a>
</p>

AI 编程助手写盘的量比你想的多。ACDF 常驻托盘，告诉你到底写了多少、是哪个进程写的。

<p align="center">
  <img src="assets/screenshot.png" alt="ACDF 控制台" width="880">
</p>

## 功能

- 实时读写速率与 IOPS，按进程归因。
- 某个进程持续超过阈值就报警。通知里只有一个动作：把它加进白名单。
- 写入排行榜，跨会话保留。
- 静默模式照常采集和记录，只是不弹通知。
- 可选的 Codex guardian：让 Codex 的 `logs_*.sqlite` 插入变成空操作，日志不再堆在 SSD 上。

## 安装

需要 Windows 10/11 和 PowerShell 7（`pwsh`）。

从 [Releases](https://github.com/FishBottle/ACDF/releases) 下载压缩包解压，然后：

```powershell
pwsh -File Install.ps1
```

向导会注册登录自启、开始菜单快捷方式，以及通知里加白按钮所需的协议处理器。
`pwsh -File Install.ps1 -Uninstall` 可以全部撤销。

## 构建

```powershell
cd rust
cargo build --release
```

`rust/target/release` 下会得到 `acdf-gui.exe`（控制台 + 托盘）、
`acdf-daemon.exe`（监控）、`acdf.exe`（CLI）和 `acdf-guardian.exe`。

## CLI

`acdf.exe` 和其他可执行文件放在一起：

```powershell
.\acdf.exe status
.\acdf.exe whitelist add cursor.exe
.\acdf.exe guardian on
```

## 须知

- 配置、排行和历史都在 `%LOCALAPPDATA%\ACDF`。
- 精确的按进程字节数来自内核 ETW，代价是安装时同意一次 UAC；不开则回退到性能计数器。
- Windows 11 会把新出现的托盘图标收进 `^` 浮出层，拖到任务栏上一次就固定了。
- 构建细节、图标和 guardian 说明见 [rust/README.md](rust/README.md)。

## 许可

MIT © 2026 FishBottle
