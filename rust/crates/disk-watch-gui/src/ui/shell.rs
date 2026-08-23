//! Application shell: the navigation rail, page-transition wrapper, and the
//! transient toast that replaced the old status text crammed into the header.

use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontId, Layout, Rect, Sense, Stroke, StrokeKind,
    Ui, Vec2,
};
use std::time::Instant;

use crate::theme::{self as t, motion, size};
use crate::ui::widgets::{self, Tone};
use disk_watch_core::tr;

pub const RAIL_W: f32 = 176.0;
const ITEM_H: f32 = 34.0;

/// The ACDF mark: a platter with a spindle hole. Drawn, not shipped as an asset,
/// so it always matches the accent colour.
fn app_mark(ui: &mut Ui, side: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(side), Sense::hover());
    let p = ui.painter();
    p.rect_filled(rect, CornerRadius::same(8), t::ACCENT);
    // Lit top edge — a single highlight is enough to keep the tile from
    // looking like a flat swatch.
    p.rect_filled(
        Rect::from_min_size(rect.min, Vec2::new(rect.width(), rect.height() * 0.5)),
        CornerRadius {
            nw: 8,
            ne: 8,
            sw: 0,
            se: 0,
        },
        Color32::from_white_alpha(20),
    );
    let c = rect.center();
    p.circle_stroke(c, side * 0.26, Stroke::new(side * 0.085, Color32::WHITE));
    p.circle_filled(c, side * 0.075, Color32::WHITE);
}

/// Vertical navigation rail. Returns the newly-clicked index, if any.
///
/// The selection is one pill that slides between rows rather than six pills
/// blinking on and off — the eye follows the movement and keeps its place.
pub fn nav_rail(
    ui: &mut Ui,
    labels: &[&str],
    selected: usize,
    online: bool,
    uptime_min: Option<u64>,
    silent: bool,
) -> Option<usize> {
    let mut clicked = None;

    ui.add_space(16.0);
    ui.horizontal(|ui| {
        ui.add_space(14.0);
        ui.spacing_mut().item_spacing.x = 9.0;
        app_mark(ui, 26.0);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            ui.label(
                egui::RichText::new(disk_watch_core::APP_NAME)
                    .size(size::TITLE)
                    .strong()
                    .color(t::INK),
            );
            ui.label(egui::RichText::new("Disk Guard").size(9.5).color(t::INK_4));
        });
    });
    ui.add_space(18.0);

    let w = ui.available_width() - 16.0;
    // Reserve the pill so it paints beneath the labels.
    let pill_idx = ui.painter().add(egui::Shape::Noop);

    let mut target_y = 0.0_f32;
    let mut pill_rect = Rect::NOTHING;
    let mut rows = Vec::with_capacity(labels.len());

    for (i, label) in labels.iter().enumerate() {
        ui.horizontal(|ui| {
            ui.add_space(8.0);
            let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, ITEM_H), Sense::click());
            if resp.clicked() {
                clicked = Some(i);
            }
            if i == selected {
                target_y = rect.top();
                pill_rect = rect;
            }
            rows.push((i, rect));

            let on = i == selected;
            let hov = ui.ctx().animate_bool_with_time(
                resp.id.with("h"),
                resp.hovered() && !on,
                motion::FAST,
            );
            let sel = ui
                .ctx()
                .animate_bool_with_time(resp.id.with("s"), on, motion::BASE);

            if hov > 0.01 {
                ui.painter().rect_filled(
                    rect,
                    CornerRadius::same(t::RADIUS_CTRL),
                    t::HOVER_WASH.gamma_multiply(hov * 0.9),
                );
            }
            ui.painter().text(
                egui::pos2(rect.left() + 14.0, rect.center().y),
                Align2::LEFT_CENTER,
                label,
                FontId::proportional(size::BODY),
                t::mix(t::mix(t::INK_2, t::INK, hov), t::ACCENT, sel),
            );
        });
        ui.add_space(2.0);
    }

    if pill_rect != Rect::NOTHING {
        let y = ui
            .ctx()
            .animate_value_with_time(ui.id().with("nav_pill"), target_y, motion::BASE);
        let r = Rect::from_min_size(egui::pos2(pill_rect.left(), y), pill_rect.size());
        let mut shapes = vec![egui::Shape::rect_filled(
            r,
            CornerRadius::same(t::RADIUS_CTRL),
            t::ACCENT_WASH,
        )];
        // Leading marker: the classic "you are here" tick of pro tool rails.
        shapes.push(egui::Shape::rect_filled(
            Rect::from_min_size(
                egui::pos2(r.left() - 8.0, r.center().y - 8.0),
                Vec2::new(3.0, 16.0),
            ),
            CornerRadius::same(2),
            t::ACCENT,
        ));
        ui.painter().set(pill_idx, egui::Shape::Vec(shapes));
        if (y - target_y).abs() > 0.2 {
            ui.ctx().request_repaint();
        }
    }

    // Footer: connection state lives here permanently instead of competing
    // with the page title for attention.
    ui.with_layout(Layout::bottom_up(Align::Min), |ui| {
        ui.add_space(14.0);
        if silent {
            ui.horizontal(|ui| {
                ui.add_space(14.0);
                widgets::pill_hint(
                    ui,
                    tr!("静默模式", "Silent mode"),
                    Tone::Warn,
                    tr!(
                        "继续采集、排行与记录，但不发送任何系统通知。托盘菜单可随时切换。",
                        "Keeps measuring, ranking and recording, but sends no system notification. The tray menu toggles it at any time."
                    ),
                );
            });
            ui.add_space(8.0);
        }
        ui.horizontal(|ui| {
            ui.add_space(12.0);
            ui.spacing_mut().item_spacing.x = 4.0;
            widgets::status_dot(ui, online);
            ui.label(
                egui::RichText::new(if online {
                    tr!("监控在线", "Monitor online")
                } else {
                    tr!("监控离线", "Monitor offline")
                })
                .size(size::MICRO)
                .color(if online { t::OK } else { t::INK_3 }),
            );
            if let Some(m) = uptime_min {
                ui.label(
                    egui::RichText::new(tr!(format!("· {m} 分钟"), format!("· {m} min")))
                        .size(size::MICRO)
                        .color(t::INK_4),
                );
            }
        });
        ui.add_space(10.0);
        let (r, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
        ui.painter().rect_filled(r, 0, t::HAIRLINE_SOFT);
    });

    // The rail's own right edge. A single soft hairline on top of the
    // white-to-canvas colour step, instead of egui's separator plus a frame
    // stroke stacked into a hard rule.
    let edge = ui.max_rect();
    ui.painter().rect_filled(
        Rect::from_min_size(
            egui::pos2(edge.right() - 1.0, edge.top()),
            Vec2::new(1.0, edge.height()),
        ),
        0,
        t::HAIRLINE_SOFT,
    );

    clicked
}

