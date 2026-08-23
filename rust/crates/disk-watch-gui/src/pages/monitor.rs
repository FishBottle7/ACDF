//! Real-time monitor: KPI strip, throughput chart, per-process attribution, and
//! the recent-alert feed.

use disk_watch_core::StatusSnapshot;
use eframe::egui::{self, Align2, CornerRadius, FontId, RichText, Sense, Ui, Vec2};

use crate::app::{two_columns, App, WINDOW_SEC};
use crate::fmt::fmt_ago;
use crate::ipc::rpc;
use crate::theme::{self as t, motion, size};
use crate::ui::charts;
use crate::ui::shell;
use crate::ui::widgets::{self, Btn, Tone};
use disk_watch_core::{tr, Request};

/// Why per-process numbers can differ from the physical totals. Shown once, on
/// hover, instead of being repeated as a subtitle under every chart.
fn etw_explain() -> &'static str {
    tr!(
        "ETW 已生效：进程数值来自内核 DiskIO 事件，是该进程实际落到物理盘的字节，可直接与整盘吞吐比较。",
        "ETW is live: per-process figures come from kernel DiskIO events and are the bytes that process actually put on the physical disk, so they compare directly with the whole-disk throughput."
    )
}

fn pdh_explain() -> &'static str {
    tr!(
        "ETW 未生效：进程数值来自 PDH 的逻辑读写计数器，包含被系统缓存吸收的 I/O，因此可能高于物理盘吞吐，只能作为候选排查线索。开启设置页的「ETW 磁盘」可获得精确归因。",
        "ETW is not live: per-process figures come from PDH logical counters, which include I/O absorbed by the system cache. They can exceed the physical throughput and are only a lead worth checking. Turn on ETW disk tracing in Settings for exact attribution."
    )
}

fn window_explain() -> &'static str {
    tr!(
        "图表只保留最近 180 秒。启动后窗口从第一个样本开始生长，满窗后向左滚动，因此时间轴不会被压缩。",
        "The chart keeps the last 180 seconds. The window grows from the first sample and then scrolls left once full, so the time axis is never squeezed."
    )
}

/// Both bottom panels share one body height so the two columns stay level and
/// the page never reflows as processes come and go — the list scrolls instead.
const PANEL_BODY_H: f32 = 214.0;

