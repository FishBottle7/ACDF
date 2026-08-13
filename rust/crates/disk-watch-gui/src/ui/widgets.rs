//! Animated primitives shared by every ACDF page.
//!
//! Two rules drive this module:
//!
//! * **Motion belongs to interaction.** Hover, selection, and value changes
//!   animate; static chrome does not. Nothing loops or pulses for decoration
//!   except the one connection indicator, which is genuinely stateful.
//! * **Prose belongs in tooltips.** Long caveats are attached to a [`hint`]
//!   marker or folded into a [`disclosure`] instead of being stacked as
//!   paragraphs. Every panel should be skimmable in one glance.

use eframe::egui::text::{LayoutJob, TextFormat, TextWrapping};
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontId, Layout, Margin, Rect, Response, RichText,
    Sense, Stroke, StrokeKind, Ui, Vec2,
};
use std::sync::Arc;

use crate::theme::{self as t, motion, size};

// ── shared helpers ──────────────────────────────────────────────────────────

/// Smooth-step easing: no linear ramps anywhere in the UI.
fn ease(x: f32) -> f32 {
    let x = x.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

fn font(px: f32) -> FontId {
    FontId::proportional(px)
}

fn mono(px: f32) -> FontId {
    FontId::monospace(px)
}

/// Single-line galley that elides with `…` instead of overflowing its column.
fn clipped(ui: &Ui, text: &str, px: f32, max_w: f32, strong: bool) -> Arc<egui::Galley> {
    let mut job = LayoutJob::single_section(
        text.to_owned(),
        TextFormat {
            font_id: font(px),
            color: Color32::PLACEHOLDER,
            ..Default::default()
        },
    );
    job.wrap = TextWrapping::truncate_at_width(max_w.max(8.0));
    if strong {
        // egui has no synthetic bold; strength is carried by color instead.
    }
    ui.painter().layout_job(job)
}

fn text_w(ui: &Ui, s: &str, px: f32) -> f32 {
    ui.painter()
        .layout_no_wrap(s.to_owned(), font(px), Color32::PLACEHOLDER)
        .size()
        .x
}

// ── tone ────────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    Neutral,
    Info,
    Ok,
    Warn,
    Danger,
}

impl Tone {
    pub fn color(self) -> Color32 {
        match self {
            Self::Neutral => t::INK_3,
            Self::Info => t::ACCENT,
            Self::Ok => t::OK,
            Self::Warn => t::WARN,
            Self::Danger => t::DANGER,
        }
    }
}

// ── containers ──────────────────────────────────────────────────────────────

/// The one elevation in the app: white paper on the canvas.
pub fn card() -> egui::Frame {
    egui::Frame::new()
        .fill(t::SURFACE)
        .stroke(Stroke::new(1.0, t::HAIRLINE))
        .corner_radius(CornerRadius::same(t::RADIUS_CARD))
        .shadow(t::card_shadow())
        .inner_margin(Margin::symmetric(16, 14))
}

/// A recessed well for logs, tables, and plot bodies.
pub fn well() -> egui::Frame {
    egui::Frame::new()
        .fill(t::SUNKEN)
        .corner_radius(CornerRadius::same(t::RADIUS_CTRL))
        .inner_margin(Margin::symmetric(10, 8))
}

/// Card title, optional dimmed qualifier, optional tooltip-only explanation.
pub fn section(ui: &mut Ui, title: &str, sub: &str, explain: &str) {
    section_with(ui, title, sub, explain, |_| {});
}

/// [`section`] plus a right-aligned trailing control (segmented switch, pill…).
pub fn section_with(
    ui: &mut Ui,
    title: &str,
    sub: &str,
    explain: &str,
    trailing: impl FnOnce(&mut Ui),
) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        ui.label(
            RichText::new(title)
                .size(size::SECTION)
                .strong()
                .color(t::INK),
        );
        if !sub.is_empty() {
            ui.label(RichText::new(sub).size(size::MICRO).color(t::INK_3));
        }
        if !explain.is_empty() {
            hint(ui, explain);
        }
        ui.with_layout(Layout::right_to_left(Align::Center), trailing);
    });
    ui.add_space(11.0);
}

