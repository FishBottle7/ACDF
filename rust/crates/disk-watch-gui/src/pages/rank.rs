//! Disk rank for rolling recent windows or lifetime totals.

use eframe::egui::{Color32, Ui};

use crate::app::{rank_window_seconds, App, RANK_N};
use crate::fmt::fmt_mb;
use crate::ipc::rpc;
use crate::theme as t;
use crate::ui::charts;
use crate::ui::shell;
use crate::ui::widgets::{self, Btn, Tone};
use disk_watch_core::{tr, RankSnapshot, Request};

fn exact_explain() -> &'static str {
    tr!(
        "ETW 生效：每个进程的累计字节来自内核 DiskIO 事件，归因是精确的。剩余未能归因的部分单独统计在「未归因」中。",
        "ETW is live: each process total comes from kernel DiskIO events, so attribution is exact. Whatever cannot be attributed is reported separately as Unattributed."
    )
}

fn estimate_explain() -> &'static str {
    tr!(
        "ETW 未生效：进程累计量由 PDH 逻辑计数器按比例保守估算，可能低估或高估单个进程；差额全部计入「未归因」。开启设置页的「ETW 磁盘」可获得精确归因。",
        "ETW is not live: process totals are a conservative proportional estimate from PDH logical counters and may under- or overstate a single process; the difference all goes to Unattributed. Turn on ETW disk tracing in Settings for exact attribution."
    )
}

fn unattributed_explain() -> &'static str {
    tr!(
        "物理盘总量减去所有已归因进程之和。系统缓存回写、内核线程和短命进程通常落在这里。",
        "The physical-disk total minus every attributed process. Cache write-back, kernel threads and short-lived processes usually land here."
    )
}

fn window_labels() -> [&'static str; 6] {
    [
        tr!("1 小时", "1 hour"),
        tr!("6 小时", "6 hours"),
        tr!("24 小时", "24 hours"),
        tr!("3 天", "3 days"),
        tr!("7 天", "7 days"),
        tr!("全部", "All time"),
    ]
}

