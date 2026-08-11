//! ACDF design system — one source of truth for color, type, spacing, motion.
//!
//! The palette is a light, low-chroma "instrument panel": a cool paper canvas,
//! pure-white cards, hairline dividers, and exactly one brand hue. Data colors
//! stay semantic (write = red, read = blue) so a chart legend is never needed
//! twice.

use eframe::egui::epaint::Shadow;
use eframe::egui::{self, Color32, CornerRadius, Margin, Stroke, Vec2};

// ── surfaces ────────────────────────────────────────────────────────────────
pub const CANVAS: Color32 = Color32::from_rgb(246, 247, 250);
pub const SURFACE: Color32 = Color32::from_rgb(255, 255, 255);
/// Nested wells: search fields, log panes, chart plot areas.
pub const SUNKEN: Color32 = Color32::from_rgb(247, 248, 251);
pub const HOVER_WASH: Color32 = Color32::from_rgb(242, 244, 248);
pub const PRESS_WASH: Color32 = Color32::from_rgb(234, 237, 243);
pub const HAIRLINE: Color32 = Color32::from_rgb(231, 233, 238);
pub const HAIRLINE_STRONG: Color32 = Color32::from_rgb(214, 218, 225);

// ── ink ─────────────────────────────────────────────────────────────────────
/// Primary text.
pub const INK: Color32 = Color32::from_rgb(19, 21, 26);
/// Secondary text — values inside dense grids.
pub const INK_2: Color32 = Color32::from_rgb(72, 78, 89);
/// Labels, captions, units.
pub const INK_3: Color32 = Color32::from_rgb(133, 140, 152);
/// Ordinals, disabled, placeholder.
pub const INK_4: Color32 = Color32::from_rgb(177, 183, 193);

// ── brand ───────────────────────────────────────────────────────────────────
pub const ACCENT: Color32 = Color32::from_rgb(43, 90, 224);
pub const ACCENT_DEEP: Color32 = Color32::from_rgb(30, 70, 195);
pub const ACCENT_WASH: Color32 = Color32::from_rgb(237, 242, 255);

// ── semantic ────────────────────────────────────────────────────────────────
pub const WRITE: Color32 = Color32::from_rgb(223, 62, 68);
pub const READ: Color32 = Color32::from_rgb(43, 90, 224);
pub const WARN: Color32 = Color32::from_rgb(193, 122, 8);
pub const OK: Color32 = Color32::from_rgb(20, 145, 84);
pub const DANGER: Color32 = Color32::from_rgb(206, 44, 50);

/// Multi-series chart palette — six hues that stay legible at 2 px stroke.
pub const SERIES: [Color32; 6] = [
    Color32::from_rgb(43, 90, 224),  // blue
    Color32::from_rgb(223, 62, 68),  // red
    Color32::from_rgb(193, 122, 8),  // amber
    Color32::from_rgb(20, 145, 84),  // green
    Color32::from_rgb(133, 79, 224), // violet
    Color32::from_rgb(10, 150, 168), // teal
];

/// Text sizes. CJK glyphs need a slightly larger floor than latin, so the
/// smallest step is 11 rather than the 10 a latin-only UI could use.
pub mod size {
    pub const KPI: f32 = 25.0;
    pub const TITLE: f32 = 15.0;
    pub const SECTION: f32 = 13.0;
    pub const BODY: f32 = 12.5;
    pub const SMALL: f32 = 11.5;
    pub const MICRO: f32 = 11.0;
}

/// Animation durations, in seconds.
pub mod motion {
    /// Hover / press feedback — must feel instantaneous.
    pub const FAST: f32 = 0.10;
    /// Selection, toggles, indicators.
    pub const BASE: f32 = 0.18;
    /// Counters, bars, page transitions.
    pub const SLOW: f32 = 0.30;
}

pub const RADIUS_CARD: u8 = 12;
pub const RADIUS_CTRL: u8 = 8;
pub const RADIUS_PILL: u8 = 999;

/// Card elevation. Two stacked shadows read as "floating paper" instead of the
/// single hard blur that makes flat UIs look cheap.
pub fn card_shadow() -> Shadow {
    Shadow {
        offset: [0, 1],
        blur: 3,
        spread: 0,
        color: Color32::from_black_alpha(10),
    }
}

pub fn popover_shadow() -> Shadow {
    Shadow {
        offset: [0, 8],
        blur: 28,
        spread: 0,
        color: Color32::from_black_alpha(38),
    }
}

/// Blend `a` → `b` in gamma space; `t` is clamped.
pub fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    a.lerp_to_gamma(b, t.clamp(0.0, 1.0))
}

/// A translucent tint of `c` suitable for badge/callout backgrounds on white.
pub fn wash(c: Color32, strength: f32) -> Color32 {
    mix(SURFACE, c, strength)
}

pub fn series_color(i: usize) -> Color32 {
    SERIES[i % SERIES.len()]
}