/// A hairline divider with breathing room; never `ui.separator()`.
pub fn rule(ui: &mut Ui) {
    ui.add_space(10.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 1.0), Sense::hover());
    ui.painter().rect_filled(rect, 0, t::HAIRLINE);
    ui.add_space(10.0);
}

// ── information affordances ─────────────────────────────────────────────────

/// The density valve: an unobtrusive `i` that parks a full paragraph in a
/// tooltip. Prefer this over a third line of muted text.
pub fn hint(ui: &mut Ui, explain: &str) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::splat(15.0), Sense::hover());
    let a = ui
        .ctx()
        .animate_bool_with_time(resp.id, resp.hovered(), motion::FAST);
    let c = t::mix(t::INK_4, t::ACCENT, a);
    let p = ui.painter();
    p.circle_filled(rect.center(), 7.0, t::mix(t::SURFACE, c, 0.10 * a));
    p.circle_stroke(rect.center(), 6.5, Stroke::new(1.1, c));
    p.text(rect.center(), Align2::CENTER_CENTER, "i", font(9.5), c);
    resp.on_hover_cursor(egui::CursorIcon::Help)
        .on_hover_text(RichText::new(explain).size(size::SMALL).color(t::INK_2))
}

/// One-line callout. Anything longer than two lines belongs in a [`disclosure`].
pub fn note(ui: &mut Ui, tone: Tone, text: &str) {
    let c = tone.color();
    egui::Frame::new()
        .fill(t::wash(c, 0.07))
        .corner_radius(CornerRadius::same(t::RADIUS_CTRL))
        .inner_margin(Margin {
            left: 10,
            right: 12,
            top: 8,
            bottom: 8,
        })
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal_top(|ui| {
                ui.spacing_mut().item_spacing.x = 9.0;
                let (bar, _) = ui.allocate_exact_size(Vec2::new(3.0, 15.0), Sense::hover());
                ui.painter().rect_filled(bar, CornerRadius::same(2), c);
                ui.add(
                    egui::Label::new(RichText::new(text).size(size::SMALL).color(t::mix(
                        t::INK,
                        c,
                        0.30,
                    )))
                    .wrap(),
                );
            });
        });
}

/// Folds technical caveats out of the reading path. Height and opacity animate.
pub fn disclosure<R>(ui: &mut Ui, id_salt: &str, label: &str, add: impl FnOnce(&mut Ui) -> R) {
    let id = ui.make_persistent_id(id_salt);
    let mut state = egui::containers::collapsing_header::CollapsingState::load_with_default_open(
        ui.ctx(),
        id,
        false,
    );

    let w = text_w(ui, label, size::MICRO) + 22.0;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 20.0), Sense::click());
    if resp.clicked() {
        state.toggle(ui);
    }
    let open = state.openness(ui.ctx());
    let hov = ui
        .ctx()
        .animate_bool_with_time(id.with("h"), resp.hovered(), motion::FAST);
    let c = t::mix(t::INK_3, t::ACCENT, hov.max(open * 0.6));

    // Chevron sweeps from ▸ to ▾ by rotating its three points around the centre.
    let cc = egui::pos2(rect.left() + 6.0, rect.center().y);
    let ang = ease(open) * std::f32::consts::FRAC_PI_2;
    let (sa, ca) = ang.sin_cos();
    let rot = |dx: f32, dy: f32| egui::pos2(cc.x + dx * ca - dy * sa, cc.y + dx * sa + dy * ca);
    ui.painter().add(egui::Shape::line(
        vec![rot(-1.6, -3.4), rot(1.8, 0.0), rot(-1.6, 3.4)],
        Stroke::new(1.4, c),
    ));
    ui.painter().text(
        egui::pos2(rect.left() + 15.0, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        font(size::MICRO),
        c,
    );

    state.show_body_unindented(ui, |ui| {
        ui.multiply_opacity(ease(open));
        ui.add_space(6.0);
        add(ui);
        ui.add_space(2.0);
    });
    if open > 0.0 && open < 1.0 {
        ui.ctx().request_repaint();
    }
}

