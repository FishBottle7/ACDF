//! Settings. Every checkbox became an animated switch and every slider a
//! label/value row, so the page reads as a control panel; the paragraphs that
//! used to sit under each group now hang off hint icons.

use eframe::egui::{RichText, Ui};

use crate::app::{two_columns, App};
use crate::sysenv::{MONITOR_TASK_NAME, TRAY_TASK_NAME};
use crate::theme::{self as t, size};
use crate::ui::shell;
use crate::ui::widgets::{self, Btn, Tone};
use disk_watch_core::{tr, Config, Lang};

const MB: f64 = 1024.0 * 1024.0;

fn etw_explain() -> &'static str {
    tr!(
        "勾选并保存会弹出一次 UAC，把 ACDF-Monitor 计划任务改为最高权限运行；GUI 自身始终保持普通权限。ETW 开启后 GUI 只请求该任务，不会用普通权限 daemon 抢占全局互斥锁。",
        "Ticking this and saving raises one UAC prompt and switches the ACDF-Monitor scheduled task to run with highest privileges; the GUI itself always stays unelevated. With ETW on the GUI only starts that task, so no unelevated daemon can take the global mutex first."
    )
}

fn tray_explain() -> &'static str {
    tr!(
        "注册普通权限的 ACDF-Tray 登录任务，以 --tray 隐藏启动：此时只运行托盘消息泵，首次点击「显示 ACDF」才创建窗口。",
        "Registers the unelevated ACDF-Tray logon task, started hidden with --tray: only the tray message pump runs until the first Show ACDF click creates the window."
    )
}

fn tasks_explain() -> &'static str {
    tr!(
        "保存时会同步两个当前用户的登录计划任务：ACDF-Monitor 启动后台 daemon，ACDF-Tray 启动托盘 GUI。",
        "Saving reconciles two logon tasks for the current user: ACDF-Monitor starts the background daemon, ACDF-Tray starts the tray GUI."
    )
}

fn full_write_explain() -> &'static str {
    tr!(
        "默认关闭。关闭后整盘总写入超标不再报警，只保留 ETW 的单应用写盘告警，避免用整盘总量替代单应用归因。",
        "Off by default. While off, the whole-disk write total never raises an alert and only per-app ETW write alerts remain, so an aggregate figure never stands in for real attribution."
    )
}

fn full_read_explain() -> &'static str {
    tr!(
        "默认关闭。关闭后整盘总读取超标不再报警，只保留 ETW 的单应用读盘告警。",
        "Off by default. While off, the whole-disk read total never raises an alert and only per-app ETW read alerts remain."
    )
}

fn app_explain() -> &'static str {
    tr!(
        "单个应用持续超过阈值才会报警。告警展示的是该应用在持续期内的平均速度；持续秒数沿用上方「整盘阈值」中的持续设置。",
        "One process has to stay above the threshold to raise an alert. The alert reports its average rate over the episode; the sustain seconds come from the whole-disk thresholds above."
    )
}

fn ratio_explain() -> &'static str {
    tr!(
        "读写比门限：只有读速率达到写速率的这个倍数时才判定为扫盘，避免把正常的读写混合流量误判。",
        "Read/write ratio gate: a read burst only counts as disk scanning once reads reach this multiple of writes, which keeps ordinary mixed traffic from tripping it."
    )
}

fn sample_explain() -> &'static str {
    tr!(
        "PDH 轮询周期。数值越小曲线越细腻，CPU 占用略升；GUI 会自动跟随该周期刷新，无需单独设置。",
        "PDH poll period. Shorter means a finer curve and slightly more CPU; the GUI follows this period on its own, so there is nothing else to set."
    )
}

fn cooldown_explain() -> &'static str {
    tr!(
        "同一类告警在这段时间内不会重复通知。",
        "The same kind of alert will not notify again within this window."
    )
}

fn sustain_explain() -> &'static str {
    tr!(
        "必须连续超过阈值这么多秒才报警，用于过滤瞬时尖峰。",
        "The threshold has to be exceeded continuously for this many seconds, which filters out momentary spikes."
    )
}

fn language_explain() -> &'static str {
    tr!(
        "立即生效并保存，同时决定通知里的文字。",
        "Applies and saves immediately, and also sets the language of the notifications."
    )
}