/// Content header: page title, one-line purpose, and the page's own actions.
pub fn page_header(ui: &mut Ui, title: &str, subtitle: &str, actions: impl FnOnce(&mut Ui)) {
    ui.horizontal(|ui| {
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 2.0;
            ui.label(egui::RichText::new(title).size(17.0).strong().color(t::INK));
            if !subtitle.is_empty() {
                ui.label(
                    egui::RichText::new(subtitle)
                        .size(size::MICRO)
                        .color(t::INK_3),
                );
            }
        });
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            actions(ui);
        });
    });
    ui.add_space(14.0);
}

/// Wraps a page body in a short fade-and-rise. Switching tabs should feel like
/// a surface arriving, not a hard cut.
pub fn transition<R>(ui: &mut Ui, since: Instant, add: impl FnOnce(&mut Ui) -> R) -> R {
    const DUR: f32 = 0.22;
    let e = since.elapsed().as_secs_f32();
    let raw = (e / DUR).clamp(0.0, 1.0);
    let p = raw * raw * (3.0 - 2.0 * raw);
    if raw < 1.0 {
        ui.ctx().request_repaint();
    }
    ui.add_space((1.0 - p) * 10.0);
    ui.multiply_opacity(0.15 + 0.85 * p);
    add(ui)
}

/// Bottom-right transient message. Slides in, holds, fades out — so a note like
/// "Settings saved" no longer has to live permanently in the chrome.
pub fn toast(ctx: &egui::Context, text: &str, since: Instant, tone: Tone) {
    const IN: f32 = 0.18;
    const HOLD: f32 = 5.0;
    const OUT: f32 = 0.45;
    let e = since.elapsed().as_secs_f32();
    if e > IN + HOLD + OUT {
        return;
    }
    let a = if e < IN {
        e / IN
    } else if e < IN + HOLD {
        1.0
    } else {
        1.0 - (e - IN - HOLD) / OUT
    };
    let a = (a.clamp(0.0, 1.0)).powf(0.85);
    let rise = (1.0 - a) * 10.0;
    if e < IN || e >= IN + HOLD {
        ctx.request_repaint();
    }

    let c = tone.color();
    egui::Area::new(egui::Id::new("acdf_toast"))
        .anchor(Align2::RIGHT_BOTTOM, Vec2::new(-20.0, -18.0 + rise))
        .interactable(false)
        .order(egui::Order::Tooltip)
        .show(ctx, |ui| {
            ui.multiply_opacity(a);
            egui::Frame::new()
                .fill(t::SURFACE)
                .stroke(Stroke::new(1.0, t::HAIRLINE))
                .corner_radius(CornerRadius::same(10))
                .shadow(t::popover_shadow())
                .inner_margin(egui::Margin::symmetric(13, 10))
                .show(ui, |ui| {
                    ui.set_max_width(360.0);
                    ui.horizontal_top(|ui| {
                        ui.spacing_mut().item_spacing.x = 9.0;
                        let (bar, _) = ui.allocate_exact_size(Vec2::new(3.0, 15.0), Sense::hover());
                        ui.painter().rect_filled(bar, CornerRadius::same(2), c);
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(text).size(size::SMALL).color(t::INK),
                            )
                            .wrap(),
                        );
                    });
                });
        });
}