impl App {
    pub(crate) fn page_monitor(&mut self, ui: &mut Ui) {
        let (title, sub) = crate::app::Tab::Monitor.heading();
        let mut start = false;
        let mut ping = false;
        shell::page_header(ui, title, sub, |ui| {
            if widgets::button(ui, tr!("检测连接", "Test connection"), Btn::Secondary).clicked()
            {
                ping = true;
            }
            if self.status.is_none()
                && widgets::button(ui, tr!("启动服务", "Start service"), Btn::Primary).clicked()
            {
                start = true;
            }
        });
        if start {
            self.start_daemon();
        }
        if ping {
            match rpc(Request::Ping) {
                Ok(r) if r.ok => self.say_ok(tr!("IPC 连接正常", "IPC connection is healthy")),
                Ok(r) => self.say_err(
                    r.error
                        .unwrap_or_else(|| tr!("连接失败", "Connection failed").into()),
                ),
                Err(e) => self.say_err(e),
            }
        }

        if self.status.is_none() {
            widgets::card().show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                widgets::empty_state(
                    ui,
                    tr!("监控服务未连接", "Monitor service not connected"),
                    tr!(
                        "点击右上角「启动服务」开始采集",
                        "Use Start service, top right, to begin measuring"
                    ),
                    200.0,
                );
            });
            if let Some(e) = self.err.clone() {
                ui.add_space(12.0);
                widgets::note(ui, Tone::Danger, &e);
            }
            return;
        }

        let s = self.status.clone().unwrap();
        self.kpi_strip(ui, &s);

        ui.add_space(12.0);
        let chart_h = (ui.available_height() * 0.26).clamp(150.0, 230.0);

        widgets::card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            widgets::section_with(
                ui,
                tr!("物理盘吞吐", "Physical disk throughput"),
                "MB/s",
                window_explain(),
                |ui| {
                    widgets::pill(ui, tr!("180s 窗口", "180s window"), Tone::Neutral);
                },
            );
            let w_line: Vec<[f64; 2]> = self.hist.iter().map(|p| [p.t_unix, p.write_mb]).collect();
            let r_line: Vec<[f64; 2]> = self.hist.iter().map(|p| [p.t_unix, p.read_mb]).collect();
            charts::plot_time(
                ui,
                "disk",
                chart_h,
                vec![
                    (t::WRITE, tr!("写盘", "write").into(), w_line),
                    (t::READ, tr!("读盘", "read").into(), r_line),
                ],
                WINDOW_SEC,
                true,
            );
        });

        ui.add_space(12.0);
        self.proc_chart_card(ui, &s, chart_h);

        ui.add_space(12.0);
        two_columns(ui, 14.0, |left, right| {
            self.panel_procs(left, &s);
            self.panel_alerts(right);
        });
    }

    fn kpi_strip(&mut self, ui: &mut Ui, s: &StatusSnapshot) {
        let w_trend: Vec<f64> = self.hist.iter().map(|p| p.write_mb).collect();
        let r_trend: Vec<f64> = self.hist.iter().map(|p| p.read_mb).collect();
        let i_trend: Vec<f64> = self.hist.iter().map(|p| p.iops).collect();
        let alerts = format!("{} / {}", s.alert_write_today, s.alert_read_today);

        ui.columns(4, |c| {
            c[0].push_id("k0", |ui| {
                charts::kpi_card(
                    ui,
                    tr!("写盘", "Write"),
                    s.write_bps / (1024.0 * 1024.0),
                    "MB/s",
                    t::WRITE,
                    &w_trend,
                    "",
                );
            });
            c[1].push_id("k1", |ui| {
                charts::kpi_card(
                    ui,
                    tr!("读盘", "Read"),
                    s.read_bps / (1024.0 * 1024.0),
                    "MB/s",
                    t::READ,
                    &r_trend,
                    "",
                );
            });
            c[2].push_id("k2", |ui| {
                charts::kpi_card(
                    ui,
                    tr!("写 IOPS", "Write IOPS"),
                    s.write_iops,
                    tr!("次/秒", "ops/s"),
                    t::WARN,
                    &i_trend,
                    tr!(
                        "物理盘每秒写入操作数。小文件密集写入时 IOPS 会远高于吞吐所暗示的水平。",
                        "Write operations per second on the physical disk. Dense small-file writes push IOPS far above what the throughput suggests."
                    ),
                );
            });
            c[3].push_id("k3", |ui| {
                charts::kpi_text_card(
                    ui,
                    tr!("今日告警", "Alerts today"),
                    &alerts,
                    tr!("写 / 读", "write / read"),
                    t::series_color(4),
                    tr!(
                        "今天已触发的写盘告警数与读盘告警数。白名单进程和静默模式下的抑制不计入。",
                        "Write and read alerts raised today. Whitelisted processes and anything suppressed by silent mode are not counted."
                    ),
                );
            });
        });
    }

    /// One chart with a segmented switch instead of two stacked charts — the
    /// page used to need three screens of scrolling to show the same data.
    fn proc_chart_card(&mut self, ui: &mut Ui, s: &StatusSnapshot, height: f32) {
        let etw = s.etw_active;
        let explain = if etw { etw_explain() } else { pdh_explain() };
        let mut mode = self.proc_chart;

        widgets::card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            widgets::section_with(
                ui,
                tr!("进程归因", "Per-process attribution"),
                "MB/s",
                explain,
                |ui| {
                    widgets::segmented(
                        ui,
                        "proc_mode",
                        &mut mode,
                        &[tr!("写入", "Write"), tr!("读取", "Read")],
                    );
                    ui.add_space(8.0);
                    if etw {
                        widgets::pill(ui, tr!("ETW 精确", "ETW exact"), Tone::Ok);
                    } else {
                        widgets::pill(ui, tr!("PDH 估算", "PDH estimate"), Tone::Warn);
                    }
                },
            );

            let names = if mode == 0 {
                self.series_w.clone()
            } else if self.series_r.is_empty() {
                self.series_w.clone()
            } else {
                self.series_r.clone()
            };
            let lines: Vec<charts::Series> = names
                .iter()
                .enumerate()
                .map(|(i, name)| {
                    let pts: Vec<[f64; 2]> = self
                        .hist
                        .iter()
                        .map(|p| {
                            let map = if mode == 0 { &p.tops_w } else { &p.tops_r };
                            [p.t_unix, *map.get(name).unwrap_or(&0.0)]
                        })
                        .collect();
                    (
                        t::series_color(if mode == 0 { i } else { i + 2 }),
                        name.clone(),
                        pts,
                    )
                })
                .collect();

            if lines.is_empty() || lines.iter().all(|(_, _, p)| p.len() < 2) {
                widgets::empty_state(
                    ui,
                    tr!("采集中", "Measuring"),
                    tr!("等待前两个样本", "Waiting for the first two samples"),
                    height,
                );
            } else {
                charts::plot_time(
                    ui,
                    if mode == 0 { "pw" } else { "pr" },
                    height,
                    lines,
                    WINDOW_SEC,
                    false,
                );
            }
        });
        self.proc_chart = mode;
    }

    fn panel_procs(&self, ui: &mut Ui, s: &StatusSnapshot) {
        widgets::card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            let explain = if s.etw_active {
                etw_explain()
            } else {
                pdh_explain()
            };
            widgets::section_with(
                ui,
                tr!("当前进程", "Live processes"),
                "",
                explain,
                |ui| {
                    if s.etw_active {
                        widgets::pill(ui, "ETW", Tone::Ok);
                    } else {
                        widgets::pill(ui, "PDH", Tone::Warn);
                    }
                },
            );

            if s.top_writers.is_empty() {
                widgets::empty_state(
                    ui,
                    tr!("暂无活动进程", "No active process"),
                    "",
                    PANEL_BODY_H,
                );
                return;
            }

            // Painted rows rather than egui::Grid: exact column alignment plus a
            // hover highlight the Grid cannot give us.
            let full = ui.available_width();
            let pid_w = 62.0;
            let num_w = 74.0;
            let name_w = (full - pid_w - num_w * 2.0).max(60.0);

            let (hdr, _) = ui.allocate_exact_size(Vec2::new(full, 18.0), Sense::hover());
            let mut x = hdr.left();
            for (label, w, right) in [
                (tr!("进程", "Process"), name_w, false),
                ("PID", pid_w, false),
                (tr!("写 MB/s", "Write MB/s"), num_w, true),
                (tr!("读 MB/s", "Read MB/s"), num_w, true),
            ] {
                ui.painter().text(
                    egui::pos2(if right { x + w } else { x }, hdr.center().y),
                    if right {
                        Align2::RIGHT_CENTER
                    } else {
                        Align2::LEFT_CENTER
                    },
                    label,
                    FontId::proportional(size::MICRO),
                    t::INK_4,
                );
                x += w;
            }
            ui.add_space(2.0);

            egui::ScrollArea::vertical()
                .id_salt("proc_rows")
                .max_height(PANEL_BODY_H - 20.0)
                .min_scrolled_height(PANEL_BODY_H - 20.0)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for (i, p) in s.top_writers.iter().enumerate() {
                        let (rect, resp) =
                            ui.allocate_exact_size(Vec2::new(full, 27.0), Sense::hover());
                        let hov =
                            ui.ctx()
                                .animate_bool_with_time(resp.id, resp.hovered(), motion::FAST);
                        if i % 2 == 1 {
                            ui.painter()
                                .rect_filled(rect, CornerRadius::same(5), t::SUNKEN);
                        }
                        if hov > 0.01 {
                            ui.painter().rect_filled(
                                rect,
                                CornerRadius::same(5),
                                t::HOVER_WASH.gamma_multiply(hov),
                            );
                        }
                        let mut x = rect.left() + 4.0;
                        let mut job = egui::text::LayoutJob::single_section(
                            p.name.clone(),
                            egui::text::TextFormat {
                                font_id: FontId::proportional(size::BODY),
                                color: egui::Color32::PLACEHOLDER,
                                ..Default::default()
                            },
                        );
                        job.wrap = egui::text::TextWrapping::truncate_at_width(name_w - 8.0);
                        let g = ui.painter().layout_job(job);
                        ui.painter().galley(
                            egui::pos2(x, rect.center().y - g.size().y * 0.5),
                            g,
                            t::INK,
                        );
                        x += name_w;
                        ui.painter().text(
                            egui::pos2(x, rect.center().y),
                            Align2::LEFT_CENTER,
                            if p.pid > 0 {
                                p.pid.to_string()
                            } else {
                                "—".into()
                            },
                            FontId::monospace(size::MICRO),
                            t::INK_3,
                        );
                        x += pid_w;
                        for (v, color) in [(p.write_mb_s, t::WRITE), (p.read_mb_s, t::READ)] {
                            ui.painter().text(
                                egui::pos2(x + num_w - 4.0, rect.center().y),
                                Align2::RIGHT_CENTER,
                                format!("{v:.2}"),
                                FontId::monospace(size::SMALL),
                                if v > 0.005 { color } else { t::INK_4 },
                            );
                            x += num_w;
                        }
                    }
                });
        });
    }

    fn panel_alerts(&self, ui: &mut Ui) {
        widgets::card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            widgets::section_with(ui, tr!("最近告警", "Recent alerts"), "", "", |ui| {
                if !self.alerts.is_empty() {
                    let n = self.alerts.len();
                    widgets::pill(ui, &tr!(format!("{n} 条"), format!("{n}")), Tone::Neutral);
                }
            });
            if self.alerts.is_empty() {
                widgets::empty_state(
                    ui,
                    tr!("暂无告警", "No alerts"),
                    tr!(
                        "阈值未被持续突破",
                        "No threshold has been exceeded long enough"
                    ),
                    PANEL_BODY_H,
                );
                return;
            }
            egui::ScrollArea::vertical()
                .id_salt("alert_rows")
                .max_height(PANEL_BODY_H)
                .min_scrolled_height(PANEL_BODY_H)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    for (i, a) in self.alerts.iter().enumerate() {
                        let c = if a.is_write { t::WRITE } else { t::READ };
                        if i > 0 {
                            ui.add_space(9.0);
                        }
                        ui.horizontal_top(|ui| {
                            ui.spacing_mut().item_spacing.x = 9.0;
                            let (bar, _) =
                                ui.allocate_exact_size(Vec2::new(3.0, 32.0), Sense::hover());
                            ui.painter().rect_filled(
                                bar,
                                CornerRadius::same(2),
                                c.gamma_multiply(0.75),
                            );
                            ui.vertical(|ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                ui.horizontal(|ui| {
                                    ui.spacing_mut().item_spacing.x = 7.0;
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(&a.head).size(size::SMALL).color(t::INK),
                                        )
                                        .truncate(),
                                    );
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            ui.label(
                                                RichText::new(fmt_ago(a.at.elapsed().as_secs()))
                                                    .size(size::MICRO)
                                                    .color(t::INK_4),
                                            );
                                        },
                                    );
                                });
                                // The raw daemon line stays available on hover;
                                // inline it is unreadable token soup.
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(a.detail.replace('\n', " · "))
                                            .size(size::MICRO)
                                            .color(t::INK_3),
                                    )
                                    .truncate(),
                                )
                                .on_hover_ui(|ui| {
                                    ui.set_max_width(360.0);
                                    ui.label(
                                        RichText::new(a.title)
                                            .size(size::SMALL)
                                            .strong()
                                            .color(t::INK),
                                    );
                                    ui.add_space(4.0);
                                    ui.label(
                                        RichText::new(&a.raw)
                                            .size(size::MICRO)
                                            .color(t::INK_3)
                                            .monospace(),
                                    );
                                });
                            });
                        });
                    }
                });
        });
    }
}
