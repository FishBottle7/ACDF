//! Time-series presentation: the sliding-window line chart and the KPI
//! sparkline. Both are deliberately non-interactive apart from hover readout —
//! this is an instrument panel, not an exploration tool.

use eframe::egui::{self, Align2, Color32, CornerRadius, FontId, Rect, Sense, Stroke, Ui, Vec2};
use egui_plot::{Line, Plot, PlotBounds, PlotPoint, PlotPoints};

use crate::theme::{self as t, motion, size};
use crate::ui::widgets;

/// One named series: colour, label, and `[unix_seconds, value]` points.
pub type Series = (Color32, String, Vec<[f64; 2]>);

pub fn fmt_clock(unix: f64) -> String {
    let secs = unix.floor() as i64;
    chrono::DateTime::from_timestamp(secs, 0)
        .map(|dt| {
            dt.with_timezone(&chrono::Local)
                .format("%H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|| format!("{secs}"))
}

/// Legend above the plot so it can never occlude a curve. Hovering a key lifts
/// its label, which is enough feedback without adding series isolation.
fn legend(ui: &mut Ui, lines: &[Series]) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(14.0, 4.0);
        for (color, name, _) in lines {
            let w = ui
                .painter()
                .layout_no_wrap(
                    name.clone(),
                    FontId::proportional(size::MICRO),
                    Color32::PLACEHOLDER,
                )
                .size()
                .x;
            let (rect, resp) = ui.allocate_exact_size(Vec2::new(w + 16.0, 14.0), Sense::hover());
            let a = ui
                .ctx()
                .animate_bool_with_time(resp.id, resp.hovered(), motion::FAST);
            let p = ui.painter();
            p.rect_filled(
                Rect::from_center_size(
                    egui::pos2(rect.left() + 5.0, rect.center().y),
                    Vec2::new(10.0, 3.0),
                ),
                CornerRadius::same(2),
                *color,
            );
            p.text(
                egui::pos2(rect.left() + 16.0, rect.center().y),
                Align2::LEFT_CENTER,
                name,
                FontId::proportional(size::MICRO),
                t::mix(t::INK_3, t::INK, a),
            );
        }
    });
}

/// Nearest sample on a series by X (unix seconds) → (t, y).
fn nearest_sample(pts: &[[f64; 2]], x: f64) -> Option<(f64, f64)> {
    if pts.is_empty() {
        return None;
    }
    let mut best = &pts[0];
    let mut best_d = (pts[0][0] - x).abs();
    for p in pts.iter().skip(1) {
        let d = (p[0] - x).abs();
        if d < best_d {
            best_d = d;
            best = p;
        }
    }
    if best_d <= 2.5 {
        Some((best[0], best[1].max(0.0)))
    } else {
        None
    }
}

