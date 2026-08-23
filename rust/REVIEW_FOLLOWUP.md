# ACDF Rust review follow-up

Date: 2026-08-17

This document records follow-up work found while reviewing the Rust tray and
continuous-alert changes. The working tree already contains intentional,
uncommitted changes. Preserve them and implement fixes on top of the current
state.

## Current state

- Release binaries were built and installed for local validation.
- `ACDF-Monitor` and `ACDF-Tray` scheduled tasks were registered by the elevated
  installer.
- The daemon was observed running with ETW active.
- A cold `acdf-gui --tray` bootstrap used no measurable CPU over five seconds.
- Continuous app and aggregate alerts now keep the same event ID, update the
  existing recent-alert row, and continue increasing `dur` after the first
  notification.
- `cargo test --workspace` passes all 59 tests.
- `git diff --check` passes.

## 1. Hidden eframe window can enter a busy event loop

Severity: medium

Relevant code:

- `crates/disk-watch-gui/src/app.rs:1120`
- Locked dependency: `eframe 0.31.1`

The hidden branch calls `ctx.request_repaint_after(...)`, using 30 seconds while
idle and 250 milliseconds while a background job is active. In eframe 0.31.1,
an expired delayed repaint sets the event loop to `ControlFlow::Poll` and calls
`window.request_redraw()`. On Windows, winit delivers redraw through
`WM_PAINT`, which an invisible window does not normally receive. With no future
repaint deadline left, the event loop may remain in polling mode.

Observed behavior:

- Cold tray bootstrap, before eframe creates a window: zero CPU delta over five
  seconds.
- After creating the window and hiding it: approximately 1.375 seconds of CPU
  time over ten seconds in one reproduction.

Required outcome:

- A window that has been opened and then hidden must remain event driven and
  near-zero CPU indefinitely.
- Tray Show, external single-instance Show, Quit, silent-mode completion, and
  other background completion events must still wake the UI immediately.
- Do not restore periodic full dashboard polling while hidden.

Suggested direction:

- Do not schedule an eframe delayed repaint while an invisible window is idle.
- Use the existing `TrayWake`/event callbacks to wake the event loop.
- If a background operation genuinely requires polling, ensure its completion
  path explicitly wakes the event loop, or use a wake mechanism that does not
  depend on redraw delivery to a hidden HWND.
- Add a Windows lifecycle test or a repeatable diagnostic covering show, hide,
  wait past the old 30-second deadline, show again, and quit.

## 2. A transient PDH process-counter error stops ETW handling for five seconds

Severity: medium

Relevant code:

- `crates/disk-watch-core/src/sample.rs:185`
- `crates/disk-watch-core/src/sample.rs:302`
- `crates/disk-watch-daemon/src/main.rs:1007`
- `crates/disk-watch-daemon/src/main.rs:1376`

`PdhGetFormattedCounterArrayW` occasionally returns
`PDH_CSTATUS_INVALID_DATA` (`0xC0000BBA`) for a process array. The sampler turns
that into an error for the entire tick. The daemon then sleeps for five seconds
and skips all logic inside the successful sample branch, including draining ETW
deltas and updating alerts.

This error was present repeatedly in `%LOCALAPPDATA%\ACDF\acdf.log`, usually
shortly after daemon startup and at least once during normal operation:

```text
[ERR] sample: counter: array data 3221228474
```

Impact:

- Monitoring has a five-second blind spot.
- Ongoing recent-alert duration stops updating during the gap.
- Short disk behaviors can be missed.
- Accumulated ETW bytes are processed only after the delay, which can dilute the
  calculated per-process rate over the longer elapsed interval.

Required outcome:

- A transient process-array failure must not discard valid physical disk
  counters or block ETW processing.
- Prefer treating only the failed PDH process list as unavailable for that tick,
  with bounded retry if appropriate.
- Do not sleep five seconds for a soft/expected PDH data-status result.
- Preserve honest ETW rate denominators across delayed samples.
- Add tests for partial sampler failure and verify continuous alert duration
  resumes correctly without duplicate notification or counter increments.

## 3. Guardian polling is expensive for a resident process

Severity: low to medium

