# 新会话讨论 Prompt：ACDF × Codex 日志防写方案

把下面整段复制给新会话即可。

---

## 背景

我们在做 **ACDF（Anti Codex Disk Fxxk）**：Windows 磁盘读写监控（Rust daemon + egui GUI），核心诉求之一是 **挡住 Codex 对 `~/.codex/logs_*.sqlite` 的疯狂写盘**，同时 **绝不碰 `state_*.sqlite`**（碰了 Codex 直接起不来 / 丢状态）。

仓库：`D:\codes\Opensource\AgentSearch\DiskWatch`  
数据目录：`%LOCALAPPDATA%\ACDF`  
二进制：`acdf-daemon.exe` / `acdf-gui.exe` / `acdf.exe`

## 约束（已验证）

1. **真防写** = 让 SQLite 打不开该路径。做法：备份 `logs_*` 后把主库 `logs_*.sqlite` 换成 **空目录占位**（hard shield）。  
2. **空合法 SQLite / 只读 / soft 替换** 挡不住写盘——Codex 仍会正常 open 并持续写。  
3. Hard shield 期间 **Codex 通常无法启动**（启动时要 open log DB，失败就报 state/log 初始化错误）。这不是 bug，是防写的代价。  
4. 用户痛点：每次「屏蔽 → 想用 Codex → 手动还原 → 用完再屏蔽」太烦。

## 用户期望的产品行为

- 软件 **常驻后台**（daemon + 计划任务）。  
- **尽量不麻烦用户**：Codex 要用就能用，不用就自动防写。  
- 用户提出过的方向：  
  - 检测 Codex 进程：起来 → 还原；退出 → 再硬屏蔽  
  - 或 **包装 `codex` 启动命令**：启动前先 unlock，退出后 lock  
  - 或改 Codex 启动参数「不检查 logs_*」（若上游不支持则不可行）  
  - trigger / 自动守卫

## 当前实现进度（本会话已动刀，可能未全部编过/提交）

### 已定策略（产品）

- **Hard shield only** 才算防写；soft empty DB 已否决。  
- **Auto guard**（配置项 `codex_auto_guard`）：  
  - 检测到 Codex 进程 **出现** → `codex_restore_latest`（unlock）  
  - 进程 **消失** 且经过 `codex_guard_grace_sec`（默认 ~8s）→ hard shield  
- **启动竞态**：仅靠「进程起来后再 restore」往往 **太晚**（Codex 已在 open DB 时失败）。因此需要：  
  - `tools/codex-acdf.ps1`：**先 IPC `codex_unlock`，再 exec 真 codex，finally 可 `codex_lock`**  
  - 与 daemon auto-guard 双保险（退出后 lock 即使 launcher 挂了也有 daemon 收尾）

### 代码位置

| 模块 | 路径 | 要点 |
|------|------|------|
| 屏蔽/还原 | `rust/crates/disk-watch-core/src/codex.rs` | hard dir trap；`list_shielded` / `process_running` / `shield_all` |
| 配置 | `rust/crates/disk-watch-core/src/config.rs` | `codex_auto_guard`, `codex_guard_grace_sec` |
| 排行持久化 | `rust/crates/disk-watch-core/src/rank.rs` | `rank.json`，daemon 积分 |
| IPC | `rust/crates/disk-watch-core/src/ipc.rs` | `Rank`, `RankReset`, `CodexUnlock`, `CodexLock`, `SetCodexAutoGuard`；Status 含 `codex_running/shielded/auto_guard` |
| Daemon | `rust/crates/disk-watch-daemon/src/main.rs` | 采样 + rank + auto guard 状态机 |
| GUI | `rust/crates/disk-watch-gui/src/main.rs` | 图表/排行/Codex 页文案；auto guard 开关可能未完全接 UI |
| Launcher | `tools/codex-acdf.ps1` | unlock → node codex.js → lock |
| Install | `Install.ps1` | 计划任务 ACDF；auto_guard 安装问答可能未写完 |

### 进程检测

Codex 实际是 **npm 包装的 node**：`node …/node_modules/@openai/codex/bin/codex.js`。  
用 `sysinfo` 扫：`codex.exe` 或 `node` + cmdline 含 `@openai/codex` / `codex.js`。

### 用户环境现状（注意）

- 曾因 hard shield 导致 `logs_2.sqlite` 变目录 → Codex 起不来。  
- 已从 `%LOCALAPPDATA%\ACDF\codex-backup\20260728-114903` 还原过。  
- **讨论前请先 `Test-Path` / 是否目录**：`C:\Users\FishBottle\.codex\logs_2.sqlite`  
- 若仍是目录：先 restore，再谈方案。

## 请新会话重点讨论 / 决策

1. **最终 UX 推荐哪条路径？**  
   - A. 仅 launcher 包装（PATH 前置 `codex` → ACDF 包装）  
   - B. 仅 daemon 进程监视（有启动竞态）  
   - C. A+B 组合（当前倾向）  
   - D. 其他：文件系统 filter / 只在告警后 shield / 配额截断 logs 等  

2. **包装 `codex` 的安装方式**：改 npm shim？用户 PATH 前置？生成 `codex.cmd` 覆盖？如何升级不丢？  

3. **「Codex 运行期间写盘」是否接受？**  
   - 若接受：运行时 unlock、退出 lock = 只防「闲置写盘 / 后台刷盘」  
   - 若不接受：运行时也要限流 → hard shield 与「能用 Codex」**不可兼得**，只能改 Codex 本身或拦在更底层  

4. **Auto guard 默认开还是关？** 误杀风险：其他 node 脚本 cmdline 误匹配、短生命周期重启 thrash。  

5. **是否要做「一键安装 codex 包装 + 开 auto_guard + 当前若无 codex 则立刻 lock」的向导。**  

6. 代码审阅：auto guard 状态机、IPC、`codex-acdf.ps1` 是否够稳；缺什么测试。

## 明确不要做的

- 不要自动 shield **未确认** 的路径以外的文件；**禁止**动 `state_*`。  
- Daemon **不要**默认开启会杀进程或未确认的破坏性操作。  
- 不要再推「空 sqlite 当防写」——已被否。

## 成功标准（讨论结束时应达成）

- 一页结论：推荐架构 + 用户操作步骤（0 次日常手动还原/屏蔽为佳）  
- 列出实现任务清单（可直接开干）  
- 写清 **运行中 Codex 仍会写 logs** 是否 OK  

---

（以上为讨论 prompt 正文结束）