impl App {
    pub(crate) fn page_rank(&mut self, ui: &mut Ui) {
        let etw = self
            .status
            .as_ref()
            .map(|status| status.etw_active)
            .unwrap_or(false);
        let explain = if etw {
            exact_explain()
        } else {
            estimate_explain()
        };
        let labels = window_labels();

        let (title, sub) = crate::app::Tab::Rank.heading();
        let mut reset = false;
        let mut refresh = false;
        let mut window = self.rank_window;
        shell::page_header(ui, title, sub, |ui| {
            if widgets::button(ui, tr!("清零累计", "Reset totals"), Btn::Danger).clicked() {
                reset = true;
            }
            if widgets::button(ui, tr!("刷新", "Refresh"), Btn::Secondary).clicked() {
                refresh = true;
            }
            if etw {
                widgets::pill_hint(
                    ui,
                    tr!("ETW 精确归因", "ETW exact attribution"),
                    Tone::Ok,
                    explain,
                );
            } else {
                widgets::pill_hint(
                    ui,
                    tr!("保守估算", "Conservative estimate"),
                    Tone::Warn,
                    explain,
                );
            }
        });
        ui.horizontal(|ui| {
            ui.label(
                eframe::egui::RichText::new(tr!("时间范围", "Range"))
                    .size(crate::theme::size::MICRO)
                    .color(t::INK_3),
            );
            if widgets::segmented(ui, "rank_window", &mut window, &labels) {
                self.rank_window = window;
                self.rank_loading = true;
                self.force_rank_refresh();
            }
        });
        ui.add_space(12.0);
        if reset {
            match rpc(Request::RankReset) {
                Ok(r) if r.ok => {
                    self.rank = RankSnapshot::default();
                    self.rank_loading = true;
                    self.say_ok(tr!(
                        "排行累计已清零并写盘",
                        "Ranking totals cleared and persisted"
                    ));
                    self.force_rank_refresh();
                }
                Ok(r) => self.say_err(
                    r.error
                        .unwrap_or_else(|| tr!("清零失败", "Reset failed").into()),
                ),
                Err(e) => self.say_err(e),
            }
        }
        if refresh {
            self.force_rank_refresh();
        }

        let lifetime = self.rank_window + 1 >= labels.len();
        let range = labels
            .get(self.rank_window)
            .copied()
            .unwrap_or(tr!("全部", "All time"));
        let rank_ready =
            !self.rank_loading && self.rank.window_sec == rank_window_seconds(self.rank_window);
        let display_rank = if rank_ready {
            self.rank.clone()
        } else {
            RankSnapshot::default()
        };
        let opacity = if rank_ready {
            let raw = (self.rank_transition_since.elapsed().as_secs_f32()
                / crate::theme::motion::BASE)
                .clamp(0.0, 1.0);
            if raw < 1.0 {
                ui.ctx().request_repaint();
            }
            0.2 + 0.8 * raw * raw * (3.0 - 2.0 * raw)
        } else {
            0.55
        };
        ui.multiply_opacity(opacity);
        let (write_title, read_title) = if lifetime {
            (
                tr!("累计总写盘", "Total written").to_string(),
                tr!("累计总读盘", "Total read").to_string(),
            )
        } else {
            (
                tr!(
                    format!("近 {range}总写盘"),
                    format!("Written · last {range}")
                ),
                tr!(format!("近 {range}总读盘"), format!("Read · last {range}")),
            )
        };
        let loading_value = tr!("载入中", "Loading").to_string();
        let loading_note = tr!("正在获取所选时间范围", "Fetching the selected range").to_string();

        ui.columns(2, |c| {
            c[0].push_id("rk0", |ui| {
                charts::kpi_text_card(
                    ui,
                    &write_title,
                    &if rank_ready {
                        fmt_mb(display_rank.disk_w_mb)
                    } else {
                        loading_value.clone()
                    },
                    &if rank_ready {
                        tr!(
                            format!("未归因 {}", fmt_mb(display_rank.unattributed_w_mb)),
                            format!("unattributed {}", fmt_mb(display_rank.unattributed_w_mb))
                        )
                    } else {
                        loading_note.clone()
                    },
                    t::WRITE,
                    unattributed_explain(),
                );
            });
            c[1].push_id("rk1", |ui| {
                charts::kpi_text_card(
                    ui,
                    &read_title,
                    &if rank_ready {
                        fmt_mb(display_rank.disk_r_mb)
                    } else {
                        loading_value.clone()
                    },
                    &if rank_ready {
                        tr!(
                            format!("未归因 {}", fmt_mb(display_rank.unattributed_r_mb)),
                            format!("unattributed {}", fmt_mb(display_rank.unattributed_r_mb))
                        )
                    } else {
                        loading_note.clone()
                    },
                    t::READ,
                    unattributed_explain(),
                );
            });
        });
        ui.add_space(12.0);

        let writers: Vec<(String, f64)> = display_rank
            .procs_w
            .iter()
            .take(RANK_N)
            .map(|e| (e.name.clone(), e.mb))
            .collect();
        let readers: Vec<(String, f64)> = display_rank
            .procs_r
            .iter()
            .take(RANK_N)
            .map(|e| (e.name.clone(), e.mb))
            .collect();
        let max_w = writers.first().map(|(_, v)| *v).unwrap_or(1.0).max(0.01);
        let max_r = readers.first().map(|(_, v)| *v).unwrap_or(1.0).max(0.01);

        ui.columns(2, |c| {
            c[0].push_id("rank_w", |ui| {
                rank_column(
                    ui,
                    tr!("写盘排行", "Top writers"),
                    &writers,
                    max_w,
                    t::WRITE,
                    !rank_ready,
                );
            });
            c[1].push_id("rank_r", |ui| {
                rank_column(
                    ui,
                    tr!("读盘排行", "Top readers"),
                    &readers,
                    max_r,
                    t::READ,
                    !rank_ready,
                );
            });
        });
    }
}

fn rank_column(
    ui: &mut Ui,
    title: &str,
    rows: &[(String, f64)],
    max_v: f64,
    color: Color32,
    loading: bool,
) {
    widgets::card().show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        widgets::section_with(ui, title, "", "", |ui| {
            if !rows.is_empty() {
                widgets::pill(ui, &format!("Top {}", rows.len()), Tone::Neutral);
            }
        });
        if rows.is_empty() {
            if loading {
                widgets::empty_state(
                    ui,
                    tr!("载入中", "Loading"),
                    tr!(
                        "正在获取所选时间范围的数据",
                        "Fetching data for the selected range"
                    ),
                    160.0,
                );
            } else {
                widgets::empty_state(
                    ui,
                    tr!("暂无数据", "No data yet"),
                    tr!(
                        "等待 daemon 累积所选时间范围的数据",
                        "Waiting for the daemon to accumulate the selected range"
                    ),
                    160.0,
                );
            }
            return;
        }
        for (i, (name, mb)) in rows.iter().enumerate() {
            widgets::bar_row(ui, i + 1, name, &fmt_mb(*mb), (*mb / max_v) as f32, color);
        }
    });
}