/// Compact bullet used inside a [`disclosure`]. Wraps, stays one thought long.
pub fn bullet(ui: &mut Ui, text: &str) {
    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 7.0;
        let (dot, _) = ui.allocate_exact_size(Vec2::new(4.0, 15.0), Sense::hover());
        ui.painter().circle_filled(dot.center(), 1.8, t::INK_4);
        ui.add(egui::Label::new(RichText::new(text).size(size::MICRO).color(t::INK_2)).wrap());
    });
    ui.add_space(3.0);
}

// ── badges ──────────────────────────────────────────────────────────────────

/// Tinted capsule. Replaces sentences like "ETW 运行中 · 事件 1234".
pub fn pill(ui: &mut Ui, text: &str, tone: Tone) -> Response {
    let c = tone.color();
    let w = text_w(ui, text, size::MICRO) + 18.0;
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 21.0), Sense::hover());
    let p = ui.painter();
    p.rect(
        rect,
        CornerRadius::same(t::RADIUS_PILL),
        t::wash(c, 0.10),
        Stroke::new(1.0, t::wash(c, 0.26)),
        StrokeKind::Inside,
    );
    p.text(
        rect.center(),
        Align2::CENTER_CENTER,
        text,
        font(size::MICRO),
        t::mix(c, t::INK, 0.15),
    );
    resp
}

/// A pill with an explanation parked behind it.
pub fn pill_hint(ui: &mut Ui, text: &str, tone: Tone, explain: &str) {
    let r = pill(ui, text, tone);
    if !explain.is_empty() {
        r.on_hover_text(RichText::new(explain).size(size::SMALL).color(t::INK_2));
    }
}

/// Connection indicator. The halo breathes only while genuinely connected, so
/// motion here carries information rather than decoration.
pub fn status_dot(ui: &mut Ui, online: bool) {
    let (rect, _) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
    let c = if online { t::OK } else { t::INK_4 };
    if online {
        let phase = ui.input(|i| i.time) as f32;
        let pulse = 0.5 + 0.5 * (phase * 2.0).sin();
        ui.painter().circle_filled(
            rect.center(),
            3.5 + 3.0 * pulse,
            c.gamma_multiply(0.16 * (1.0 - pulse * 0.5)),
        );
        ui.ctx()
            .request_repaint_after(std::time::Duration::from_millis(50));
    }
    ui.painter().circle_filled(rect.center(), 3.5, c);
}

// ── buttons ─────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Btn {
    /// Filled accent. One per view.
    Primary,
    /// Outlined neutral.
    Secondary,
    /// Text-only, for low-stakes utilities.
    Ghost,
    /// Outlined red, for destructive confirmation.
    Danger,
}

pub fn button(ui: &mut Ui, label: &str, kind: Btn) -> Response {
    button_sized(ui, label, kind, 0.0)
}

