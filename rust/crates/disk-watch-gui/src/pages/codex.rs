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

const RAM_EXPLAIN: &str = "部署会把 Codex 的 logs_*.sqlite 软链到真正的内存盘（默认 R:），日志写入不再落到 SSD；同时包装 codex 启动器，确保每次启动前内存盘已就绪。state、goals、memories 数据库不受影响。未检测到内存盘工具时会先用 winget 安装 OSFMount。";
const RAM_DRIVE_EXPLAIN: &str =
    "内存盘是易失的：重启后内容消失，由登录时的 Ensure 步骤或下一次「重新部署」自动重建。";
const GUARD_EXPLAIN: &str = "在 logs_N.sqlite 上安装一个 BEFORE INSERT 触发器，让日志插入正常返回成功但不保留行；同时挂载一个只读 Frida 观察器统计命中情况。触发器只作用于 logs 数据库，不会打开或修改 state、goals、memories。";
const LOGICAL_EXPLAIN: &str = "这些是 Codex 在应用层构造的逻辑日志条数与字节，用于证明触发器生效期间确实有日志被尝试写入。它们不是物理写入量、NAND 写入量或擦除次数。";
const NTIO_EXPLAIN: &str = "对已识别的 logs_N.sqlite/-wal/-shm 句柄做纯观察：NT 写提交表示写请求被 API 接受，flush 表示刷新返回成功，文件映射次数本身并不等于写盘。内核缓存与映射回写仍需管理员 ETW 验证器才能确认。";
const SIZE_EXPLAIN: &str =
    "数据库文件的已分配大小可能不会立即缩小，单看文件大小或行数都无法判断是否发生了文件系统写请求。";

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
            widgets::section(ui, "内存盘日志重定向", "logs_*.sqlite → RAM", RAM_EXPLAIN);

            // Four facts as pills instead of four sentences.
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = eframe::egui::Vec2::new(7.0, 6.0);
                if running {
                    widgets::pill(ui, "Codex 运行中", Tone::Ok);
                } else {
                    widgets::pill(ui, "Codex 未运行", Tone::Neutral);
                }
                if logs_ram {
                    widgets::pill(ui, "防护已开", Tone::Ok);
                } else {
                    widgets::pill(ui, "防护未开", Tone::Warn);
                }
                if ram_tool.is_empty() {
                    widgets::pill_hint(
                        ui,
                        "内存盘工具未安装",
                        Tone::Danger,
                        "点击「安装工具并部署」时会通过 winget 安装 OSFMount。",
                    );
                } else {
                    widgets::pill(ui, &format!("工具 {ram_tool}"), Tone::Ok);
                    if ram_drive {
                        widgets::pill_hint(ui, "R: 已挂载", Tone::Ok, RAM_DRIVE_EXPLAIN);
                    } else {
                        widgets::pill_hint(ui, "R: 未挂载", Tone::Warn, RAM_DRIVE_EXPLAIN);
                    }
                }
            });

            ui.add_space(11.0);
            widgets::note(
                ui,
                Tone::Warn,
                "建盘需要一次 UAC 确认 · 请先关闭所有 Codex 进程",
            );

            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                let deploy_label = if self.deploy_busy {
                    "部署中…"
                } else if ram_tool.is_empty() {
                    "安装工具并部署"
                } else if !ram_drive || !logs_ram {
                    "一键部署"
                } else {
                    "重新部署"
                };
                ui.add_enabled_ui(!self.deploy_busy, |ui| {
                    if widgets::button(ui, deploy_label, Btn::Primary).clicked() {
                        deploy = true;
                    }
                });
                ui.add_enabled_ui(!self.deploy_busy, |ui| {
                    if widgets::button(ui, "撤销防护", Btn::Secondary)
                        .on_hover_text("关闭 logs 链接、登录任务与 PATH 包装，并尝试还原快捷方式。")
                        .clicked()
                    {
                        undo = true;
                    }
                });
                let can_dismount = !self.deploy_busy && !self.dismount_busy && ram_drive;
                ui.add_enabled_ui(can_dismount, |ui| {
                    let label = if self.dismount_busy {
                        "卸盘中…"
                    } else {
                        "卸下内存盘"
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
                    "部署失败 · 展开查看输出"
                } else {
                    "部署输出"
                };
                widgets::note(ui, tone, head);
                ui.add_space(6.0);
                let note = self.codex_note.clone();
                let err = self.codex_note_err;
                widgets::disclosure(ui, "deploy_log", "查看完整输出", |ui| {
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
                            if widgets::button(ui, "打开完整日志", Btn::Ghost).clicked() {
                                open_log = true;
                            }
                            if widgets::button(ui, "复制错误", Btn::Ghost).clicked() {
                                copy_err = true;
                            }
                        });
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new("完整日志：%LOCALAPPDATA%\\ACDF\\last-deploy.log")
                                .size(size::MICRO)
                                .color(t::INK_4),
                        );
                    }
                });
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
            self.say_ok("已复制到剪贴板");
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
                ("守护器未启用".to_string(), Tone::Neutral)
            } else if !g.running {
                ("guardian 未运行".to_string(), Tone::Danger)
            } else if !g.trigger_active {
                ("等待 logs 数据库".to_string(), Tone::Warn)
            } else if total == 0 {
                ("trigger 已验证 · 等待 Codex".to_string(), Tone::Ok)
            } else if covered == total {
                (format!("保护生效 · 观察器 {covered}/{total}"), Tone::Ok)
            } else {
                (
                    format!("trigger 已验证 · 观察器 {covered}/{total}"),
                    Tone::Warn,
                )
            };

            widgets::section_with(
                ui,
                "ACDF 日志保护",
                "SQLite trigger",
                GUARD_EXPLAIN,
                |ui| {
                    widgets::pill(ui, &status_text, status_tone);
                },
            );

            widgets::note(
                ui,
                Tone::Info,
                "仅拦截 logs_*.sqlite 的 INSERT；state、goals、memories 数据库不会被修改",
            );
            ui.add_space(12.0);

            // The two former multi-line format! blobs, as scannable grids.
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(
                    RichText::new("逻辑命中")
                        .size(size::MICRO)
                        .strong()
                        .color(t::INK_2),
                );
                widgets::hint(ui, LOGICAL_EXPLAIN);
            });
            ui.add_space(7.0);
            widgets::stat_grid(
                ui,
                5,
                &[
                    stat("日志条数", fmt_count(g.observed_log_entries)),
                    stat("逻辑字节", fmt_mib(g.observed_log_bytes)),
                    stat("观察器会话", fmt_count(g.attach_sessions)),
                    stat("trigger 安装", fmt_count(g.trigger_installs)),
                    stat("统计落盘", fmt_count(g.checkpoint_writes)),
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
                    RichText::new("日志文件 NT I/O")
                        .size(size::MICRO)
                        .strong()
                        .color(t::INK_2),
                );
                widgets::hint(ui, NTIO_EXPLAIN);
            });
            ui.add_space(7.0);
            widgets::stat_grid(
                ui,
                3,
                &[
                    stat("写提交", fmt_count(g.observed_log_write_calls)).tone(io_color),
                    stat("写字节", fmt_mib(g.observed_log_write_bytes)).tone(io_color),
                    stat("flush", fmt_count(g.observed_log_flush_calls)),
                    stat("文件映射", fmt_count(g.observed_log_mapped_views)),
                    stat("当前句柄", fmt_count(g.tracked_log_handles)),
                    stat("累计发现句柄", fmt_count(g.observed_log_handle_discoveries)),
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
            widgets::disclosure(ui, "guard_detail", "计量口径与诊断", |ui| {
                widgets::bullet(ui, LOGICAL_EXPLAIN);
                widgets::bullet(ui, NTIO_EXPLAIN);
                widgets::bullet(
                    ui,
                    "累计值先保存在内存，每 10 分钟及正常退出时写入 guardian-stats.json。",
                );
                if let Some(path) = db {
                    ui.add_space(4.0);
                    widgets::path_row(ui, "数据库", &path);
                }
                if dropped {
                    ui.add_space(6.0);
                    widgets::note(
                        ui,
                        Tone::Warn,
                        &format!(
                            "历史危险实验（已不再启用）：假返回写调用 {} 次 · {} · 刷新 {} 次",
                            fmt_count(dropped_calls),
                            fmt_mib(dropped_bytes),
                            fmt_count(dropped_flush),
                        ),
                    );
                }
            });

            ui.add_space(12.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                if g.enabled {
                    if widgets::button(ui, "停止自动守护", Btn::Secondary)
                        .on_hover_text("停止自动验证与观察器；已安装的持久 trigger 不会被删除。")
                        .clicked()
                    {
                        toggle = Some(false);
                    }
                } else if widgets::button(ui, "启用日志保护", Btn::Primary).clicked() {
                    toggle = Some(true);
                }
                if widgets::button(ui, "查看 logs 占用", Btn::Ghost)
                    .on_hover_text(SIZE_EXPLAIN)
                    .clicked()
                {
                    measure = true;
                }
                if widgets::button(ui, "打开工具目录", Btn::Ghost).clicked() {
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
                self.hook_note =
                    "找不到工具目录 tools/exp-write-hook · 请从源码目录启动 GUI".into();
            }
        }
    }

    fn start_measure_logs(&mut self) {
        let Some(dir) = find_exp_hook_dir() else {
            self.hook_err = true;
            self.hook_note = "找不到工具目录 tools/exp-write-hook · 请从源码目录启动 GUI".into();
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
                self.hook_note = "已打开 logs 占用监视窗口，会持续刷新。".into();
            }
            Err(e) => {
                self.hook_err = true;
                self.hook_note = format!("无法打开监视窗口：{e}");
            }
        }
    }
}
