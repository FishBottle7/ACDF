# HANDOFF — Codex 日志保护策略

## 当前策略
- **正式保护**：在数字版本最高的 `logs_N.sqlite` 上安装持久
  `BEFORE INSERT ... RAISE(IGNORE)` trigger，让日志插入成功返回但不保留行。
- **常驻证明**：`acdf-guardian.exe` 自动覆盖现有和新 Codex；Frida 只观察逻辑
  日志与目标 NT I/O，不修改文件 API、SQLite 参数或返回值。
- **文件级复核**：管理员按需运行 `acdf-etw-verify.exe`，通过 Kernel-File ETW
  统计 `logs_N.sqlite/-wal/-shm` 的内核写请求。
- 累计计数每 10 分钟和正常退出时写入
  `%LOCALAPPDATA%\ACDF\guardian-stats.json`。

## 明确不做

- 不做 hard shield（目录占位、lock/unlock、删除或替换数据库）。
- 不伪造 `WriteFile/NtWriteFile/flush` 成功。
- 不触碰 `state_*`、goals、memories。
- 不把逻辑字节、API 调用或 ETW 文件事件换算成 NAND 擦除次数。

## 监控主线
ACDF = PDH 磁盘监控 + 可选 ETW 字节排行 + 告警/白名单 + 托盘 GUI。

## 已验证

2026-08-05 的 180 秒配对验证中，逻辑日志增加 610 条（约 2.58 MiB），同时
Kernel-File 捕获 305 次其他 Codex 写请求，但目标日志 Write/Flush 均为 0。
完整口径与偶发初始化写说明见 `ETW-VERIFY-2026-08-05.md`。

## 历史

hard shield 曾导致 Codex 无法启动；文件 API 假成功实验还复现过 SQLite page 1
破坏。两条路径都只保留为历史材料，不进入 daemon、GUI 或 Guardian 正式入口。