/// `min_w` of 0 hugs the label; a positive value keeps a button row aligned.
pub fn button_sized(ui: &mut Ui, label: &str, kind: Btn, min_w: f32) -> Response {
    let w = (text_w(ui, label, size::BODY) + 28.0).max(min_w);
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 32.0), Sense::click());
    let enabled = ui.is_enabled();

    let id = resp.id;
    let hov =
        ui.ctx()
            .animate_bool_with_time(id.with("h"), enabled && resp.hovered(), motion::FAST);
    let prs = ui.ctx().animate_bool_with_time(
        id.with("p"),
        enabled && resp.is_pointer_button_down_on(),
        0.06,
    );

    // Press compresses the whole control by a hair — cheaper than a shadow
    // change and reads as physical.
    let draw = rect.shrink(prs * 1.0);
    let (fill, stroke, ink) = match kind {
        Btn::Primary => (
            t::mix(t::ACCENT, t::ACCENT_DEEP, hov.max(prs)),
            Stroke::NONE,
            Color32::WHITE,
        ),
        Btn::Secondary => (
            t::mix(t::SURFACE, t::HOVER_WASH, hov),
            Stroke::new(1.0, t::mix(t::HAIRLINE, t::HAIRLINE_STRONG, hov)),
            t::mix(t::INK_2, t::INK, hov),
        ),
        Btn::Ghost => (
            t::mix(Color32::TRANSPARENT, t::HOVER_WASH, hov),
            Stroke::NONE,
            t::mix(t::INK_3, t::ACCENT, hov),
        ),
        Btn::Danger => (
            t::mix(t::SURFACE, t::wash(t::DANGER, 0.10), hov),
            Stroke::new(1.0, t::wash(t::DANGER, 0.40)),
            t::DANGER,
        ),
    };

    let p = ui.painter();
    if kind == Btn::Primary {
        // A one-pixel top highlight gives the filled button a lit edge.
        p.rect_filled(
            draw.expand(0.0),
            CornerRadius::same(t::RADIUS_CTRL),
            fill.gamma_multiply(if enabled { 1.0 } else { 0.45 }),
        );
    } else {
        p.rect(
            draw,
            CornerRadius::same(t::RADIUS_CTRL),
            fill,
            stroke,
            StrokeKind::Inside,
        );
    }
    p.text(
        draw.center(),
        Align2::CENTER_CENTER,
        label,
        font(size::BODY),
        if enabled {
            ink
        } else {
            t::mix(ink, t::SURFACE, 0.55)
        },
    );
    resp
}

/// Animated sliding segmented control. Used instead of stacking two charts.
pub fn segmented(ui: &mut Ui, id_salt: &str, selected: &mut usize, labels: &[&str]) -> bool {
    let id = ui.make_persistent_id(id_salt);
    let pad = 3.0;
    let seg_w: Vec<f32> = labels
        .iter()
        .map(|l| text_w(ui, l, size::MICRO) + 22.0)
        .collect();
    let total: f32 = seg_w.iter().sum::<f32>() + pad * 2.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(total, 26.0), Sense::hover());

    ui.painter().rect(
        rect,
        CornerRadius::same(t::RADIUS_PILL),
        t::SUNKEN,
        Stroke::new(1.0, t::HAIRLINE),
        StrokeKind::Inside,
    );

    // Resolve clicks before calculating the thumb target. Previously the target
    // was one frame behind the label state, and the normal 500 ms UI cadence
    // made the intended 180 ms transition look like an instant jump.
    let mut x = rect.left() + pad;
    let mut bounds = Vec::with_capacity(labels.len());
    let mut responses = Vec::with_capacity(labels.len());
    let mut changed = false;
    for (i, w) in seg_w.iter().copied().enumerate() {
        let seg = Rect::from_min_size(
            egui::pos2(x, rect.top() + pad),
            Vec2::new(w, rect.height() - pad * 2.0),
        );
        let resp = ui.interact(seg, id.with(i), Sense::click());
        if resp.clicked() && *selected != i {
            *selected = i;
            changed = true;
        }
        bounds.push((x, w));
        responses.push((seg, resp));
        x += w;
    }

    // The thumb interpolates in pixel space so uneven label widths still glide.
    let (target_x, target_w) = bounds
        .get(*selected)
        .copied()
        .or_else(|| bounds.first().copied())
        .unwrap_or((rect.left() + pad, 0.0));
    let ax = ui
        .ctx()
        .animate_value_with_time(id.with("x"), target_x, motion::BASE);
    let aw = ui
        .ctx()
        .animate_value_with_time(id.with("w"), target_w, motion::BASE);
    let thumb = Rect::from_min_size(
        egui::pos2(ax, rect.top() + pad),
        Vec2::new(aw, rect.height() - pad * 2.0),
    );
    ui.painter().rect(
        thumb,
        CornerRadius::same(t::RADIUS_PILL),
        t::SURFACE,
        Stroke::new(1.0, t::HAIRLINE_STRONG),
        StrokeKind::Inside,
    );

    if changed || (ax - target_x).abs() > 0.1 || (aw - target_w).abs() > 0.1 {
        ui.ctx().request_repaint();
    }

    for (i, (seg, resp)) in responses.into_iter().enumerate() {
        let on = i == *selected;
        let hov = ui.ctx().animate_bool_with_time(
            id.with(("hv", i)),
            resp.hovered() && !on,
            motion::FAST,
        );
        let sel = ui
            .ctx()
            .animate_bool_with_time(id.with(("sl", i)), on, motion::BASE);
        ui.painter().text(
            seg.center(),
            Align2::CENTER_CENTER,
            labels[i],
            font(size::MICRO),
            t::mix(t::mix(t::INK_3, t::INK_2, hov), t::ACCENT, sel),
        );
    }
    changed
}