impl App {
    pub(crate) fn page_settings(&mut self, ui: &mut Ui) {
        let (title, sub) = crate::app::Tab::Settings.heading();
        let mut reload = false;
        let mut save = false;
        shell::page_header(ui, title, sub, |ui| {
            let label = if self.daemon_job_busy {
                tr!("处理中…", "Working…")
            } else {
                tr!("保存", "Save")
            };
            ui.add_enabled_ui(!self.daemon_job_busy, |ui| {
                if widgets::button_sized(ui, label, Btn::Primary, 92.0).clicked() {
                    save = true;
                }
            });
            if widgets::button(ui, tr!("重新加载", "Reload"), Btn::Secondary).clicked() {
                reload = true;
            }
            if self.settings_dirty {
                widgets::pill(ui, tr!("有未保存更改", "Unsaved changes"), Tone::Warn);
            }
        });
        if reload {
            self.load_settings_from_daemon();
        }
        if save {
            self.save_settings();
        }

        self.settings_runtime_card(ui);
        ui.add_space(12.0);

        let mut dirty = false;
        let mut language: Option<Lang> = None;
        two_columns(ui, 14.0, |left, right| {
            dirty |= self.settings_sampling_card(left);
            left.add_space(12.0);
            dirty |= self.settings_disk_thresholds_card(left);
            left.add_space(12.0);
            dirty |= self.settings_app_thresholds_card(left);

            language = self.settings_language_card(right);
            right.add_space(12.0);
            dirty |= self.settings_alerts_card(right);
            right.add_space(12.0);
            dirty |= self.settings_startup_card(right);
            right.add_space(12.0);
            self.settings_paths_card(right);
        });

        if let Some(language) = language {
            self.set_language(ui.ctx(), language);
        }
        if dirty {
            self.settings_dirty = true;
        }
    }

