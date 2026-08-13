//! Settings. Every checkbox became an animated switch and every slider a
//! label/value row, so the page reads as a control panel; the paragraphs that
//! used to sit under each group now hang off hint icons.

use eframe::egui::{RichText, Ui};

use crate::app::{two_columns, App};
use crate::sysenv::{MONITOR_TASK_NAME, TRAY_TASK_NAME};
use crate::theme::{self as t, size};
use crate::ui::shell;
use crate::ui::widgets::{self, Btn, Tone};
use disk_watch_core::Config;

const MB: f64 = 1024.0 * 1024.0;

const ETW_EXPLAIN: &str = "勾选并保存会弹出一次 UAC，把 ACDF-Monitor 计划任务改为最高权限运行；GUI 自身始终保持普通权限。ETW 开启后 GUI 只请求该任务，不会用普通权限 daemon 抢占全局互斥锁。";
const TRAY_EXPLAIN: &str = "注册普通权限的 ACDF-Tray 登录任务，以 --tray 隐藏启动：此时只运行托盘消息泵，首次点击「显示 ACDF」才创建窗口。";
const TASKS_EXPLAIN: &str = "保存时会同步两个当前用户的登录计划任务：ACDF-Monitor 启动后台 daemon，ACDF-Tray 启动托盘 GUI。";
const FULL_WRITE_EXPLAIN: &str =
    "默认关闭。关闭后整盘总写入超标不再报警，只保留 ETW 的单应用写盘告警，避免用整盘总量替代单应用归因。";
const FULL_READ_EXPLAIN: &str =
    "默认关闭。关闭后整盘总读取超标不再报警，只保留 ETW 的单应用读盘告警。";
const APP_EXPLAIN: &str = "单个应用持续超过阈值才会报警。告警展示的是该应用在持续期内的平均速度；持续秒数沿用上方「整盘阈值」中的持续设置。";
const RATIO_EXPLAIN: &str =
    "读写比门限：只有读速率达到写速率的这个倍数时才判定为扫盘，避免把正常的读写混合流量误判。";
const SAMPLE_EXPLAIN: &str =
    "PDH 轮询周期。数值越小曲线越细腻，CPU 占用略升；GUI 会自动跟随该周期刷新，无需单独设置。";
const COOLDOWN_EXPLAIN: &str = "同一类告警在这段时间内不会重复通知。";
const SUSTAIN_EXPLAIN: &str = "必须连续超过阈值这么多秒才报警，用于过滤瞬时尖峰。";