// ── inputs ──────────────────────────────────────────────────────────────────

/// Animated switch. Replaces `ui.checkbox` so settings read as a control panel
/// rather than a form, and moves the old inline caveat into `explain`.
pub fn toggle(ui: &mut Ui, value: &mut bool, label: &str, explain: &str) -> bool {
    let row_h = 26.0;
    let full = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(full, row_h), Sense::click());
    let mut changed = false;
    if resp.clicked() {
        *value = !*value;
        changed = true;
    }

    let id = resp.id;
    let on = ui
        .ctx()
        .animate_bool_with_time(id.with("v"), *value, motion::BASE);
    let hov = ui
        .ctx()
        .animate_bool_with_time(id.with("h"), resp.hovered(), motion::FAST);

    let track = Rect::from_min_size(
        egui::pos2(rect.left(), rect.center().y - 9.0),
        Vec2::new(32.0, 18.0),
    );
    let off = t::mix(t::HAIRLINE_STRONG, t::INK_4, hov * 0.5);
    let p = ui.painter();
    p.rect_filled(
        track,
        CornerRadius::same(t::RADIUS_PILL),
        t::mix(off, t::ACCENT, ease(on)),
    );
    let knob_x = track.left() + 9.0 + ease(on) * 14.0;
    p.circle_filled(egui::pos2(knob_x, track.center().y), 6.6, Color32::WHITE);
    p.circle_filled(
        egui::pos2(knob_x, track.center().y),
        6.6,
        Color32::from_white_alpha(255),
    );

    let tx = track.right() + 11.0;
    p.text(
        egui::pos2(tx, rect.center().y),
        Align2::LEFT_CENTER,
        label,
        font(size::BODY),
        t::mix(t::INK_2, t::INK, hov.max(on)),
    );

    if !explain.is_empty() {
        let hx = tx + text_w(ui, label, size::BODY) + 7.0;
        let hr = Rect::from_center_size(egui::pos2(hx + 7.0, rect.center().y), Vec2::splat(15.0));
        let hresp = ui.interact(hr, id.with("i"), Sense::hover());
        let a = ui
            .ctx()
            .animate_bool_with_time(id.with("ia"), hresp.hovered(), motion::FAST);
        let c = t::mix(t::INK_4, t::ACCENT, a);
        ui.painter()
            .circle_stroke(hr.center(), 6.5, Stroke::new(1.1, c));
        ui.painter()
            .text(hr.center(), Align2::CENTER_CENTER, "i", font(9.5), c);
        hresp.on_hover_text(RichText::new(explain).size(size::SMALL).color(t::INK_2));
    }
    changed
}

