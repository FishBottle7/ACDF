//! Disk rank for rolling recent windows or lifetime totals.

use eframe::egui::{Color32, Ui};

use crate::app::{rank_window_seconds, App, RANK_N};
use crate::fmt::fmt_mb;
use crate::ipc::rpc;
use crate::theme as t;
use crate::ui::charts;
use crate::ui::shell;
use crate::ui::widgets::{self, Btn, Tone};
use disk_watch_core::{RankSnapshot, Request};

const EXACT_EXPLAIN: &str = "ETW 生效：每个进程的累计字节来自内核 DiskIO 事件，归因是精确的。剩余未能归因的部分单独统计在「未归因」中。";
const ESTIMATE_EXPLAIN: &str = "ETW 未生效：进程累计量由 PDH 逻辑计数器按比例保守估算，可能低估或高估单个进程；差额全部计入「未归因」。开启设置页的「ETW 磁盘」可获得精确归因。";
const UNATTRIB_EXPLAIN: &str =
    "物理盘总量减去所有已归因进程之和。系统缓存回写、内核线程和短命进程通常落在这里。";
const WINDOW_LABELS: &[&str] = &["1 小时", "6 小时", "24 小时", "3 天", "7 天", "全部"];

impl App {
    pub(crate) fn page_rank(&mut self, ui: &mut Ui) {
        let etw = self
            .status
            .as_ref()
            .map(|status| status.etw_active)
            .unwrap_or(false);
        let explain = if etw { EXACT_EXPLAIN } else { ESTIMATE_EXPLAIN };

        let (title, sub) = crate::app::Tab::Rank.heading();
        let mut reset = false;
        let mut refresh = false;
        let mut window = self.rank_window;
        shell::page_header(ui, title, sub, |ui| {
            if widgets::button(ui, "清零累计", Btn::Danger).clicked() {
                reset = true;
            }
            if widgets::button(ui, "刷新", Btn::Secondary).clicked() {
                refresh = true;
            }
            if etw {
                widgets::pill_hint(ui, "ETW 精确归因", Tone::Ok, explain);
            } else {
                widgets::pill_hint(ui, "保守估算", Tone::Warn, explain);
            }
        });
        ui.horizontal(|ui| {
            ui.label(
                eframe::egui::RichText::new("时间范围")
                    .size(crate::theme::size::MICRO)
                    .color(t::INK_3),
            );
            if widgets::segmented(ui, "rank_window", &mut window, WINDOW_LABELS) {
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
                    self.say_ok("排行累计已清零并写盘");
                    self.force_rank_refresh();
                }
                Ok(r) => self.say_err(r.error.unwrap_or_else(|| "清零失败".into())),
                Err(e) => self.say_err(e),
            }
        }
        if refresh {
            self.force_rank_refresh();
        }

        let range = WINDOW_LABELS
            .get(self.rank_window)
            .copied()
            .unwrap_or("全部");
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
        let write_title = if range == "全部" {
            "累计总写盘".to_string()
        } else {
            format!("近 {range}总写盘")
        };
        let read_title = if range == "全部" {
            "累计总读盘".to_string()
        } else {
            format!("近 {range}总读盘")
        };

        ui.columns(2, |c| {
            c[0].push_id("rk0", |ui| {
                charts::kpi_text_card(
                    ui,
                    &write_title,
                    &if rank_ready {
                        fmt_mb(display_rank.disk_w_mb)
                    } else {
                        "载入中".to_string()
                    },
                    &if rank_ready {
                        format!("未归因 {}", fmt_mb(display_rank.unattributed_w_mb))
                    } else {
                        "正在获取所选时间范围".to_string()
                    },
                    t::WRITE,
                    UNATTRIB_EXPLAIN,
                );
            });
            c[1].push_id("rk1", |ui| {
                charts::kpi_text_card(
                    ui,
                    &read_title,
                    &if rank_ready {
                        fmt_mb(display_rank.disk_r_mb)
                    } else {
                        "载入中".to_string()
                    },
                    &if rank_ready {
                        format!("未归因 {}", fmt_mb(display_rank.unattributed_r_mb))
                    } else {
                        "正在获取所选时间范围".to_string()
                    },
                    t::READ,
                    UNATTRIB_EXPLAIN,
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
                rank_column(ui, "写盘排行", &writers, max_w, t::WRITE, !rank_ready);
            });
            c[1].push_id("rank_r", |ui| {
                rank_column(ui, "读盘排行", &readers, max_r, t::READ, !rank_ready);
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
                widgets::empty_state(ui, "载入中", "正在获取所选时间范围的数据", 160.0);
            } else {
                widgets::empty_state(ui, "暂无数据", "等待 daemon 累积所选时间范围的数据", 160.0);
            }
            return;
        }
        for (i, (name, mb)) in rows.iter().enumerate() {
            widgets::bar_row(ui, i + 1, name, &fmt_mb(*mb), (*mb / max_v) as f32, color);
        }
    });
}