    /// The one setting that takes effect without Save: a display preference
    /// left pending behind a button would leave the page half-translated.
    fn settings_language_card(&mut self, ui: &mut Ui) -> Option<Lang> {
        let mut picked = None;
        widgets::card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            widgets::section(
                ui,
                tr!("界面语言", "Language"),
                tr!("立即生效", "applies at once"),
                language_explain(),
            );
            let labels: Vec<&str> = Lang::ALL.iter().map(|l| l.native_name()).collect();
            let mut index = self.settings.language.index();
            if widgets::segmented(ui, "language", &mut index, &labels) {
                picked = Some(Lang::from_index(index));
            }
        });
        picked
    }

    fn settings_runtime_card(&self, ui: &mut Ui) {
        widgets::card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            widgets::section_with(
                ui,
                tr!("运行状态", "Runtime"),
                tr!("启动链路", "startup chain"),
                tasks_explain(),
                |ui| {
                    if !self.settings_note.is_empty() {
                        ui.label(
                            RichText::new(&self.settings_note)
                                .size(size::MICRO)
                                .color(t::INK_3),
                        );
                    }
                },
            );
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = eframe::egui::Vec2::new(7.0, 6.0);

                let online = self.status.as_ref().map(|s| s.running).unwrap_or(false);
                if online {
                    widgets::pill(ui, tr!("daemon 在线", "daemon online"), Tone::Ok);
                } else {
                    widgets::pill(ui, tr!("daemon 离线", "daemon offline"), Tone::Warn);
                }

                match self.status.as_ref() {
                    Some(s) if s.etw_active => widgets::pill_hint(
                        ui,
                        &tr!(
                            format!("ETW 运行中 · {} 事件", s.etw_events),
                            format!("ETW running · {} events", s.etw_events)
                        ),
                        Tone::Ok,
                        etw_explain(),
                    ),
                    Some(s) if s.etw_disk => widgets::pill_hint(
                        ui,
                        tr!(
                            "ETW 已配置 · 等待最高权限任务",
                            "ETW configured · waiting for the elevated task"
                        ),
                        Tone::Warn,
                        s.etw_error.as_deref().unwrap_or(etw_explain()),
                    ),
                    _ => widgets::pill_hint(
                        ui,
                        tr!("ETW 未启用", "ETW off"),
                        Tone::Neutral,
                        etw_explain(),
                    ),
                }

                if self.settings.start_gui_at_login {
                    widgets::pill_hint(
                        ui,
                        &tr!(
                            format!("托盘自启 · {TRAY_TASK_NAME}"),
                            format!("tray autostart · {TRAY_TASK_NAME}")
                        ),
                        Tone::Ok,
                        tray_explain(),
                    );
                } else {
                    widgets::pill_hint(
                        ui,
                        tr!("托盘自启已关", "tray autostart off"),
                        Tone::Neutral,
                        tray_explain(),
                    );
                }

                widgets::pill_hint(
                    ui,
                    &tr!(
                        format!("后台任务 {MONITOR_TASK_NAME}"),
                        format!("background task {MONITOR_TASK_NAME}")
                    ),
                    Tone::Neutral,
                    tasks_explain(),
                );
            });
        });
    }

    fn settings_sampling_card(&mut self, ui: &mut Ui) -> bool {
        let mut dirty = false;
        widgets::card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            widgets::section(ui, tr!("采样与冷却", "Sampling and cooldown"), "", "");
            let mut ms = self.settings.sample_interval_ms as f64;
            if widgets::slider_row(
                ui,
                tr!("采样周期", "Sample period"),
                &mut ms,
                200.0..=2000.0,
                " ms",
                0,
                sample_explain(),
            ) {
                self.settings.sample_interval_ms = ms.round() as u32;
                dirty = true;
            }
            let mut cd = self.settings.cooldown_sec as f64;
            if widgets::slider_row(
                ui,
                tr!("告警冷却", "Alert cooldown"),
                &mut cd,
                10.0..=600.0,
                " s",
                0,
                cooldown_explain(),
            ) {
                self.settings.cooldown_sec = cd.round() as u32;
                dirty = true;
            }
        });
        dirty
    }

    fn settings_disk_thresholds_card(&mut self, ui: &mut Ui) -> bool {
        let mut dirty = false;
        widgets::card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            widgets::section(
                ui,
                tr!("整盘阈值", "Whole-disk thresholds"),
                tr!("物理盘总量", "physical totals"),
                tr!(
                    "针对整块物理盘的读写总量。是否真的据此报警，由右侧「告警与通知」中的两个开关决定。",
                    "Totals for the whole physical disk. Whether they actually raise an alert is decided by the two switches under Alerts on the right."
                ),
            );

            let mut wb = self.settings.write_bytes_threshold as f64 / MB;
            if widgets::slider_row(
                ui,
                tr!("写盘速率", "Write rate"),
                &mut wb,
                1.0..=200.0,
                " MB/s",
                0,
                "",
            ) {
                self.settings.write_bytes_threshold = (wb * MB).round() as u64;
                dirty = true;
            }
            let mut wi = self.settings.write_iops_threshold;
            if widgets::slider_row(
                ui,
                tr!("写 IOPS", "Write IOPS"),
                &mut wi,
                50.0..=5000.0,
                " /s",
                0,
                "",
            ) {
                self.settings.write_iops_threshold = wi;
                dirty = true;
            }
            let mut ws = self.settings.write_sustain_sec as f64;
            if widgets::slider_row(
                ui,
                tr!("写持续", "Write sustain"),
                &mut ws,
                1.0..=30.0,
                " s",
                0,
                sustain_explain(),
            ) {
                self.settings.write_sustain_sec = ws.round() as u32;
                dirty = true;
            }

            widgets::rule(ui);

            let mut rb = self.settings.read_bytes_threshold as f64 / MB;
            if widgets::slider_row(
                ui,
                tr!("扫盘速率", "Read rate"),
                &mut rb,
                5.0..=500.0,
                " MB/s",
                0,
                "",
            ) {
                self.settings.read_bytes_threshold = (rb * MB).round() as u64;
                dirty = true;
            }
            let mut rs = self.settings.read_sustain_sec as f64;
            if widgets::slider_row(
                ui,
                tr!("读持续", "Read sustain"),
                &mut rs,
                1.0..=30.0,
                " s",
                0,
                sustain_explain(),
            ) {
                self.settings.read_sustain_sec = rs.round() as u32;
                dirty = true;
            }
        });
        dirty
    }

    fn settings_app_thresholds_card(&mut self, ui: &mut Ui) -> bool {
        let mut dirty = false;
        widgets::card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            widgets::section(
                ui,
                tr!("单应用阈值", "Per-app thresholds"),
                tr!("ETW 归因", "ETW attribution"),
                app_explain(),
            );

            let mut awb = self.settings.app_write_bytes_threshold as f64 / MB;
            if widgets::slider_row(
                ui,
                tr!("单应用写", "App write"),
                &mut awb,
                0.2..=50.0,
                " MB/s",
                1,
                "",
            ) {
                self.settings.app_write_bytes_threshold = (awb * MB).round() as u64;
                dirty = true;
            }
            let mut arb = self.settings.app_read_bytes_threshold as f64 / MB;
            if widgets::slider_row(
                ui,
                tr!("单应用读", "App read"),
                &mut arb,
                1.0..=500.0,
                " MB/s",
                0,
                "",
            ) {
                self.settings.app_read_bytes_threshold = (arb * MB).round() as u64;
                dirty = true;
            }
            let mut ratio = self.settings.app_read_write_ratio;
            if widgets::slider_row(
                ui,
                tr!("读写比", "Read/write ratio"),
                &mut ratio,
                1.0..=20.0,
                "×",
                1,
                ratio_explain(),
            ) {
                self.settings.app_read_write_ratio = ratio;
                dirty = true;
            }
        });
        dirty
    }

    fn settings_alerts_card(&mut self, ui: &mut Ui) -> bool {
        let mut dirty = false;
        widgets::card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            widgets::section(ui, tr!("告警与通知", "Alerts and notifications"), "", "");
            dirty |= widgets::toggle(
                ui,
                &mut self.settings.full_disk_write_alert,
                tr!("整盘写入报警", "Whole-disk write alert"),
                full_write_explain(),
            );
            dirty |= widgets::toggle(
                ui,
                &mut self.settings.full_disk_read_alert,
                tr!("整盘读取报警", "Whole-disk read alert"),
                full_read_explain(),
            );
            dirty |= widgets::toggle(
                ui,
                &mut self.settings.silent_mode,
                tr!("静默模式", "Silent mode"),
                tr!(
                    "继续采集、排行与记录，但不发送任何系统通知。托盘菜单也可切换。",
                    "Keeps measuring, ranking and recording, but sends no system notification. The tray menu toggles it too."
                ),
            );
            dirty |= widgets::toggle(
                ui,
                &mut self.settings.persist_stats,
                tr!("告警落盘", "Log alerts to disk"),
                tr!(
                    "把每条告警追加写入 stats.jsonl，便于事后分析。",
                    "Appends every alert to stats.jsonl for later analysis."
                ),
            );
            dirty |= widgets::toggle(
                ui,
                &mut self.settings.codex_notify,
                tr!("Codex 新日志文件提示", "Notify about new Codex log files"),
                tr!(
                    "检测到新增或更名的 logs_*.sqlite 文件时提示一次；不判断写入速率，也不自动修改文件或杀进程。",
                    "Notifies once when a logs_*.sqlite file appears or is renamed. It judges no write rate, and never modifies a file or kills a process."
                ),
            );
        });
        dirty
    }

    fn settings_startup_card(&mut self, ui: &mut Ui) -> bool {
        let mut dirty = false;
        widgets::card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            widgets::section(
                ui,
                tr!("启动与权限", "Startup and rights"),
                tr!("保存后自动同步", "reconciled on save"),
                tasks_explain(),
            );
            dirty |= widgets::toggle(
                ui,
                &mut self.settings.start_gui_at_login,
                tr!("登录后启动托盘 GUI", "Start the tray GUI at logon"),
                tray_explain(),
            );
            dirty |= widgets::toggle(
                ui,
                &mut self.settings.etw_disk,
                tr!("ETW 磁盘追踪", "ETW disk tracing"),
                etw_explain(),
            );
            if self.settings.etw_disk && !self.cfg.etw_disk {
                ui.add_space(8.0);
                widgets::note(
                    ui,
                    Tone::Warn,
                    tr!(
                        "保存时会请求一次 UAC 以注册最高权限任务",
                        "Saving raises one UAC prompt to register the elevated task"
                    ),
                );
            }
        });
        dirty
    }

    fn settings_paths_card(&self, ui: &mut Ui) {
        widgets::card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            widgets::section(
                ui,
                tr!("路径与诊断", "Paths and diagnostics"),
                tr!("只读 · 点击复制", "read-only · click to copy"),
                "",
            );
            widgets::path_row(
                ui,
                tr!("配置", "Config"),
                &Config::path().display().to_string(),
            );
            widgets::path_row(
                ui,
                tr!("数据", "Data"),
                &self.settings.data_dir.display().to_string(),
            );
            widgets::path_row(ui, "Codex", &self.settings.codex_home.display().to_string());
        });
    }
}