/// Label + live value chip above a full-width slider. Far calmer than egui's
/// default `Slider` with its inline drag-value box.
pub fn slider_row(
    ui: &mut Ui,
    label: &str,
    value: &mut f64,
    range: std::ops::RangeInclusive<f64>,
    unit: &str,
    decimals: usize,
    explain: &str,
) -> bool {
    let mut changed = false;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.label(RichText::new(label).size(size::MICRO).color(t::INK_3));
        if !explain.is_empty() {
            hint(ui, explain);
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let txt = format!("{:.*}{unit}", decimals, *value);
            let w = text_w(ui, &txt, size::MICRO) + 14.0;
            let (r, _) = ui.allocate_exact_size(Vec2::new(w, 19.0), Sense::hover());
            ui.painter()
                .rect_filled(r, CornerRadius::same(5), t::SUNKEN);
            ui.painter().text(
                r.center(),
                Align2::CENTER_CENTER,
                txt,
                mono(size::MICRO),
                t::INK_2,
            );
        });
    });
    ui.add_space(2.0);
    ui.spacing_mut().slider_width = ui.available_width() - 4.0;
    let resp = ui.add(
        egui::Slider::new(value, range)
            .show_value(false)
            .trailing_fill(true),
    );
    if resp.changed() {
        changed = true;
    }
    ui.add_space(6.0);
    changed
}

// ── data display ────────────────────────────────────────────────────────────

pub struct Stat<'a> {
    pub label: &'a str,
    pub value: String,
    pub tone: Option<Color32>,
}

pub fn stat<'a>(label: &'a str, value: impl Into<String>) -> Stat<'a> {
    Stat {
        label,
        value: value.into(),
        tone: None,
    }
}

impl<'a> Stat<'a> {
    pub fn tone(mut self, c: Color32) -> Self {
        self.tone = Some(c);
        self
    }
}

/// Turns a multi-line `format!` blob into an aligned label-over-value grid.
/// This is the main cure for the old wall-of-text panels.
pub fn stat_grid(ui: &mut Ui, cols: usize, items: &[Stat<'_>]) {
    let cols = cols.max(1);
    let gap = 12.0;
    let full = ui.available_width();
    let cell_w = ((full - gap * (cols as f32 - 1.0)) / cols as f32).max(60.0);

    for chunk in items.chunks(cols) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for s in chunk {
                let (rect, _) = ui.allocate_exact_size(Vec2::new(cell_w, 38.0), Sense::hover());
                let p = ui.painter();
                let lab = clipped(ui, s.label, size::MICRO, cell_w, false);
                p.galley(egui::pos2(rect.left(), rect.top()), lab, t::INK_3);
                let val = clipped(ui, &s.value, 14.0, cell_w, true);
                p.galley(
                    egui::pos2(rect.left(), rect.top() + 17.0),
                    val,
                    s.tone.unwrap_or(t::INK),
                );
            }
        });
        ui.add_space(6.0);
    }
}

/// Monospace path with a copy affordance that appears on hover.
pub fn path_row(ui: &mut Ui, label: &str, path: &str) {
    let full = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(full, 24.0), Sense::click());
    let hov = ui
        .ctx()
        .animate_bool_with_time(resp.id, resp.hovered(), motion::FAST);
    if hov > 0.01 {
        ui.painter().rect_filled(
            rect.expand2(Vec2::new(6.0, 0.0)),
            CornerRadius::same(6),
            t::HOVER_WASH.gamma_multiply(hov),
        );
    }
    let lab_w = 46.0;
    ui.painter().text(
        egui::pos2(rect.left(), rect.center().y),
        Align2::LEFT_CENTER,
        label,
        font(size::MICRO),
        t::INK_3,
    );
    let copy_w = 34.0;
    let avail = full - lab_w - copy_w;
    let mut job = LayoutJob::single_section(
        path.to_owned(),
        TextFormat {
            font_id: mono(size::MICRO),
            color: Color32::PLACEHOLDER,
            ..Default::default()
        },
    );
    job.wrap = TextWrapping::truncate_at_width(avail.max(40.0));
    let g = ui.painter().layout_job(job);
    let gh = g.size().y;
    ui.painter().galley(
        egui::pos2(rect.left() + lab_w, rect.center().y - gh * 0.5),
        g,
        t::INK_2,
    );
    ui.painter().text(
        egui::pos2(rect.right(), rect.center().y),
        Align2::RIGHT_CENTER,
        "复制",
        font(size::MICRO),
        t::mix(Color32::TRANSPARENT, t::ACCENT, hov),
    );
    if resp.clicked() {
        ui.ctx().copy_text(path.to_owned());
    }
    resp.on_hover_text(RichText::new(path).size(size::SMALL).color(t::INK_2));
}

