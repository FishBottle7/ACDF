//! Codex protection. This page carries the densest technical caveats in the
//! app, so every one of them now lives behind a hint icon or inside a
//! disclosure — the surface itself is status pills, a stat grid, and actions.

use eframe::egui::{RichText, Ui};
use std::process::Command;

use crate::app::App;
use crate::fmt::{fmt_count, fmt_mib};
use crate::sysenv::{detect_ram_tool_local, find_exp_hook_dir, which_pwsh};
use crate::theme::{self as t, size};
use crate::ui::shell;
use crate::ui::widgets::{self, stat, Btn, Tone};
use disk_watch_core::tr;

fn ram_explain() -> &'static str {
    tr!(
        "部署会把 Codex 的 logs_*.sqlite 软链到真正的内存盘（默认 R:），日志写入不再落到 SSD；同时包装 codex 启动器，确保每次启动前内存盘已就绪。state、goals、memories 数据库不受影响。未检测到内存盘工具时会先用 winget 安装 OSFMount。",
        "Deploying symlinks Codex's logs_*.sqlite onto a real RAM disk (R: by default) so log writes stop reaching the SSD, and wraps the codex launcher so the volume is ready before every start. The state, goals and memories databases are untouched. If no RAM-disk tool is found, OSFMount is installed via winget first."
    )
}

fn ram_drive_explain() -> &'static str {
    tr!(
        "内存盘是易失的：重启后内容消失，由登录时的 Ensure 步骤或下一次「重新部署」自动重建。",
        "A RAM disk is volatile: its contents vanish on reboot, and the logon Ensure step or the next Redeploy recreates it."
    )
}

fn guard_explain() -> &'static str {
    tr!(
        "在 logs_N.sqlite 上安装一个 BEFORE INSERT 触发器，让日志插入正常返回成功但不保留行；同时挂载一个只读 Frida 观察器统计命中情况。触发器只作用于 logs 数据库，不会打开或修改 state、goals、memories。",
        "Installs a BEFORE INSERT trigger on logs_N.sqlite so a log insert still returns success but keeps no row, and attaches a read-only Frida observer to count hits. The trigger touches the logs database only: state, goals and memories are never opened or modified."
    )
}

fn logical_explain() -> &'static str {
    tr!(
        "这些是 Codex 在应用层构造的逻辑日志条数与字节，用于证明触发器生效期间确实有日志被尝试写入。它们不是物理写入量、NAND 写入量或擦除次数。",
        "These are the logical log rows and bytes Codex builds at application level, evidence that logs really were attempted while the trigger was active. They are not physical writes, NAND writes or erase counts."
    )
}

fn ntio_explain() -> &'static str {
    tr!(
        "对已识别的 logs_N.sqlite/-wal/-shm 句柄做纯观察：NT 写提交表示写请求被 API 接受，flush 表示刷新返回成功，文件映射次数本身并不等于写盘。内核缓存与映射回写仍需管理员 ETW 验证器才能确认。",
        "Pure observation of the identified logs_N.sqlite/-wal/-shm handles: an NT write submission means the API accepted a write request, a flush means the flush returned success, and a mapped view is not a disk write by itself. Kernel cache and mapped write-back still need the elevated ETW verifier to confirm."
    )
}

fn size_explain() -> &'static str {
    tr!(
        "数据库文件的已分配大小可能不会立即缩小，单看文件大小或行数都无法判断是否发生了文件系统写请求。",
        "The allocated size of a database file may not shrink at once; neither file size nor row count alone tells you whether a filesystem write request happened."
    )
}

impl App {
    pub(crate) fn page_codex(&mut self, ui: &mut Ui) {
        let (title, sub) = crate::app::Tab::Codex.heading();
        shell::page_header(ui, title, sub, |_| {});

        self.codex_ram_card(ui);
        ui.add_space(12.0);
        self.codex_guardian_card(ui);
    }