impl App {
    pub(crate) fn page_settings(&mut self, ui: &mut Ui) {
        let (title, sub) = crate::app::Tab::Settings.heading();
        let mut reload = false;
        let mut save = false;
        shell::page_header(ui, title, sub, |ui| {
            let label = if self.daemon_job_busy {
                "处理中…"
            } else {
                "保存"
            };
            ui.add_enabled_ui(!self.daemon_job_busy, |ui| {
                if widgets::button_sized(ui, label, Btn::Primary, 92.0).clicked() {
                    save = true;
                }
            });
            if widgets::button(ui, "重新加载", Btn::Secondary).clicked() {
                reload = true;
            }
            if self.settings_dirty {
                widgets::pill(ui, "有未保存更改", Tone::Warn);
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
        two_columns(ui, 14.0, |left, right| {
            dirty |= self.settings_sampling_card(left);
            left.add_space(12.0);
            dirty |= self.settings_disk_thresholds_card(left);
            left.add_space(12.0);
            dirty |= self.settings_app_thresholds_card(left);

            dirty |= self.settings_alerts_card(right);
            right.add_space(12.0);
            dirty |= self.settings_startup_card(right);
            right.add_space(12.0);
            self.settings_paths_card(right);
        });

        if dirty {
            self.settings_dirty = true;
        }
    }

    fn settings_runtime_card(&self, ui: &mut Ui) {
        widgets::card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            widgets::section_with(ui, "运行状态", "启动链路", TASKS_EXPLAIN, |ui| {
                if !self.settings_note.is_empty() {
                    ui.label(
                        RichText::new(&self.settings_note)
                            .size(size::MICRO)
                            .color(t::INK_3),
                    );
                }
            });
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing = eframe::egui::Vec2::new(7.0, 6.0);

                let online = self.status.as_ref().map(|s| s.running).unwrap_or(false);
                if online {
                    widgets::pill(ui, "daemon 在线", Tone::Ok);
                } else {
                    widgets::pill(ui, "daemon 离线", Tone::Warn);
                }

                match self.status.as_ref() {
                    Some(s) if s.etw_active => widgets::pill_hint(
                        ui,
                        &format!("ETW 运行中 · {} 事件", s.etw_events),
                        Tone::Ok,
                        ETW_EXPLAIN,
                    ),
                    Some(s) if s.etw_disk => widgets::pill_hint(
                        ui,
                        "ETW 已配置 · 等待最高权限任务",
                        Tone::Warn,
                        s.etw_error.as_deref().unwrap_or(ETW_EXPLAIN),
                    ),
                    _ => widgets::pill_hint(ui, "ETW 未启用", Tone::Neutral, ETW_EXPLAIN),
                }

                if self.settings.start_gui_at_login {
                    widgets::pill_hint(
                        ui,
                        &format!("托盘自启 · {TRAY_TASK_NAME}"),
                        Tone::Ok,
                        TRAY_EXPLAIN,
                    );
                } else {
                    widgets::pill_hint(ui, "托盘自启已关", Tone::Neutral, TRAY_EXPLAIN);
                }

                widgets::pill_hint(
                    ui,
                    &format!("后台任务 {MONITOR_TASK_NAME}"),
                    Tone::Neutral,
                    TASKS_EXPLAIN,
                );
            });
        });
    }

    fn settings_sampling_card(&mut self, ui: &mut Ui) -> bool {
        let mut dirty = false;
        widgets::card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            widgets::section(ui, "采样与冷却", "", "");
            let mut ms = self.settings.sample_interval_ms as f64;
            if widgets::slider_row(
                ui,
                "采样周期",
                &mut ms,
                200.0..=2000.0,
                " ms",
                0,
                SAMPLE_EXPLAIN,
            ) {
                self.settings.sample_interval_ms = ms.round() as u32;
                dirty = true;
            }
            let mut cd = self.settings.cooldown_sec as f64;
            if widgets::slider_row(
                ui,
                "告警冷却",
                &mut cd,
                10.0..=600.0,
                " s",
                0,
                COOLDOWN_EXPLAIN,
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
                "整盘阈值",
                "物理盘总量",
                "针对整块物理盘的读写总量。是否真的据此报警，由右侧「告警与通知」中的两个开关决定。",
            );

            let mut wb = self.settings.write_bytes_threshold as f64 / MB;
            if widgets::slider_row(ui, "写盘速率", &mut wb, 1.0..=200.0, " MB/s", 0, "") {
                self.settings.write_bytes_threshold = (wb * MB).round() as u64;
                dirty = true;
            }
            let mut wi = self.settings.write_iops_threshold;
            if widgets::slider_row(ui, "写 IOPS", &mut wi, 50.0..=5000.0, " /s", 0, "") {
                self.settings.write_iops_threshold = wi;
                dirty = true;
            }
            let mut ws = self.settings.write_sustain_sec as f64;
            if widgets::slider_row(ui, "写持续", &mut ws, 1.0..=30.0, " s", 0, SUSTAIN_EXPLAIN) {
                self.settings.write_sustain_sec = ws.round() as u32;
                dirty = true;
            }

            widgets::rule(ui);

            let mut rb = self.settings.read_bytes_threshold as f64 / MB;
            if widgets::slider_row(ui, "扫盘速率", &mut rb, 5.0..=500.0, " MB/s", 0, "") {
                self.settings.read_bytes_threshold = (rb * MB).round() as u64;
                dirty = true;
            }
            let mut rs = self.settings.read_sustain_sec as f64;
            if widgets::slider_row(ui, "读持续", &mut rs, 1.0..=30.0, " s", 0, SUSTAIN_EXPLAIN) {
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
            widgets::section(ui, "单应用阈值", "ETW 归因", APP_EXPLAIN);

            let mut awb = self.settings.app_write_bytes_threshold as f64 / MB;
            if widgets::slider_row(ui, "单应用写", &mut awb, 0.2..=50.0, " MB/s", 1, "") {
                self.settings.app_write_bytes_threshold = (awb * MB).round() as u64;
                dirty = true;
            }
            let mut arb = self.settings.app_read_bytes_threshold as f64 / MB;
            if widgets::slider_row(ui, "单应用读", &mut arb, 1.0..=500.0, " MB/s", 0, "") {
                self.settings.app_read_bytes_threshold = (arb * MB).round() as u64;
                dirty = true;
            }
            let mut ratio = self.settings.app_read_write_ratio;
            if widgets::slider_row(ui, "读写比", &mut ratio, 1.0..=20.0, "×", 1, RATIO_EXPLAIN)
            {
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
            widgets::section(ui, "告警与通知", "", "");
            dirty |= widgets::toggle(
                ui,
                &mut self.settings.full_disk_write_alert,
                "整盘写入报警",
                FULL_WRITE_EXPLAIN,
            );
            dirty |= widgets::toggle(
                ui,
                &mut self.settings.full_disk_read_alert,
                "整盘读取报警",
                FULL_READ_EXPLAIN,
            );
            dirty |= widgets::toggle(
                ui,
                &mut self.settings.silent_mode,
                "静默模式",
                "继续采集、排行与记录，但不发送任何系统通知。托盘菜单也可切换。",
            );
            dirty |= widgets::toggle(
                ui,
                &mut self.settings.persist_stats,
                "告警落盘",
                "把每条告警追加写入 stats.jsonl，便于事后分析。",
            );
            dirty |= widgets::toggle(
                ui,
                &mut self.settings.codex_notify,
                "Codex 新日志文件提示",
                "检测到新增或更名的 logs_*.sqlite 文件时提示一次；不判断写入速率，也不自动修改文件或杀进程。",
            );
        });
        dirty
    }

    fn settings_startup_card(&mut self, ui: &mut Ui) -> bool {
        let mut dirty = false;
        widgets::card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            widgets::section(ui, "启动与权限", "保存后自动同步", TASKS_EXPLAIN);
            dirty |= widgets::toggle(
                ui,
                &mut self.settings.start_gui_at_login,
                "登录后启动托盘 GUI",
                TRAY_EXPLAIN,
            );
            dirty |= widgets::toggle(ui, &mut self.settings.etw_disk, "ETW 磁盘追踪", ETW_EXPLAIN);
            if self.settings.etw_disk && !self.cfg.etw_disk {
                ui.add_space(8.0);
                widgets::note(ui, Tone::Warn, "保存时会请求一次 UAC 以注册最高权限任务");
            }
        });
        dirty
    }

    fn settings_paths_card(&self, ui: &mut Ui) {
        widgets::card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            widgets::section(ui, "路径与诊断", "只读 · 点击复制", "");
            widgets::path_row(ui, "配置", &Config::path().display().to_string());
            widgets::path_row(ui, "数据", &self.settings.data_dir.display().to_string());
            widgets::path_row(ui, "Codex", &self.settings.codex_home.display().to_string());
        });
    }
}