/// Sliding window: grows from the first sample, then scrolls left after
/// `window_sec`. X never starts before real data, so there is no dead margin
/// while the buffer fills.
pub fn plot_time(
    ui: &mut Ui,
    id: &str,
    height: f32,
    lines: Vec<Series>,
    window_sec: f64,
    area_fill: bool,
) {
    legend(ui, &lines);
    ui.add_space(6.0);

    let mut data_min = f64::INFINITY;
    let mut data_max = f64::NEG_INFINITY;
    for (_, _, pts) in &lines {
        for p in pts {
            data_min = data_min.min(p[0]);
            data_max = data_max.max(p[0]);
        }
    }
    let (t_min, t_max) = if data_min.is_finite() && data_max.is_finite() {
        let t_max = data_max;
        (data_min.max(t_max - window_sec), t_max)
    } else {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        (now, now + 1.0)
    };
    // Minimum span so a single point still yields a valid axis.
    let span = (t_max - t_min).max(1.0);
    let x0 = t_min - 0.15;
    let x1 = t_min + span + 0.15;

    let mut y_hi = 1.0_f64;
    for (_, _, pts) in &lines {
        for p in pts {
            if p[0] >= t_min - 0.5 && p[0] <= t_max + 0.5 {
                y_hi = y_hi.max(p[1].max(0.0));
            }
        }
    }
    y_hi = (y_hi * 1.15).max(0.5);

    let y_fmt = |ym: egui_plot::GridMark, _r: &std::ops::RangeInclusive<f64>| {
        let v = ym.value;
        if v >= 100.0 {
            format!("{v:.0}")
        } else if v >= 10.0 {
            format!("{v:.1}")
        } else {
            format!("{v:.2}")
        }
    };
    let x_fmt = |xm: egui_plot::GridMark, _r: &std::ops::RangeInclusive<f64>| fmt_clock(xm.value);

    // Keep full series for hover lookup; only the visible slice is drawn.
    let lines_for_hover = lines.clone();
    let single = lines.len() <= 2;

    // egui_plot centres each x tick label on its tick, so the right-most label
    // hangs half its width past the plot edge and escapes the card. Inset the
    // plot instead of letting the label bleed.
    let avail = ui.available_width();
    let plot_resp = ui
        .scope(|ui| {
            ui.set_max_width((avail - 26.0).max(140.0));
            Plot::new(id)
                .height(height)
                .allow_zoom(false)
                .allow_drag(false)
                .allow_scroll(false)
                .allow_boxed_zoom(false)
                .allow_double_click_reset(false)
                .include_y(0.0)
                .auto_bounds([false, true])
                .show_x(false)
                .show_y(false)
                .show_axes([true, true])
                .show_grid(true)
                .show_background(false)
                .y_axis_min_width(38.0)
                .x_axis_formatter(x_fmt)
                .y_axis_formatter(y_fmt)
                .set_margin_fraction(Vec2::new(0.01, 0.08))
                .show(ui, |plot_ui| {
                    plot_ui.set_plot_bounds(PlotBounds::from_min_max([x0, 0.0], [x1, y_hi]));
                    plot_ui.set_auto_bounds([false, false]);
                    for (color, name, pts) in lines {
                        let visible: Vec<[f64; 2]> = pts
                            .into_iter()
                            .filter(|p| p[0] >= t_min - 1.0 && p[0] <= t_max + 1.0)
                            .map(|p| [p[0], p[1].max(0.0)])
                            .collect();
                        if visible.len() < 2 {
                            continue;
                        }
                        let pp: PlotPoints = visible.into_iter().collect();
                        let mut line = Line::new(pp).name(name).color(color).width(1.9);
                        // A soft area wash under one or two curves gives the
                        // primary chart weight; with five overlapping series it
                        // would smear.
                        if area_fill && single {
                            line = line.fill(0.0).fill_alpha(0.10);
                        }
                        plot_ui.line(line);
                    }
                })
        })
        .inner;

    if plot_resp.response.hovered() {
        if let Some(ptr) = plot_resp.response.hover_pos() {
            let pt = plot_resp.transform.value_from_position(ptr);
            let frame = *plot_resp.transform.frame();
            let painter = ui.painter().with_clip_rect(frame);

            painter.vline(
                ptr.x,
                frame.y_range(),
                Stroke::new(1.0, t::ACCENT.gamma_multiply(0.45)),
            );

            let mut rows: Vec<(Color32, String, f64)> = Vec::new();
            for (color, name, pts) in &lines_for_hover {
                if let Some((_sx, y)) = nearest_sample(pts, pt.x) {
                    let sp = plot_resp
                        .transform
                        .position_from_point(&PlotPoint::new(pt.x, y));
                    let my = sp.y.clamp(frame.top() + 2.0, frame.bottom() - 2.0);
                    painter.circle_filled(egui::pos2(ptr.x, my), 4.0, Color32::WHITE);
                    painter.circle_filled(egui::pos2(ptr.x, my), 2.8, *color);
                    rows.push((*color, name.clone(), y));
                }
            }

            let time_s = fmt_clock(pt.x);
            let tip_id = egui::Id::new(("plot_tip", id));
            egui::show_tooltip_at_pointer(ui.ctx(), ui.layer_id(), tip_id, |ui| {
                ui.set_max_width(240.0);
                ui.spacing_mut().item_spacing.y = 5.0;
                ui.label(
                    egui::RichText::new(time_s)
                        .size(size::MICRO)
                        .color(t::INK_3)
                        .monospace(),
                );
                if rows.is_empty() {
                    ui.label(
                        egui::RichText::new(format!("{:.2} MB/s", pt.y.max(0.0)))
                            .size(size::SMALL)
                            .color(t::INK_2),
                    );
                } else {
                    for (c, name, y) in &rows {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 7.0;
                            let (r, _) =
                                ui.allocate_exact_size(Vec2::new(10.0, 3.0), Sense::hover());
                            ui.painter().rect_filled(r, CornerRadius::same(2), *c);
                            ui.label(egui::RichText::new(name).size(size::MICRO).color(t::INK_3));
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    ui.label(
                                        egui::RichText::new(format!("{y:.2}"))
                                            .size(size::SMALL)
                                            .color(t::INK)
                                            .monospace(),
                                    );
                                },
                            );
                        });
                    }
                }
            });
            // Pointer movement already schedules a repaint; a stationary
            // crosshair must not turn into an unlimited render loop.
        }
    }
}

