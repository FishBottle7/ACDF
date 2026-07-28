# ACDF (Anti Codex Disk Fxxk) 修复与 Rust 移植计划

## 目标

1. **P0 安全/逻辑**：可安全自用，不再静默毁数据/无鉴权杀进程  
2. **Codex 屏蔽**：仅用户确认后执行，禁止 `Init`/query/handler 静默触发  
3. **Rust 守护进程**：长期稳定采样 + 策略；PS/GUI 作客户端与安装器  

---

## 阶段 0 — 计划与原则（本次）

| 原则 | 说明 |
|------|------|
| 无静默破坏 | 不自动 kill codex、不自动把 sqlite 换成目录 |
| 无裸 URL 杀进程 | 删除 `diskwatch://kill`；杀进程只走 GUI 确认 |
| 配置单一来源 | `%LOCALAPPDATA%\DiskWatch\config.json` 全宿主读取 |
| PS 先止血，Rust 接棒 | P0 先在现有脚本修完，再迁采样循环到 Rust |

---

## 阶段 1 — P0 止血（PowerShell）

### 1.1 安全

- [x] **删除** `diskwatch://kill` 及 Toast「杀进程」按钮  
- [x] handler 只保留 `whitelist`（可选后续加 confirm）  
- [x] Toast 加白仍可用；杀进程改 GUI 内确认（本阶段可先不做杀，只告警）  

### 1.2 Codex 屏蔽

- [x] `Init-DiskWatch` **禁止**自动 `Invoke-CodexShield`  
- [x] `CodexShield` 默认 `false`  
- [x] GUI/CLI：`Invoke-CodexShield` 前 **MessageBox/Read-Host 确认**  
- [x] query / handler / 非显式命令路径 **永不**调用 shield  
- [x] 周期扫描「发现新 log 文件」→ **Toast 询问**，不自动占位  

### 1.3 配置

- [x] `Init-DiskWatch` 读取 `config.json`（PersistStats, CodexShield, thresholds…）  
- [x] `DiskWatch-Run.ps1` 尊重 config，不再强制 PersistStats=true  
- [x] Install 写入的选项真正生效  

### 1.4 可靠性

- [x] 白名单：监控循环每 N 秒从磁盘热加载  
- [x] SUPPRESS 路径也写 cooldown（`$lastWriteAlert`）  
- [x] 单实例 mutex（`Global\DiskWatch.Monitor`）  
- [x] 修 `KillCandidates` 类型问题（若保留杀进程仅 GUI）  
- [x] `ReadSustainSec` 生效  

### 1.5 验收

- [ ] 打开 query.ps1 **不**动 codex 文件  
- [ ] 无 `diskwatch://kill` 注册或 handler 拒绝  
- [ ] 点 codex 屏蔽弹出确认，取消则无操作  
- [ ] 加白后 ≤60s 内同进程告警静默  

---

## 阶段 2 — GUI 控制台

- [x] **Rust native GUI** `disk-watch-gui` (egui)：监控 / 白名单 / Codex 确认屏蔽与还原 / 启动 daemon  
- [x] 告警数来自 daemon IPC status  
- [ ] 安装/卸载 DiskWatch（仍用 Install.ps1）  
- [ ] 阈值在线编辑  
- [ ] PS WPF GUI 标记废弃  

---

## 阶段 3 — Rust 守护进程

### 3.1 骨架 — 已完成 (`DiskWatch/rust/`)

```
rust/
  crates/
    disk-watch-core/    # config, PDH sample, alert, whitelist
    disk-watch-daemon/  # mutex + loop + log/stats (no kill, no auto-shield)
    disk-watch-cli/     # status / whitelist
```

`cargo build` 已通过。

### 3.2 能力迁移顺序

1. [x] 读 config + 单实例  
2. [x] 物理盘 + 进程 IO 采样（PDH + ToolHelp PID）  
3. [x] 告警判定 + 写 stats/log  
4. [x] 白名单热加载  
5. [x] Loopback IPC `127.0.0.1:17865` JSON-line（ping/status/whitelist/reload）  
6. [x] Toast（BurntToast via pwsh，无 kill 按钮）  
7. [x] `DiskWatch-Run.ps1` 优先启动 `disk-watch-daemon`  
8. [ ] PS GUI 改读 IPC status（下一迭代）  

### 3.3 与 PS 关系

| 组件 | 语言 |
|------|------|
| 常驻采样 | **Rust** |
| Install / 协议注册（仅 whitelist） | PS |
| GUI | 暂 PS WPF → 可 Tauri |
| 一次性 query | Rust CLI 或 PS 读 stats |

### 3.4 验收

- [ ] `disk-watch-daemon` 后台跑，崩溃可被任务计划拉起  
- [ ] GUI/PS 经 pipe 查 status，不双开采样循环  
- [ ] codex shield 必须 dual-step confirm  

---

## 阶段 4 — 收尾

- [ ] 删除或标记废弃危险 PS 路径  
- [ ] README：安装、配置、安全模型  
- [ ] 压测 + 白名单 + codex 确认流 E2E  

---

## 本次执行顺序

1. 写本 PLAN（完成）  
2. 修阶段 1 全部 P0  
3. Scaffold 阶段 3 Rust 骨架（daemon + core 空 loop + config）  
4. GUI 深度改造放下一迭代（先保证安全）  