/// Load a CJK-capable system font; ACDF ships no font asset of its own.
pub fn setup_fonts(ctx: &egui::Context) {
    let paths = [
        r"C:\Windows\Fonts\msyh.ttc",
        r"C:\Windows\Fonts\simhei.ttf",
        r"C:\Windows\Fonts\simsun.ttc",
    ];
    let Some(p) = paths.iter().find(|p| std::path::Path::new(p).is_file()) else {
        return;
    };
    let Ok(bytes) = std::fs::read(p) else {
        return;
    };
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert(
        "cjk".into(),
        std::sync::Arc::new(egui::FontData::from_owned(bytes)),
    );
    for fam in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
        fonts
            .families
            .entry(fam)
            .or_default()
            .insert(0, "cjk".into());
    }
    ctx.set_fonts(fonts);
}

pub fn apply_theme(ctx: &egui::Context) {
    use egui::{FontFamily, FontId, TextStyle};

    let mut st = (*ctx.style()).clone();

    st.text_styles = [
        (TextStyle::Heading, FontId::new(size::TITLE, FontFamily::Proportional)),
        (TextStyle::Body, FontId::new(size::BODY, FontFamily::Proportional)),
        (TextStyle::Button, FontId::new(size::BODY, FontFamily::Proportional)),
        (TextStyle::Small, FontId::new(size::MICRO, FontFamily::Proportional)),
        (TextStyle::Monospace, FontId::new(size::SMALL, FontFamily::Monospace)),
    ]
    .into();

    let v = &mut st.visuals;
    v.dark_mode = false;
    v.panel_fill = CANVAS;
    v.window_fill = SURFACE;
    v.window_stroke = Stroke::new(1.0, HAIRLINE);
    v.window_corner_radius = CornerRadius::same(RADIUS_CARD);
    v.window_shadow = popover_shadow();
    v.popup_shadow = popover_shadow();
    v.menu_corner_radius = CornerRadius::same(RADIUS_CTRL);
    v.extreme_bg_color = SUNKEN;
    v.faint_bg_color = Color32::from_rgb(250, 251, 253);
    v.selection.bg_fill = mix(SURFACE, ACCENT, 0.18);
    v.selection.stroke = Stroke::new(1.0, ACCENT);
    v.hyperlink_color = ACCENT;
    v.striped = true;
    v.indent_has_left_vline = false;
    v.slider_trailing_fill = true;
    v.handle_shape = egui::style::HandleShape::Circle;
    v.text_cursor.stroke = Stroke::new(1.5, ACCENT);

    let w = &mut v.widgets;
    w.noninteractive.bg_fill = SURFACE;
    w.noninteractive.weak_bg_fill = SURFACE;
    w.noninteractive.bg_stroke = Stroke::new(1.0, HAIRLINE);
    w.noninteractive.fg_stroke = Stroke::new(1.0, INK);
    w.noninteractive.corner_radius = CornerRadius::same(RADIUS_CTRL);

    w.inactive.bg_fill = SURFACE;
    w.inactive.weak_bg_fill = SURFACE;
    w.inactive.bg_stroke = Stroke::new(1.0, HAIRLINE);
    w.inactive.fg_stroke = Stroke::new(1.0, INK_2);
    w.inactive.corner_radius = CornerRadius::same(RADIUS_CTRL);

    w.hovered.bg_fill = HOVER_WASH;
    w.hovered.weak_bg_fill = HOVER_WASH;
    w.hovered.bg_stroke = Stroke::new(1.0, HAIRLINE_STRONG);
    w.hovered.fg_stroke = Stroke::new(1.0, INK);
    w.hovered.corner_radius = CornerRadius::same(RADIUS_CTRL);
    w.hovered.expansion = 0.0;

    w.active.bg_fill = PRESS_WASH;
    w.active.weak_bg_fill = PRESS_WASH;
    w.active.bg_stroke = Stroke::new(1.0, HAIRLINE_STRONG);
    w.active.fg_stroke = Stroke::new(1.0, INK);
    w.active.corner_radius = CornerRadius::same(RADIUS_CTRL);
    w.active.expansion = 0.0;

    w.open.bg_fill = HOVER_WASH;
    w.open.weak_bg_fill = HOVER_WASH;
    w.open.bg_stroke = Stroke::new(1.0, HAIRLINE_STRONG);
    w.open.corner_radius = CornerRadius::same(RADIUS_CTRL);

    st.spacing.item_spacing = Vec2::new(10.0, 8.0);
    st.spacing.button_padding = Vec2::new(12.0, 6.0);
    st.spacing.window_margin = Margin::same(16);
    st.spacing.menu_margin = Margin::same(6);
    st.spacing.interact_size = Vec2::new(40.0, 22.0);
    st.spacing.slider_rail_height = 4.0;
    st.spacing.tooltip_width = 320.0;

    st.animation_time = motion::BASE;

    ctx.set_style(st);
}