/// Filled micro-chart for KPI cards. Drawn with the painter directly: at this
/// size axes and grids would only add noise.
pub fn sparkline(ui: &mut Ui, size_px: Vec2, values: &[f64], color: Color32) {
    let (rect, _) = ui.allocate_exact_size(size_px, Sense::hover());
    if values.len() < 2 {
        return;
    }
    let hi = values.iter().copied().fold(0.0_f64, f64::max).max(1e-6);
    let n = values.len();
    let pts: Vec<egui::Pos2> = values
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let x = rect.left() + rect.width() * (i as f32 / (n - 1) as f32);
            let y = rect.bottom() - rect.height() * (v / hi).clamp(0.0, 1.0) as f32;
            egui::pos2(x, y)
        })
        .collect();

    // The area under the curve is tiled as one trapezoid per segment. A single
    // `convex_polygon` over the whole outline is wrong here — a sparkline is not
    // convex, so the tessellator fans it into overlapping triangles and the
    // translucent fill stacks into visible wedges.
    let fill = color.gamma_multiply(0.14);
    let base = rect.bottom();
    let mut mesh = egui::Mesh::default();
    for w in pts.windows(2) {
        let (a, b) = (w[0], w[1]);
        if (b.x - a.x).abs() < 0.01 {
            continue;
        }
        let i = mesh.vertices.len() as u32;
        mesh.colored_vertex(a, fill);
        mesh.colored_vertex(b, fill);
        mesh.colored_vertex(egui::pos2(b.x, base), fill);
        mesh.colored_vertex(egui::pos2(a.x, base), fill);
        mesh.add_triangle(i, i + 1, i + 2);
        mesh.add_triangle(i, i + 2, i + 3);
    }
    if !mesh.is_empty() {
        ui.painter().add(egui::Shape::mesh(mesh));
    }
    ui.painter()
        .add(egui::Shape::line(pts.clone(), Stroke::new(1.4, color)));
    if let Some(last) = pts.last() {
        ui.painter().circle_filled(*last, 2.2, color);
    }
}

/// Displayed-value policy for a live metric.
///
/// A 500 ms sampler driving a per-frame tween makes every decimal churn ~18
/// times per update, which is unreadable at KPI size. So the value is
/// low-passed and only re-published on a fixed cadence: the number still moves
/// and still tracks reality, but it settles two or three times a second
/// instead of every frame. The sparkline beside it keeps the full detail.
fn metered(ui: &Ui, id: egui::Id, value: f64) -> f64 {
    const CADENCE: f64 = 0.30;
    const ALPHA: f64 = 0.55;

    let now = ui.input(|i| i.time);
    match ui.ctx().data(|d| d.get_temp::<(f64, f64)>(id)) {
        Some((shown, at)) if now - at < CADENCE => shown,
        Some((shown, _)) => {
            let next = shown + (value - shown) * ALPHA;
            ui.ctx().data_mut(|d| d.insert_temp(id, (next, now)));
            next
        }
        None => {
            ui.ctx().data_mut(|d| d.insert_temp(id, (value, now)));
            value
        }
    }
}

/// Fewer decimals as the magnitude grows: at 3 significant digits a large
/// number stops flickering without losing any meaningful precision.
fn kpi_text(v: f64) -> String {
    if v >= 100.0 {
        format!("{v:.0}")
    } else if v >= 10.0 {
        format!("{v:.1}")
    } else {
        format!("{v:.2}")
    }
}

/// KPI tile: label, smoothed value, unit, and an optional trailing sparkline.
pub fn kpi_card(
    ui: &mut Ui,
    label: &str,
    value: f64,
    unit: &str,
    color: Color32,
    trend: &[f64],
    explain: &str,
) {
    widgets::card()
        .inner_margin(egui::Margin::symmetric(15, 12))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.set_min_height(64.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(egui::RichText::new(label).size(size::MICRO).color(t::INK_3));
                if !explain.is_empty() {
                    widgets::hint(ui, explain);
                }
            });
            ui.add_space(3.0);
            ui.horizontal(|ui| {
                let shown = metered(ui, ui.id().with(("kpi", label)), value);
                ui.label(
                    egui::RichText::new(kpi_text(shown))
                        .size(size::KPI)
                        .strong()
                        .color(color),
                );
                ui.add_space(1.0);
                ui.label(egui::RichText::new(unit).size(size::MICRO).color(t::INK_3));
                if trend.len() >= 2 {
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Max), |ui| {
                        sparkline(ui, Vec2::new(66.0, 26.0), trend, color);
                    });
                }
            });
        });
}

/// A KPI tile whose value is already formatted (counts, ratios, "3 / 12").
pub fn kpi_text_card(
    ui: &mut Ui,
    label: &str,
    value: &str,
    unit: &str,
    color: Color32,
    explain: &str,
) {
    widgets::card()
        .inner_margin(egui::Margin::symmetric(15, 12))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            ui.set_min_height(64.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 6.0;
                ui.label(egui::RichText::new(label).size(size::MICRO).color(t::INK_3));
                if !explain.is_empty() {
                    widgets::hint(ui, explain);
                }
            });
            ui.add_space(3.0);
            ui.horizontal(|ui| {
                ui.label(
                    egui::RichText::new(value)
                        .size(size::KPI)
                        .strong()
                        .color(color),
                );
                ui.add_space(1.0);
                ui.label(egui::RichText::new(unit).size(size::MICRO).color(t::INK_3));
            });
        });
}
