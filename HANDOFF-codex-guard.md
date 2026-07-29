# HANDOFF — Codex 策略（已取消硬屏蔽）

## 当前策略
- **不做** hard shield（目录占位 / 备份 `codex-backup` / 自动 lock-unlock）。
- **可做**：
  - `codex_notify`：仅提示 `logs_*` 存在
  - `codex_logs_ram` + `tools/deploy-codex-protect.ps1`：把 logs 链到内存盘/小容量存储，减少 SSD 擦写
  - `tools/codex-acdf.ps1`：启动前 `-Ensure` logs 后端，再跑真 codex（无 unlock/lock）

## 监控主线
ACDF = PDH 磁盘监控 + 可选 ETW 字节排行 + 告警/白名单 + 托盘 GUI。

## 历史
曾用 hard shield 导致 Codex 无法启动；已移除 API 与备份目录。
