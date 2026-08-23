//! About: identity, endpoints, and a compact runtime summary.

use eframe::egui::{RichText, Ui, Vec2};

use crate::app::App;
use crate::theme::{self as t, size};
use crate::ui::shell;
use crate::ui::widgets::{self, stat, Tone};
use disk_watch_core::{tr, Config, APP_FULL_NAME, APP_NAME, IPC_ADDR};

impl App {
    pub(crate) fn page_about(&mut self, ui: &mut Ui) {
        let (title, sub) = crate::app::Tab::About.heading();
        shell::page_header(ui, title, sub, |_| {});

        widgets::card()
            .inner_margin(eframe::egui::Margin::symmetric(20, 18))
            .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 13.0;
                    let (rect, _) =
                        ui.allocate_exact_size(Vec2::splat(44.0), eframe::egui::Sense::hover());
                    shell::stroke_rect(ui, rect, 12, t::ACCENT, t::ACCENT);
                    let c = rect.center();
                    ui.painter().circle_stroke(
                        c,
                        11.5,
                        eframe::egui::Stroke::new(3.8, eframe::egui::Color32::WHITE),
                    );
                    ui.painter()
                        .circle_filled(c, 3.3, eframe::egui::Color32::WHITE);
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 3.0;
                        ui.label(RichText::new(APP_NAME).size(22.0).strong().color(t::INK));
                        ui.label(
                            RichText::new(APP_FULL_NAME)
                                .size(size::SMALL)
                                .color(t::INK_3),
                        );
                    });
                    ui.with_layout(
                        eframe::egui::Layout::right_to_left(eframe::egui::Align::Center),
                        |ui| {
                            widgets::pill(
                                ui,
                                &format!("v{}", env!("CARGO_PKG_VERSION")),
                                Tone::Neutral,
                            );
                        },
                    );
                });

                widgets::rule(ui);

                widgets::stat_grid(
                    ui,
                    3,
                    &[
                        stat(tr!("IPC 地址", "IPC address"), IPC_ADDR),
                        stat(
                            tr!("采样周期", "Sample period"),
                            format!("{} ms", self.cfg.sample_period_ms()),
                        ),
                        stat(
                            tr!("静默模式", "Silent mode"),
                            if self.cfg.silent_mode {
                                tr!("开", "on")
                            } else {
                                tr!("关", "off")
                            },
                        ),
                    ],
                );

                if let Some(s) = &self.status {
                    let (etw_txt, etw_tone) = if s.etw_active {
                        (
                            tr!(
                                format!("运行中 · {} 事件", s.etw_events),
                                format!("running · {} events", s.etw_events)
                            ),
                            t::OK,
                        )
                    } else if s.etw_disk {
                        (
                            s.etw_error.clone().unwrap_or_else(|| {
                                tr!("已配置但未运行", "configured but not running").into()
                            }),
                            t::WARN,
                        )
                    } else {
                        (tr!("未启用", "off").into(), t::INK_3)
                    };
                    widgets::stat_grid(
                        ui,
                        3,
                        &[
                            stat(tr!("ETW 磁盘", "ETW disk"), etw_txt).tone(etw_tone),
                            stat(
                                tr!("运行时长", "Uptime"),
                                tr!(
                                    format!("{} 分钟", s.uptime_sec / 60),
                                    format!("{} min", s.uptime_sec / 60)
                                ),
                            ),
                            stat(
                                tr!("白名单", "Whitelist"),
                                tr!(
                                    format!("{} 项", s.whitelist.len()),
                                    format!("{} entries", s.whitelist.len())
                                ),
                            ),
                        ],
                    );
                }

                widgets::rule(ui);

                widgets::path_row(
                    ui,
                    tr!("配置", "Config"),
                    &Config::path().display().to_string(),
                );
                widgets::path_row(
                    ui,
                    tr!("数据", "Data"),
                    &self.cfg.data_dir.display().to_string(),
                );
                widgets::path_row(ui, "Codex", &self.cfg.codex_home.display().to_string());
            });
    }
}