/// Modal scaffold: dimmed backdrop, centred sheet, scale-and-fade entry.
pub fn modal<R>(
    ctx: &egui::Context,
    id: &str,
    title: &str,
    width: f32,
    add: impl FnOnce(&mut Ui) -> R,
) {
    let anim_id = egui::Id::new((id, "anim"));
    let a = ctx.animate_bool_with_time(anim_id, true, motion::BASE);

    egui::Area::new(egui::Id::new((id, "veil")))
        .order(egui::Order::Background)
        .fixed_pos(egui::Pos2::ZERO)
        .interactable(false)
        .show(ctx, |ui| {
            let screen = ui.ctx().screen_rect();
            ui.painter()
                .rect_filled(screen, 0, Color32::from_black_alpha((70.0 * a) as u8));
        });

    egui::Area::new(egui::Id::new(id))
        .anchor(Align2::CENTER_CENTER, Vec2::new(0.0, (1.0 - a) * -8.0))
        .order(egui::Order::Foreground)
        .show(ctx, |ui| {
            ui.multiply_opacity(a);
            egui::Frame::new()
                .fill(t::SURFACE)
                .stroke(Stroke::new(1.0, t::HAIRLINE))
                .corner_radius(CornerRadius::same(14))
                .shadow(t::popover_shadow())
                .inner_margin(egui::Margin::symmetric(20, 18))
                .show(ui, |ui| {
                    ui.set_width(width);
                    ui.label(
                        egui::RichText::new(title)
                            .size(size::TITLE)
                            .strong()
                            .color(t::INK),
                    );
                    ui.add_space(12.0);
                    add(ui);
                });
        });
    if a < 1.0 {
        ctx.request_repaint();
    }
}

/// Dismiss animation state so the next open replays the entry.
pub fn modal_reset(ctx: &egui::Context, id: &str) {
    ctx.animate_bool_with_time(egui::Id::new((id, "anim")), false, 0.0);
}

/// Row of bullet-style facts inside a modal — replaces stacked `ui.label`
/// paragraphs that used to make confirmations look like a EULA.
pub fn modal_facts(ui: &mut Ui, facts: &[(&str, &str)]) {
    for (head, body) in facts {
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            let (dot, _) = ui.allocate_exact_size(Vec2::new(5.0, 17.0), Sense::hover());
            ui.painter()
                .circle_filled(dot.center(), 2.2, t::ACCENT.gamma_multiply(0.7));
            ui.vertical(|ui| {
                ui.spacing_mut().item_spacing.y = 1.0;
                ui.label(egui::RichText::new(*head).size(size::SMALL).color(t::INK));
                if !body.is_empty() {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(*body).size(size::MICRO).color(t::INK_3),
                        )
                        .wrap(),
                    );
                }
            });
        });
        ui.add_space(7.0);
    }
}

/// Footer button pair for modals: cancel on the left, commit on the right.
pub fn modal_actions(ui: &mut Ui, cancel: &str, confirm: &str, danger: bool) -> (bool, bool) {
    let mut c = false;
    let mut k = false;
    ui.add_space(4.0);
    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            if widgets::button_sized(
                ui,
                confirm,
                if danger {
                    widgets::Btn::Danger
                } else {
                    widgets::Btn::Primary
                },
                104.0,
            )
            .clicked()
            {
                k = true;
            }
            if widgets::button_sized(ui, cancel, widgets::Btn::Secondary, 82.0).clicked() {
                c = true;
            }
        });
    });
    (c, k)
}

/// Rounded rect helper used by pages that paint their own chrome.
pub fn stroke_rect(ui: &Ui, rect: Rect, radius: u8, fill: Color32, stroke: Color32) {
    ui.painter().rect(
        rect,
        CornerRadius::same(radius),
        fill,
        Stroke::new(1.0, stroke),
        StrokeKind::Inside,
    );
}