    fn codex_ram_card(&mut self, ui: &mut Ui) {
        let logs_ram = self
            .status
            .as_ref()
            .map(|s| s.codex_logs_ram)
            .unwrap_or(self.cfg.codex_logs_ram);
        let running = self
            .status
            .as_ref()
            .map(|s| s.codex_running)
            .unwrap_or(false);
        let (ram_tool, ram_drive) = if self.status.is_none() {
            // Offline fallback probe uses the same paths as the daemon.
            detect_ram_tool_local()
        } else {
            self.status
                .as_ref()
                .map(|s| (s.ram_tool.clone(), s.ram_drive_ready))
                .unwrap_or_default()
        };

        let mut deploy = false;
        let mut undo = false;
        let mut dismount = false;
        let mut open_log = false;
        let mut copy_err = false;

        widgets::card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            widgets::section(
                ui,
                tr!("内存盘日志重定向", "RAM-disk log redirection"),
                "logs_*.sqlite → RAM",
                ram_explain(),
            );

            // Four facts as pills instead of four sentences.
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = eframe::egui::Vec2::new(7.0, 6.0);
                if running {
                    widgets::pill(ui, tr!("Codex 运行中", "Codex running"), Tone::Ok);
                } else {
                    widgets::pill(ui, tr!("Codex 未运行", "Codex not running"), Tone::Neutral);
                }
                if logs_ram {
                    widgets::pill(ui, tr!("防护已开", "Protection on"), Tone::Ok);
                } else {
                    widgets::pill(ui, tr!("防护未开", "Protection off"), Tone::Warn);
                }
                if ram_tool.is_empty() {
                    widgets::pill_hint(
                        ui,
                        tr!("内存盘工具未安装", "No RAM-disk tool installed"),
                        Tone::Danger,
                        tr!(
                            "点击「安装工具并部署」时会通过 winget 安装 OSFMount。",
                            "Install tool and deploy installs OSFMount through winget."
                        ),
                    );
                } else {
                    widgets::pill(
                        ui,
                        &tr!(format!("工具 {ram_tool}"), format!("tool {ram_tool}")),
                        Tone::Ok,
                    );
                    if ram_drive {
                        widgets::pill_hint(
                            ui,
                            tr!("R: 已挂载", "R: mounted"),
                            Tone::Ok,
                            ram_drive_explain(),
                        );
                    } else {
                        widgets::pill_hint(
                            ui,
                            tr!("R: 未挂载", "R: not mounted"),
                            Tone::Warn,
                            ram_drive_explain(),
                        );
                    }
                }
            });

            ui.add_space(11.0);
            widgets::note(
                ui,
                Tone::Warn,
                tr!(
                    "建盘需要一次 UAC 确认 · 请先关闭所有 Codex 进程",
                    "Creating the volume needs one UAC prompt · close every Codex process first"
                ),
            );

            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let deploy_label = if self.deploy_busy {
                    tr!("部署中…", "Deploying…")
                } else if ram_tool.is_empty() {
                    tr!("安装工具并部署", "Install tool and deploy")
                } else if !ram_drive || !logs_ram {
                    tr!("一键部署", "Deploy")
                } else {
                    tr!("重新部署", "Redeploy")
                };
                ui.add_enabled_ui(!self.deploy_busy, |ui| {
                    if widgets::button(ui, deploy_label, Btn::Primary).clicked() {
                        deploy = true;
                    }
                });
                ui.add_enabled_ui(!self.deploy_busy, |ui| {
                    if widgets::button(ui, tr!("撤销防护", "Revert protection"), Btn::Secondary)
                        .on_hover_text(tr!(
                            "关闭 logs 链接、登录任务与 PATH 包装，并尝试还原快捷方式。",
                            "Removes the logs link, the logon task and the PATH wrapper, and tries to restore the shortcuts."
                        ))
                        .clicked()
                    {
                        undo = true;
                    }
                });
                let can_dismount = !self.deploy_busy && !self.dismount_busy && ram_drive;
                ui.add_enabled_ui(can_dismount, |ui| {
                    let label = if self.dismount_busy {
                        tr!("卸盘中…", "Dismounting…")
                    } else {
                        tr!("卸下内存盘", "Dismount RAM disk")
                    };
                    if widgets::button(ui, label, Btn::Danger).clicked() {
                        dismount = true;
                    }
                });
            });

            if !self.codex_note.is_empty() {
                ui.add_space(12.0);
                let tone = if self.codex_note_err {
                    Tone::Danger
                } else {
                    Tone::Ok
                };
                let head = if self.codex_note_err {
                    tr!("部署失败 · 展开查看输出", "Deploy failed · expand for the output")
                } else {
                    tr!("部署输出", "Deploy output")
                };
                widgets::note(ui, tone, head);
                ui.add_space(6.0);
                let note = self.codex_note.clone();
                let err = self.codex_note_err;
                widgets::disclosure(
                    ui,
                    "deploy_log",
                    tr!("查看完整输出", "Show the full output"),
                    |ui| {
                        widgets::well().show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            eframe::egui::ScrollArea::vertical()
                                .id_salt("codex_deploy_log")
                                .max_height(220.0)
                                .auto_shrink([false, true])
                                .show(ui, |ui| {
                                    ui.set_min_width(ui.available_width());
                                    ui.add(
                                        eframe::egui::Label::new(
                                            RichText::new(&note)
                                                .size(size::MICRO)
                                                .color(if err { t::DANGER } else { t::INK_2 })
                                                .monospace(),
                                        )
                                        .wrap(),
                                    );
                                });
                        });
                        if err {
                            ui.add_space(8.0);
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 8.0;
                                if widgets::button(ui, tr!("打开完整日志", "Open the full log"), Btn::Ghost)
                                    .clicked()
                                {
                                    open_log = true;
                                }
                                if widgets::button(ui, tr!("复制错误", "Copy the error"), Btn::Ghost)
                                    .clicked()
                                {
                                    copy_err = true;
                                }
                            });
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(tr!(
                                    "完整日志：%LOCALAPPDATA%\\ACDF\\last-deploy.log",
                                    "Full log: %LOCALAPPDATA%\\ACDF\\last-deploy.log"
                                ))
                                .size(size::MICRO)
                                .color(t::INK_4),
                            );
                        }
                    },
                );
            }
        });

        if deploy {
            self.ask_deploy_protect = true;
        }
        if undo {
            self.ask_undeploy_protect = true;
        }
        if dismount {
            self.ask_dismount_ram = true;
        }
        if open_log {
            let p = self.cfg.data_dir.join("last-deploy.log");
            let _ = Command::new("explorer")
                .arg(format!("/select,{}", p.to_string_lossy()))
                .spawn();
        }
        if copy_err {
            ui.ctx().copy_text(self.codex_note.clone());
            self.say_ok(tr!("已复制到剪贴板", "Copied to the clipboard"));
        }
    }

    fn codex_guardian_card(&mut self, ui: &mut Ui) {
        let g = self
            .status
            .as_ref()
            .map(|s| s.guardian.clone())
            .unwrap_or_default();

        let mut toggle: Option<bool> = None;
        let mut measure = false;
        let mut open_tools = false;

        widgets::card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());

            let total = g.codex_pids.len();
            let covered = g.attached_pids.len();
            let (status_text, status_tone) = if !g.enabled {
                (
                    tr!("守护器未启用", "Guardian disabled").to_string(),
                    Tone::Neutral,
                )
            } else if !g.running {
                (
                    tr!("guardian 未运行", "guardian not running").to_string(),
                    Tone::Danger,
                )
            } else if !g.trigger_active {
                (
                    tr!("等待 logs 数据库", "Waiting for a logs database").to_string(),
                    Tone::Warn,
                )
            } else if total == 0 {
                (
                    tr!(
                        "trigger 已验证 · 等待 Codex",
                        "trigger verified · waiting for Codex"
                    )
                    .to_string(),
                    Tone::Ok,
                )
            } else if covered == total {
                (
                    tr!(
                        format!("保护生效 · 观察器 {covered}/{total}"),
                        format!("Protected · observers {covered}/{total}")
                    ),
                    Tone::Ok,
                )
            } else {
                (
                    tr!(
                        format!("trigger 已验证 · 观察器 {covered}/{total}"),
                        format!("trigger verified · observers {covered}/{total}")
                    ),
                    Tone::Warn,
                )
            };

            widgets::section_with(
                ui,
                tr!("ACDF 日志保护", "ACDF log protection"),
                "SQLite trigger",
                guard_explain(),
                |ui| {
                    widgets::pill(ui, &status_text, status_tone);
                },
            );

            widgets::note(
                ui,
                Tone::Info,
                tr!(
                    "仅拦截 logs_*.sqlite 的 INSERT；state、goals、memories 数据库不会被修改",
                    "Only INSERTs into logs_*.sqlite are intercepted; the state, goals and memories databases are never modified"
                ),
            );
            ui.add_space(12.0);

            // The two former multi-line format! blobs, as scannable grids.
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(
                    RichText::new(tr!("逻辑命中", "Logical hits"))
                        .size(size::MICRO)
                        .strong()
                        .color(t::INK_2),
                );
                widgets::hint(ui, logical_explain());
            });
            ui.add_space(7.0);
            widgets::stat_grid(
                ui,
                5,
                &[
                    stat(
                        tr!("日志条数", "Log rows"),
                        fmt_count(g.observed_log_entries),
                    ),
                    stat(
                        tr!("逻辑字节", "Logical bytes"),
                        fmt_mib(g.observed_log_bytes),
                    ),
                    stat(
                        tr!("观察器会话", "Observer sessions"),
                        fmt_count(g.attach_sessions),
                    ),
                    stat(
                        tr!("trigger 安装", "Trigger installs"),
                        fmt_count(g.trigger_installs),
                    ),
                    stat(
                        tr!("统计落盘", "Stats flushes"),
                        fmt_count(g.checkpoint_writes),
                    ),
                ],
            );

            widgets::rule(ui);

            let io_color = if g.observed_log_write_calls == 0 {
                t::OK
            } else {
                t::WARN
            };
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(
                    RichText::new(tr!("日志文件 NT I/O", "Log-file NT I/O"))
                        .size(size::MICRO)
                        .strong()
                        .color(t::INK_2),
                );
                widgets::hint(ui, ntio_explain());
            });
            ui.add_space(7.0);
            widgets::stat_grid(
                ui,
                3,
                &[
                    stat(
                        tr!("写提交", "Write calls"),
                        fmt_count(g.observed_log_write_calls),
                    )
                    .tone(io_color),
                    stat(
                        tr!("写字节", "Write bytes"),
                        fmt_mib(g.observed_log_write_bytes),
                    )
                    .tone(io_color),
                    stat("flush", fmt_count(g.observed_log_flush_calls)),
                    stat(
                        tr!("文件映射", "Mapped views"),
                        fmt_count(g.observed_log_mapped_views),
                    ),
                    stat(
                        tr!("当前句柄", "Live handles"),
                        fmt_count(g.tracked_log_handles),
                    ),
                    stat(
                        tr!("累计发现句柄", "Handles discovered"),
                        fmt_count(g.observed_log_handle_discoveries),
                    ),
                ],
            );

            if let Some(error) = g.last_error.as_deref() {
                ui.add_space(4.0);
                widgets::note(ui, Tone::Danger, error);
            }

            ui.add_space(6.0);
            let db = g.protected_database.clone();
            let dropped =
                g.dropped_write_calls > 0 || g.dropped_bytes > 0 || g.suppressed_flush_calls > 0;
            let dropped_calls = g.dropped_write_calls;
            let dropped_bytes = g.dropped_bytes;
            let dropped_flush = g.suppressed_flush_calls;
            widgets::disclosure(
                ui,
                "guard_detail",
                tr!("计量口径与诊断", "What is counted, and diagnostics"),
                |ui| {
                    widgets::bullet(ui, logical_explain());
                    widgets::bullet(ui, ntio_explain());
                    widgets::bullet(
                        ui,
                        tr!(
                            "累计值先保存在内存，每 10 分钟及正常退出时写入 guardian-stats.json。",
                            "Totals live in memory and are written to guardian-stats.json every 10 minutes and on a clean exit."
                        ),
                    );
                    if let Some(path) = db {
                        ui.add_space(4.0);
                        widgets::path_row(ui, tr!("数据库", "Database"), &path);
                    }
                    if dropped {
                        ui.add_space(6.0);
                        widgets::note(
                            ui,
                            Tone::Warn,
                            &tr!(
                                format!(
                                    "历史危险实验（已不再启用）：假返回写调用 {} 次 · {} · 刷新 {} 次",
                                    fmt_count(dropped_calls),
                                    fmt_mib(dropped_bytes),
                                    fmt_count(dropped_flush),
                                ),
                                format!(
                                    "Retired dangerous experiment: {} faked write calls · {} · {} flushes",
                                    fmt_count(dropped_calls),
                                    fmt_mib(dropped_bytes),
                                    fmt_count(dropped_flush),
                                )
                            ),
                        );
                    }
                },
            );

            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if g.enabled {
                    if widgets::button(ui, tr!("停止自动守护", "Stop guarding"), Btn::Secondary)
                        .on_hover_text(tr!(
                            "停止自动验证与观察器；已安装的持久 trigger 不会被删除。",
                            "Stops the automatic verification and the observer; an installed persistent trigger is not removed."
                        ))
                        .clicked()
                    {
                        toggle = Some(false);
                    }
                } else if widgets::button(
                    ui,
                    tr!("启用日志保护", "Enable log protection"),
                    Btn::Primary,
                )
                .clicked()
                {
                    toggle = Some(true);
                }
                if widgets::button(ui, tr!("查看 logs 占用", "Inspect logs size"), Btn::Ghost)
                    .on_hover_text(size_explain())
                    .clicked()
                {
                    measure = true;
                }
                if widgets::button(ui, tr!("打开工具目录", "Open the tools folder"), Btn::Ghost)
                    .clicked()
                {
                    open_tools = true;
                }
            });

            if !self.hook_note.is_empty() {
                ui.add_space(10.0);
                widgets::note(
                    ui,
                    if self.hook_err {
                        Tone::Danger
                    } else {
                        Tone::Ok
                    },
                    &self.hook_note,
                );
            }
        });

        if let Some(enabled) = toggle {
            self.set_guardian(enabled);
        }
        if measure {
            self.start_measure_logs();
        }
        if open_tools {
            if let Some(dir) = find_exp_hook_dir() {
                let _ = Command::new("explorer")
                    .arg(dir.to_string_lossy().as_ref())
                    .spawn();
            } else {
                self.hook_err = true;
                self.hook_note = missing_tools_dir();
            }
        }
    }

    fn start_measure_logs(&mut self) {
        let Some(dir) = find_exp_hook_dir() else {
            self.hook_err = true;
            self.hook_note = missing_tools_dir();
            return;
        };
        let script = dir.join("measure-logs.ps1");
        let pwsh = which_pwsh();
        #[cfg(windows)]
        use std::os::windows::process::CommandExt;
        let mut cmd = Command::new(&pwsh);
        cmd.args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
            script.to_string_lossy().as_ref(),
            "-Watch",
        ]);
        #[cfg(windows)]
        cmd.creation_flags(0x0000_0010);
        match cmd.spawn() {
            Ok(_) => {
                self.hook_err = false;
                self.hook_note = tr!(
                    "已打开 logs 占用监视窗口，会持续刷新。",
                    "Opened the logs-size watcher; it keeps refreshing."
                )
                .into();
            }
            Err(e) => {
                self.hook_err = true;
                self.hook_note = tr!(
                    format!("无法打开监视窗口：{e}"),
                    format!("Cannot open the watcher window: {e}")
                );
            }
        }
    }
}

fn missing_tools_dir() -> String {
    tr!(
        "找不到工具目录 tools/exp-write-hook · 请从源码目录启动 GUI".to_string(),
        "tools/exp-write-hook not found · start the GUI from the source tree".to_string()
    )
}