Relevant code:

- `crates/disk-watch-guardian/src/main.rs:27`
- `crates/disk-watch-guardian/src/main.rs:30`
- `crates/disk-watch-guardian/src/main.rs:314`
- `crates/disk-watch-guardian/src/main.rs:321`
- `crates/disk-watch-guardian/src/main.rs:504`
- `crates/disk-watch-guardian/src/sqlite_trigger.rs:32`

Guardian refreshes the complete process table every 250 milliseconds. Every 500
milliseconds it also enumerates the Codex home, finds the latest logs database,
opens the database file to fingerprint it, and checks WAL metadata. A changed
fingerprint can lead to opening SQLite and verifying the trigger again.

Observed over ten seconds on the installed instance:

```text
acdf-guardian: 0.61 CPU seconds
acdf-daemon:   0.52 CPU seconds
```

Required outcome:

- Reduce idle CPU and filesystem activity while retaining timely Codex process
  attachment and trigger recovery.
- Separate the process discovery cadence from database verification.
- Cache directory/database identity and use a slower backoff when nothing has
  changed; consider event-driven process/file notifications where practical.
- Measure CPU over at least 30 seconds before and after the change, both with no
  Codex process and with active Codex processes.

## 4. Scheduled-task permission needs a normal-token check

Status: unconfirmed

The restricted review shell received Access Denied when querying
`ACDF-Monitor` and `ACDF-Tray`. The elevated installer did successfully register
and validate the tasks, so this may be only an environment restriction.

Verify from a real non-elevated user process that:

- `ACDF-Tray` starts at logon.
- The GUI can run `ACDF-Monitor` when the elevated daemon is not running.
- Task ACLs do not allow unrelated users to modify the task definitions.

Do not change task security based only on the restricted-shell result.

## Regression requirements

- Preserve all current uncommitted work; do not reset or revert unrelated files.
- Continuous write/read episodes must update one recent-alert row in place.
- Duration must continue after the initial warning until the episode actually
  ends.
- Duration-only updates must not write another ALERT log entry, increment daily
  counters, or send another toast.
- Tray initialization failure must leave a visible exit path.
- Hidden tray startup must not initialize the full eframe window until Show.
- Run `cargo fmt --check`, `cargo test --workspace`, and `git diff --check`.
- Build release binaries and repeat the Windows tray/runtime checks.

## Prompt for a new session

```text
请继续处理 D:\codes\Opensource\AgentSearch\DiskWatch 的 Rust 版 ACDF。

先完整阅读 rust/REVIEW_FOLLOWUP.md，再检查当前 git diff。工作区已有一批有意保留的未提交修改，禁止 reset、checkout 或回退这些修改，要在当前状态上继续修复。

请按文档优先处理：
1. 修复 eframe 窗口打开后隐藏到托盘，延迟重绘到期可能让事件循环持续 Poll、造成 CPU 空转的问题。隐藏状态必须事件驱动，托盘显示、退出、静默模式结果和后台任务完成仍要能立即唤醒。
2. 修复 PDH 进程数组偶发 PDH_CSTATUS_INVALID_DATA 时整套采样和 ETW 告警停 5 秒的问题。局部 PDH 失败不能阻塞 ETW，也不能造成持续告警重复通知、重复计数或错误时长。
3. 优化 guardian 每 250ms 全进程刷新、每 500ms 数据库检查造成的常驻 CPU/磁盘开销，同时保持 Codex 进程附加和 SQLite trigger 自愈能力。
4. 用真实普通用户令牌验证 ACDF-Monitor/ACDF-Tray 计划任务权限；受限 shell 的 Access Denied 只能作为线索，不能直接据此放宽 ACL。

每项先用代码和运行证据确认根因，再实现修复和针对性测试。保留现有“告警后持续计时并原位更新最近告警”的行为。完成后运行 cargo fmt --check、cargo test --workspace、git diff --check，构建 release，并实际验证冷托盘启动、打开后隐藏超过 30 秒、再次显示、退出及 CPU 增量。最后汇报修改文件、测试结果、运行测量和仍未验证的风险。不要只给方案，直接完成修复和验证。
```