/// Ranked bar row with an animated fill. Used by both rank columns.
pub fn bar_row(ui: &mut Ui, ordinal: usize, name: &str, value: &str, frac: f32, color: Color32) {
    let full = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(full, 40.0), Sense::hover());
    let hov = ui
        .ctx()
        .animate_bool_with_time(resp.id, resp.hovered(), motion::FAST);
    if hov > 0.01 {
        ui.painter().rect_filled(
            rect.expand2(Vec2::new(6.0, 1.0)),
            CornerRadius::same(6),
            t::HOVER_WASH.gamma_multiply(hov),
        );
    }

    let ord_w = 20.0;
    let val_w = text_w(ui, value, size::BODY) + 6.0;
    let top = rect.top() + 2.0;
    ui.painter().text(
        egui::pos2(rect.left() + ord_w - 6.0, top + 8.0),
        Align2::RIGHT_CENTER,
        format!("{ordinal}"),
        font(size::MICRO),
        t::INK_4,
    );
    let name_g = clipped(
        ui,
        name,
        size::BODY,
        (full - ord_w - val_w - 8.0).max(30.0),
        false,
    );
    let nh = name_g.size().y;
    ui.painter().galley(
        egui::pos2(rect.left() + ord_w, top + 8.0 - nh * 0.5),
        name_g,
        t::INK,
    );
    ui.painter().text(
        egui::pos2(rect.right(), top + 8.0),
        Align2::RIGHT_CENTER,
        value,
        font(size::BODY),
        color,
    );

    // Track + animated fill.
    let track = Rect::from_min_size(
        egui::pos2(rect.left() + ord_w, rect.bottom() - 12.0),
        Vec2::new((full - ord_w).max(10.0), 5.0),
    );
    ui.painter()
        .rect_filled(track, CornerRadius::same(3), t::SUNKEN);
    let target = frac.clamp(0.0, 1.0);
    let a = ui
        .ctx()
        .animate_value_with_time(resp.id.with("f"), target, motion::SLOW);
    let fill = Rect::from_min_size(
        track.min,
        Vec2::new((track.width() * a).max(3.0), track.height()),
    );
    ui.painter().rect_filled(
        fill,
        CornerRadius::same(3),
        t::mix(color.gamma_multiply(0.75), color, hov),
    );
    if (a - target).abs() > 0.001 {
        ui.ctx().request_repaint();
    }
}

/// Centred placeholder for empty tables and offline states.
pub fn empty_state(ui: &mut Ui, title: &str, hint_text: &str, height: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), height), Sense::hover());
    let c = rect.center();
    let p = ui.painter();
    // A dashed ring reads as "nothing here yet" without shipping an icon set.
    for i in 0..14 {
        let a0 = i as f32 / 14.0 * std::f32::consts::TAU;
        let a1 = a0 + 0.13;
        let r = 15.0;
        p.line_segment(
            [
                egui::pos2(c.x + r * a0.cos(), c.y - 20.0 + r * a0.sin()),
                egui::pos2(c.x + r * a1.cos(), c.y - 20.0 + r * a1.sin()),
            ],
            Stroke::new(1.3, t::HAIRLINE_STRONG),
        );
    }
    p.text(
        egui::pos2(c.x, c.y + 8.0),
        Align2::CENTER_CENTER,
        title,
        font(size::BODY),
        t::INK_2,
    );
    if !hint_text.is_empty() {
        p.text(
            egui::pos2(c.x, c.y + 26.0),
            Align2::CENTER_CENTER,
            hint_text,
            font(size::MICRO),
            t::INK_3,
        );
    }
}
