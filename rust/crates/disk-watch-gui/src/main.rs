//! ACDF GUI — light, minimal, clean monitoring UI.
#![cfg_attr(windows, windows_subsystem = "windows")]

use disk_watch_core::{
    codex_is_shielded, codex_list_candidates, codex_list_shielded, codex_restore_latest,
    codex_shield, Config, RankSnapshot, Request, Response, StatusSnapshot, APP_FULL_NAME,
    APP_NAME, IPC_ADDR,
};
use eframe::egui::{self, Color32, CornerRadius, Frame, Margin, RichText, Stroke, Vec2};
use egui_plot::{Line, Plot, PlotBounds, PlotPoint, PlotPoints};
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// Visible sliding window (seconds). Older samples are dropped — no axis squeeze.
const WINDOW_SEC: f64 = 180.0;
const HIST: usize = 200; // slightly > window for edge samples
const TOP_N: usize = 5;
const RANK_N: usize = 15;

// Light palette — clean commercial tools (Linear / Vercel-ish)
const BG: Color32 = Color32::from_rgb(250, 250, 251);
const SURFACE: Color32 = Color32::WHITE;
const BORDER: Color32 = Color32::from_rgb(228, 228, 231);
const TEXT: Color32 = Color32::from_rgb(24, 24, 27);
const MUTED: Color32 = Color32::from_rgb(113, 113, 122);
const ACCENT: Color32 = Color32::from_rgb(37, 99, 235);
const RED: Color32 = Color32::from_rgb(220, 38, 38);
const BLUE: Color32 = Color32::from_rgb(37, 99, 235);
const AMBER: Color32 = Color32::from_rgb(217, 119, 6);
const GREEN: Color32 = Color32::from_rgb(22, 163, 74);
const PURPLE: Color32 = Color32::from_rgb(147, 51, 234);
const CYAN: Color32 = Color32::from_rgb(8, 145, 178);

fn rpc(req: Request) -> Result<Response, String> {
    let mut s = TcpStream::connect_timeout(
        &IPC_ADDR
            .parse::<std::net::SocketAddr>()
            .map_err(|e| e.to_string())?,
        Duration::from_millis(600),
    )
    .map_err(|e| format!("offline: {e}"))?;
    let _ = s.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = s.set_write_timeout(Some(Duration::from_secs(2)));
    writeln!(
        s,
        "{}",
        serde_json::to_string(&req).map_err(|e| e.to_string())?
    )
    .map_err(|e| e.to_string())?;
    let mut line = String::new();
    BufReader::new(s)
        .read_line(&mut line)
        .map_err(|e| e.to_string())?;
    serde_json::from_str(line.trim()).map_err(|e| e.to_string())
}

fn find_daemon() -> Option<PathBuf> {
    let mut v = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            v.push(d.join("acdf-daemon.exe"));
            v.push(d.join("disk-watch-daemon.exe")); // legacy build name
        }
    }
    let m = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    for name in ["acdf-daemon.exe", "disk-watch-daemon.exe"] {
        v.push(m.join("../../target/release").join(name));
        v.push(m.join("../../target/debug").join(name));
    }
    v.into_iter().find(|p| p.is_file())
}

fn human_alert(raw: &str) -> (String, String) {
    let kind = if raw.contains("WRITE") {
        "写盘"
    } else if raw.contains("READ") {
        "扫盘"
    } else {
        "告警"
    };
    let w = num_after(raw, "w=");
    let r = num_after(raw, "r=");
    let iops = num_after(raw, "iops=");
    let dur = int_after(raw, "dur=");
    let mut parts = vec![kind.to_string()];
    if let Some(x) = w {
        parts.push(format!("写 {x:.1} MB/s"));
    }
    if let Some(x) = r {
        parts.push(format!("读 {x:.1} MB/s"));
    }
    if let Some(x) = iops {
        if x > 0.0 {
            parts.push(format!("IOPS {x:.0}"));
        }
    }
    if let Some(d) = dur {
        parts.push(format!("持续 {d}s"));
    }
    let head = parts.join(" · ");
    let detail = raw
        .split("top=")
        .nth(1)
        .map(|s| {
            s.split(',')
                .map(str::trim)
                .filter(|x| !x.is_empty())
                .collect::<Vec<_>>()
                .join("\n")
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "—".into());
    (head, detail)
}

fn num_after(s: &str, k: &str) -> Option<f64> {
    let i = s.find(k)?;
    s[i + k.len()..]
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect::<String>()
        .parse()
        .ok()
}
fn int_after(s: &str, k: &str) -> Option<u32> {
    let i = s.find(k)?;
    s[i + k.len()..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect::<String>()
        .parse()
        .ok()
}

#[derive(Clone)]
struct Sample {
    /// Unix seconds (wall clock) for real time axis
    t_unix: f64,
    write_mb: f64,
    read_mb: f64,
    tops_w: HashMap<String, f64>,
    tops_r: HashMap<String, f64>,
}

struct AlertRow {
    head: String,
    detail: String,
    raw: String,
    at: Instant,
}

#[derive(PartialEq, Clone, Copy)]
enum Tab {
    Monitor,
    Rank,
    Whitelist,
    Codex,
    Settings,
    About,
}

struct App {
    status: Option<StatusSnapshot>,
    err: Option<String>,
    last_poll: Instant,
    tab: Tab,
    wl_input: String,
    note: String,
    codex_files: Vec<PathBuf>,
    ask_shield: bool,
    ask_restore: bool,
    ask_deploy_protect: bool,
    ask_undeploy_protect: bool,
    deploy_busy: bool,
    codex_note: String,
    child: Option<Child>,
    cfg: Config,
    /// Editable copy for Settings tab
    settings: Config,
    settings_dirty: bool,
    settings_note: String,
    hist: VecDeque<Sample>,
    series_w: Vec<String>,
    series_r: Vec<String>,
    alerts: VecDeque<AlertRow>,
    last_raw: Option<String>,
    /// Chart-session local peaks (for series pick only)
    last_sample_t: Option<f64>,
    /// Persistent rank from daemon (`%LOCALAPPDATA%\ACDF\rank.json`)
    rank: RankSnapshot,
    last_rank_poll: Instant,
}

impl Default for App {
    fn default() -> Self {
        let cfg = Config::load().unwrap_or_default();
        let _ = cfg.ensure_dirs();
        Self {
            status: None,
            err: None,
            last_poll: Instant::now() - Duration::from_secs(5),
            tab: Tab::Monitor,
            wl_input: String::new(),
            note: String::new(),
            codex_files: codex_list_candidates(&cfg.codex_home),
            ask_shield: false,
            ask_restore: false,
            ask_deploy_protect: false,
            ask_undeploy_protect: false,
            deploy_busy: false,
            codex_note: String::new(),
            child: None,
            settings: cfg.clone(),
            settings_dirty: false,
            settings_note: String::new(),
            cfg,
            hist: VecDeque::with_capacity(HIST + 2),
            series_w: Vec::new(),
            series_r: Vec::new(),
            alerts: VecDeque::new(),
            last_raw: None,
            last_sample_t: None,
            rank: RankSnapshot::default(),
            last_rank_poll: Instant::now() - Duration::from_secs(30),
        }
    }
}

fn fmt_clock(unix: f64) -> String {
    let secs = unix.floor() as i64;
    chrono::DateTime::from_timestamp(secs, 0)
        .map(|dt| {
            dt.with_timezone(&chrono::Local)
                .format("%H:%M:%S")
                .to_string()
        })
        .unwrap_or_else(|| format!("{secs}"))
}

fn fmt_mb(v: f64) -> String {
    if v >= 1024.0 {
        format!("{:.2} GB", v / 1024.0)
    } else if v >= 100.0 {
        format!("{v:.0} MB")
    } else if v >= 10.0 {
        format!("{v:.1} MB")
    } else {
        format!("{v:.2} MB")
    }
}

impl App {
    fn push(&mut self, s: &StatusSnapshot) {
        let t_unix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        let write_mb = s.write_bps / (1024.0 * 1024.0);
        let read_mb = s.read_bps / (1024.0 * 1024.0);
        self.last_sample_t = Some(t_unix);

        let mut tops_w = HashMap::new();
        let mut tops_r = HashMap::new();
        for p in s.top_writers.iter().take(TOP_N) {
            tops_w.insert(p.name.clone(), p.write_mb_s);
        }
        let readers = if s.top_readers.is_empty() {
            s.top_writers.clone()
        } else {
            s.top_readers.clone()
        };
        for p in readers.iter().take(TOP_N) {
            tops_r.insert(p.name.clone(), p.read_mb_s);
        }
        self.hist.push_back(Sample {
            t_unix,
            write_mb,
            read_mb,
            tops_w,
            tops_r,
        });
        // Drop anything older than the sliding window (lazy keep)
        let cut = t_unix - WINDOW_SEC;
        while self
            .hist
            .front()
            .map(|p| p.t_unix < cut)
            .unwrap_or(false)
        {
            self.hist.pop_front();
        }
        while self.hist.len() > HIST {
            self.hist.pop_front();
        }
        self.rerank_series();

        if let Some(raw) = &s.last_alert {
            if self.last_raw.as_ref() != Some(raw) {
                let (head, detail) = human_alert(raw);
                self.alerts.push_front(AlertRow {
                    head,
                    detail,
                    raw: raw.clone(),
                    at: Instant::now(),
                });
                while self.alerts.len() > 12 {
                    self.alerts.pop_back();
                }
                self.last_raw = Some(raw.clone());
            }
        }
    }

    fn rerank_series(&mut self) {
        let mut peak_w: HashMap<String, f64> = HashMap::new();
        let mut peak_r: HashMap<String, f64> = HashMap::new();
        for p in &self.hist {
            for (n, v) in &p.tops_w {
                *peak_w.entry(n.clone()).or_insert(0.0) =
                    peak_w.get(n).copied().unwrap_or(0.0).max(*v);
            }
            for (n, v) in &p.tops_r {
                *peak_r.entry(n.clone()).or_insert(0.0) =
                    peak_r.get(n).copied().unwrap_or(0.0).max(*v);
            }
        }
        let mut vw: Vec<_> = peak_w.into_iter().collect();
        vw.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        self.series_w = vw.into_iter().take(TOP_N).map(|(n, _)| n).collect();
        let mut vr: Vec<_> = peak_r.into_iter().collect();
        vr.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        self.series_r = vr.into_iter().take(TOP_N).map(|(n, _)| n).collect();
    }

    fn poll(&mut self) {
        // Match daemon cadence (default 500ms) so UI isn't the bottleneck
        let period = Duration::from_millis(self.cfg.sample_period_ms().max(200));
        if self.last_poll.elapsed() < period {
            return;
        }
        self.last_poll = Instant::now();
        match rpc(Request::Status) {
            Ok(r) if r.ok => {
                if let Some(s) = r.status {
                    self.push(&s);
                    self.status = Some(s);
                }
                self.err = None;
            }
            Ok(r) => {
                self.err = r.error;
                self.status = None;
            }
            Err(e) => {
                self.err = Some(e);
                self.status = None;
            }
        }
        // Rank is heavier / changes slowly — every 3s
        if self.last_rank_poll.elapsed() >= Duration::from_secs(3) {
            self.last_rank_poll = Instant::now();
            if let Ok(r) = rpc(Request::Rank) {
                if r.ok {
                    if let Some(rank) = r.rank {
                        self.rank = rank;
                    }
                }
            }
        }
    }

    fn start_daemon(&mut self) {
        if rpc(Request::Ping).is_ok() {
            self.note = "监控已在运行".into();
            return;
        }
        let Some(exe) = find_daemon() else {
            self.note = "未找到 acdf-daemon.exe".into();
            return;
        };
        match Command::new(&exe)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(c) => {
                self.child = Some(c);
                self.note = "已启动".into();
                std::thread::sleep(Duration::from_millis(350));
                self.last_poll = Instant::now() - Duration::from_secs(5);
            }
            Err(e) => self.note = format!("启动失败: {e}"),
        }
    }

}

fn setup_fonts(ctx: &egui::Context) {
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

fn apply_theme(ctx: &egui::Context) {
    let mut st = (*ctx.style()).clone();
    st.visuals.dark_mode = false;
    st.visuals.panel_fill = BG;
    st.visuals.window_fill = SURFACE;
    st.visuals.extreme_bg_color = Color32::from_rgb(244, 244, 245);
    st.visuals.faint_bg_color = Color32::from_rgb(244, 244, 245);
    st.visuals.widgets.noninteractive.bg_fill = SURFACE;
    st.visuals.widgets.inactive.bg_fill = SURFACE;
    st.visuals.widgets.hovered.bg_fill = Color32::from_rgb(244, 244, 245);
    st.visuals.widgets.active.bg_fill = Color32::from_rgb(228, 228, 231);
    st.visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0, TEXT);
    st.visuals.widgets.inactive.fg_stroke = Stroke::new(1.0, TEXT);
    st.visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, BORDER);
    st.visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, BORDER);
    st.visuals.selection.bg_fill = ACCENT.linear_multiply(0.15);
    st.visuals.window_stroke = Stroke::new(1.0, BORDER);
    st.spacing.item_spacing = Vec2::new(10.0, 8.0);
    st.spacing.button_padding = Vec2::new(14.0, 6.0);
    ctx.set_style(st);
}

fn card() -> Frame {
    Frame::new()
        .fill(SURFACE)
        .stroke(Stroke::new(1.0, BORDER))
        .corner_radius(CornerRadius::same(10))
        .inner_margin(Margin::symmetric(16, 14))
}

fn btn(ui: &mut egui::Ui, t: &str) -> egui::Response {
    ui.add_sized(
        [96.0, 32.0],
        egui::Button::new(RichText::new(t).size(13.0)),
    )
}

fn btn_pri(ui: &mut egui::Ui, t: &str) -> egui::Response {
    ui.add_sized(
        [108.0, 32.0],
        egui::Button::new(RichText::new(t).size(13.0).color(Color32::WHITE)).fill(ACCENT),
    )
}

fn color_i(i: usize) -> Color32 {
    [BLUE, RED, AMBER, GREEN, PURPLE, CYAN][i % 6]
}

fn section_title(ui: &mut egui::Ui, title: &str, sub: &str) {
    ui.horizontal(|ui| {
        ui.label(RichText::new(title).size(13.0).strong().color(TEXT));
        if !sub.is_empty() {
            ui.label(RichText::new(sub).size(12.0).color(MUTED));
        }
    });
    ui.add_space(8.0);
}

/// One rank column: numbered rows + bar, no RTL overlay.
fn rank_list_card(
    ui: &mut egui::Ui,
    title: &str,
    sub: &str,
    rows: &[(String, f64)],
    max_v: f64,
    bar_color: Color32,
) {
    card().show(ui, |ui| {
        ui.set_min_width(ui.available_width());
        section_title(ui, title, sub);
        if rows.is_empty() {
            ui.label(RichText::new("暂无数据").color(MUTED));
            return;
        }
        for (i, (name, mb)) in rows.iter().enumerate() {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("{:>2}.", i + 1))
                        .size(12.0)
                        .color(MUTED),
                );
                // name takes remaining; value fixed on the right without RTL layout
                let val = fmt_mb(*mb);
                let val_w = 72.0_f32;
                let name_w = (ui.available_width() - val_w - 8.0).max(40.0);
                ui.add_sized(
                    [name_w, 18.0],
                    egui::Label::new(RichText::new(name).size(13.0).color(TEXT)).truncate(),
                );
                ui.add_sized(
                    [val_w, 18.0],
                    egui::Label::new(RichText::new(val).size(13.0).color(bar_color)),
                );
            });
            let track_w = ui.available_width().max(8.0);
            let frac = (*mb / max_v).clamp(0.0, 1.0) as f32;
            let (track, _) =
                ui.allocate_exact_size(Vec2::new(track_w, 5.0), egui::Sense::hover());
            ui.painter()
                .rect_filled(track, 2.0, Color32::from_rgb(244, 244, 245));
            let fill = egui::Rect::from_min_size(
                track.min,
                Vec2::new((track.width() * frac).max(2.0), track.height()),
            );
            ui.painter()
                .rect_filled(fill, 2.0, bar_color.linear_multiply(0.65));
            ui.add_space(8.0);
        }
    });
}

/// Legend drawn *above* the plot so it never covers curves.
fn legend_row(ui: &mut egui::Ui, lines: &[(Color32, String, Vec<[f64; 2]>)]) {
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 14.0;
        for (color, name, _) in lines {
            ui.horizontal(|ui| {
                let (rect, _) = ui.allocate_exact_size(Vec2::new(14.0, 3.0), egui::Sense::hover());
                ui.painter()
                    .rect_filled(rect, 1.0, *color);
                ui.label(RichText::new(name).size(12.0).color(MUTED));
            });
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

/// Sliding window: grows from first sample, then scrolls left after WINDOW_SEC.
/// X never starts before real data (no pre-start blank). Only visible points drawn.
fn plot_time(
    ui: &mut egui::Ui,
    id: &str,
    height: f32,
    lines: Vec<(Color32, String, Vec<[f64; 2]>)>,
    y_name: &str,
) {
    legend_row(ui, &lines);
    ui.add_space(4.0);

    let mut data_min = f64::INFINITY;
    let mut data_max = f64::NEG_INFINITY;
    for (_, _, pts) in &lines {
        for p in pts {
            data_min = data_min.min(p[0]);
            data_max = data_max.max(p[0]);
        }
    }
    let (t_min, t_max) = if data_min.is_finite() && data_max.is_finite() {
        // Never show time before first real sample; cap span at WINDOW_SEC
        let t_max = data_max;
        let t_min = data_min.max(t_max - WINDOW_SEC);
        (t_min, t_max)
    } else {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs_f64())
            .unwrap_or(0.0);
        (now, now + 1.0)
    };
    // Minimum span so a single point still has a valid axis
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
    y_hi = (y_hi * 1.12).max(0.5);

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

    // Keep full series for hover nearest-lookup; only draw visible slice.
    let lines_for_hover = lines.clone();

    let plot_resp = Plot::new(id)
        .height(height)
        .allow_zoom(false)
        .allow_drag(false)
        .allow_scroll(false)
        .allow_boxed_zoom(false)
        .allow_double_click_reset(false)
        .include_y(0.0)
        // X is fixed window (set below); Y auto-fits visible data only
        .auto_bounds([false, true])
        .show_x(false) // disable clipped in-plot hover text
        .show_y(false)
        .show_axes([true, true])
        .show_grid(true)
        .x_axis_label("时间")
        .y_axis_label(y_name)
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
                plot_ui.line(Line::new(pp).name(name).color(color).width(2.0));
            }
        });

    // Crosshair + markers; tooltip via Layer (not clipped by plot, survives response lifecycle)
    if plot_resp.response.hovered() {
        if let Some(ptr) = plot_resp.response.hover_pos() {
            let pt = plot_resp.transform.value_from_position(ptr);
            let frame = *plot_resp.transform.frame();
            let painter = ui.painter().with_clip_rect(frame);

            painter.vline(
                ptr.x,
                frame.y_range(),
                Stroke::new(1.25, Color32::from_rgba_unmultiplied(37, 99, 235, 180)),
            );

            let mut rows: Vec<(Color32, String, f64)> = Vec::new();
            for (color, name, pts) in &lines_for_hover {
                if let Some((_sx, y)) = nearest_sample(pts, pt.x) {
                    let sp = plot_resp
                        .transform
                        .position_from_point(&PlotPoint::new(pt.x, y));
                    let mx = ptr.x;
                    let my = sp.y.clamp(frame.top() + 2.0, frame.bottom() - 2.0);
                    painter.circle_filled(
                        egui::pos2(mx, my),
                        3.5,
                        Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 230),
                    );
                    painter.circle_stroke(egui::pos2(mx, my), 3.5, Stroke::new(1.0, SURFACE));
                    rows.push((*color, name.clone(), y));
                }
            }

            let time_s = fmt_clock(pt.x);
            let tip_id = egui::Id::new(("plot_tip", id));
            egui::show_tooltip_at_pointer(ui.ctx(), ui.layer_id(), tip_id, |ui| {
                ui.set_max_width(240.0);
                ui.label(RichText::new(format!("时间  {time_s}")).size(12.0).strong());
                if rows.is_empty() {
                    ui.label(
                        RichText::new(format!("速度  {:.2} MB/s", pt.y.max(0.0)))
                            .size(12.0)
                            .color(MUTED),
                    );
                } else {
                    for (c, name, y) in &rows {
                        ui.horizontal(|ui| {
                            let (r, _) =
                                ui.allocate_exact_size(Vec2::new(10.0, 3.0), egui::Sense::hover());
                            ui.painter().rect_filled(r, 1.0, *c);
                            ui.label(
                                RichText::new(format!("{name}  {y:.2} MB/s"))
                                    .size(12.0)
                                    .color(TEXT),
                            );
                        });
                    }
                }
            });
            // Keep repainting while hovering so line + tip track the pointer
            ui.ctx().request_repaint();
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        let before = self.hist.len();
        self.poll();
        let repaint = Duration::from_millis(self.cfg.sample_period_ms().max(200));
        ctx.request_repaint_after(repaint);
        if self.hist.len() != before {
            ctx.request_repaint();
        }

        egui::TopBottomPanel::top("nav")
            .exact_height(52.0)
            .frame(
                Frame::new()
                    .fill(SURFACE)
                    .stroke(Stroke::new(1.0, BORDER))
                    .inner_margin(Margin::symmetric(16, 0)),
            )
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.label(RichText::new(APP_NAME).size(16.0).strong().color(TEXT));
                    ui.add_space(6.0);
                    ui.label(RichText::new(APP_FULL_NAME).size(12.0).color(MUTED));
                    ui.add_space(20.0);
                    for (t, lab) in [
                        (Tab::Monitor, "监控"),
                        (Tab::Rank, "排行"),
                        (Tab::Whitelist, "白名单"),
                        (Tab::Codex, "Codex"),
                        (Tab::Settings, "设置"),
                        (Tab::About, "关于"),
                    ] {
                        let sel = self.tab == t;
                        let label = if sel {
                            RichText::new(lab).size(13.0).strong().color(ACCENT)
                        } else {
                            RichText::new(lab).size(13.0).color(MUTED)
                        };
                        if ui.add(egui::SelectableLabel::new(sel, label)).clicked() {
                            if t == Tab::Settings && self.tab != Tab::Settings {
                                self.load_settings_from_daemon();
                            }
                            self.tab = t;
                        }
                        ui.add_space(12.0);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let (c, t) = if self.status.is_some() {
                            (GREEN, "在线")
                        } else {
                            (MUTED, "离线")
                        };
                        ui.label(RichText::new(t).size(12.0).color(c));
                        ui.colored_label(c, "●");
                        if !self.note.is_empty() {
                            ui.add_space(8.0);
                            ui.label(RichText::new(&self.note).size(12.0).color(MUTED));
                        }
                    });
                });
            });

        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(BG)
                    .inner_margin(Margin::symmetric(16, 12)),
            )
            .show(ctx, |ui| {
                // Fill available space; scroll only if content taller than viewport
                egui::ScrollArea::vertical()
                    .id_salt("scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        // Critical: use full width of scroll area, never force wider min
                        let w = ui.available_width();
                        ui.set_max_width(w);
                        match self.tab {
                            Tab::Monitor => self.page_monitor(ui),
                            Tab::Rank => self.page_rank(ui),
                            Tab::Whitelist => self.page_wl(ui),
                            Tab::Codex => self.page_codex(ui),
                            Tab::Settings => self.page_settings(ui),
                            Tab::About => self.page_about(ui),
                        }
                        ui.add_space(12.0);
                    });
            });

        self.modals(ctx);
    }
}

impl App {
    fn page_monitor(&mut self, ui: &mut egui::Ui) {
        // Actions
        ui.horizontal(|ui| {
            if btn_pri(ui, "启动服务").clicked() {
                self.start_daemon();
            }
            ui.add_space(8.0);
            if btn(ui, "检测连接").clicked() {
                self.note = match rpc(Request::Ping) {
                    Ok(r) if r.ok => "连接正常".into(),
                    Ok(r) => r.error.unwrap_or_else(|| "失败".into()),
                    Err(e) => e,
                };
            }
            if let Some(s) = &self.status {
                ui.add_space(16.0);
                ui.label(
                    RichText::new(format!("已运行 {} 分钟", s.uptime_sec / 60))
                        .size(12.0)
                        .color(MUTED),
                );
            }
            if let Some(e) = &self.err {
                ui.add_space(12.0);
                ui.label(RichText::new(e).size(12.0).color(RED));
            }
        });
        ui.add_space(16.0);

        if self.status.is_none() {
            card().show(ui, |ui| {
                ui.set_min_height(120.0);
                ui.vertical_centered(|ui| {
                    ui.add_space(36.0);
                    ui.label(RichText::new("监控服务未连接").size(15.0).color(TEXT));
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new("点击「启动服务」开始采集")
                            .size(13.0)
                            .color(MUTED),
                    );
                });
            });
            return;
        }

        let s = self.status.clone().unwrap();

        // KPI — equal columns, full width
        ui.columns(4, |cols| {
            let vals = [
                (
                    "写盘",
                    format!("{:.2}", s.write_bps / (1024.0 * 1024.0)),
                    "MB/s",
                    RED,
                ),
                (
                    "读盘",
                    format!("{:.2}", s.read_bps / (1024.0 * 1024.0)),
                    "MB/s",
                    BLUE,
                ),
                ("写 IOPS", format!("{:.0}", s.write_iops), "次/秒", AMBER),
                (
                    "今日告警",
                    format!("{} / {}", s.alert_write_today, s.alert_read_today),
                    "写 / 读",
                    PURPLE,
                ),
            ];
            for (i, (lab, val, unit, c)) in vals.into_iter().enumerate() {
                cols[i].push_id(i, |ui| {
                    card().show(ui, |ui| {
                        ui.set_min_height(52.0);
                        ui.label(RichText::new(lab).size(12.0).color(MUTED));
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(val).size(20.0).strong().color(c));
                            ui.label(RichText::new(unit).size(12.0).color(MUTED));
                        });
                    });
                });
            }
        });

        ui.add_space(12.0);
        let chart_h = (ui.available_height() * 0.20).clamp(130.0, 200.0);

        card().show(ui, |ui| {
            section_title(
                ui,
                "磁盘吞吐",
                &format!("从启动起最多 {} 秒 · 满窗后左滚", WINDOW_SEC as u32),
            );
            let w_line: Vec<[f64; 2]> = self
                .hist
                .iter()
                .map(|p| [p.t_unix, p.write_mb])
                .collect();
            let r_line: Vec<[f64; 2]> = self.hist.iter().map(|p| [p.t_unix, p.read_mb]).collect();
            plot_time(
                ui,
                "disk",
                chart_h,
                vec![
                    (RED, "写盘".into(), w_line),
                    (BLUE, "读盘".into(), r_line),
                ],
                "MB/s",
            );
        });

        ui.add_space(12.0);

        card().show(ui, |ui| {
            section_title(ui, "进程写盘", "Top 写盘 · 固定时间窗");
            let lines: Vec<_> = self
                .series_w
                .iter()
                .enumerate()
                .map(|(i, name)| {
                    let pts: Vec<[f64; 2]> = self
                        .hist
                        .iter()
                        .map(|p| [p.t_unix, *p.tops_w.get(name).unwrap_or(&0.0)])
                        .collect();
                    (color_i(i), name.clone(), pts)
                })
                .collect();
            if lines.is_empty() || lines.iter().all(|(_, _, p)| p.len() < 2) {
                ui.label(RichText::new("采集中…").color(MUTED));
            } else {
                plot_time(ui, "pw", chart_h, lines, "MB/s");
            }
        });

        ui.add_space(12.0);

        card().show(ui, |ui| {
            section_title(ui, "进程读盘", "Top 读盘 · 固定时间窗");
            let names = if self.series_r.is_empty() {
                self.series_w.clone()
            } else {
                self.series_r.clone()
            };
            let lines: Vec<_> = names
                .iter()
                .enumerate()
                .map(|(i, name)| {
                    let pts: Vec<[f64; 2]> = self
                        .hist
                        .iter()
                        .map(|p| [p.t_unix, *p.tops_r.get(name).unwrap_or(&0.0)])
                        .collect();
                    (color_i(i + 2), name.clone(), pts)
                })
                .collect();
            if lines.iter().all(|(_, _, p)| p.len() < 2) {
                ui.label(RichText::new("采集中…").color(MUTED));
            } else {
                plot_time(ui, "pr", chart_h, lines, "MB/s");
            }
        });

        ui.add_space(12.0);
        // Side-by-side, each half fills the row
        let full = ui.available_width();
        let gap = 12.0;
        let half = ((full - gap) * 0.5).max(240.0);
        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(
                Vec2::new(half, 0.0),
                egui::Layout::top_down(egui::Align::Min).with_cross_justify(true),
                |ui| {
                    ui.set_min_width(half);
                    ui.set_max_width(half);
                    self.panel_procs(ui, &s);
                },
            );
            ui.add_space(gap);
            ui.allocate_ui_with_layout(
                Vec2::new(half, 0.0),
                egui::Layout::top_down(egui::Align::Min).with_cross_justify(true),
                |ui| {
                    ui.set_min_width(half);
                    ui.set_max_width(half);
                    self.panel_alerts(ui);
                },
            );
        });
    }

    fn panel_procs(&self, ui: &mut egui::Ui, s: &StatusSnapshot) {
        card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            section_title(ui, "当前进程", "");
            egui::Grid::new("proc")
                .num_columns(4)
                .spacing([10.0, 6.0])
                .striped(true)
                .min_col_width(40.0)
                .show(ui, |ui| {
                    for h in ["进程", "PID", "写", "读"] {
                        ui.label(RichText::new(h).size(11.0).color(MUTED));
                    }
                    ui.end_row();
                    for t in &s.top_writers {
                        ui.label(RichText::new(&t.name).size(13.0));
                        ui.label(
                            RichText::new(if t.pid > 0 {
                                t.pid.to_string()
                            } else {
                                "—".into()
                            })
                            .size(12.0)
                            .color(MUTED),
                        );
                        ui.label(
                            RichText::new(format!("{:.2}", t.write_mb_s))
                                .size(13.0)
                                .color(RED),
                        );
                        ui.label(
                            RichText::new(format!("{:.2}", t.read_mb_s))
                                .size(13.0)
                                .color(BLUE),
                        );
                        ui.end_row();
                    }
                    if s.top_writers.is_empty() {
                        ui.label(RichText::new("暂无数据").color(MUTED));
                        ui.end_row();
                    }
                });
        });
    }

    fn panel_alerts(&self, ui: &mut egui::Ui) {
        card().show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            section_title(ui, "最近告警", &format!("{} 条", self.alerts.len()));
            if self.alerts.is_empty() {
                ui.label(RichText::new("暂无告警").size(13.0).color(MUTED));
                return;
            }
            for a in self.alerts.iter().take(8) {
                let ago = a.at.elapsed().as_secs();
                let ago = if ago < 60 {
                    format!("{ago} 秒前")
                } else if ago < 3600 {
                    format!("{} 分钟前", ago / 60)
                } else {
                    format!("{} 小时前", ago / 3600)
                };
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new(&a.head).size(13.0).strong().color(TEXT));
                    ui.label(RichText::new(ago).size(11.0).color(MUTED));
                });
                // Detail wraps; full raw only on hover (half-width friendly)
                let detail = a.detail.replace('\n', " · ");
                ui.add(
                    egui::Label::new(RichText::new(&detail).size(12.0).color(MUTED))
                        .wrap()
                        .selectable(true),
                )
                .on_hover_text(&a.raw);
                ui.add_space(4.0);
                ui.separator();
                ui.add_space(4.0);
            }
        });
    }

    fn page_rank(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if btn(ui, "清零累计").clicked() {
                match rpc(Request::RankReset) {
                    Ok(r) if r.ok => {
                        self.rank = RankSnapshot::default();
                        self.note = "排行累计已清零（已写盘）".into();
                        self.last_rank_poll = Instant::now() - Duration::from_secs(30);
                    }
                    Ok(r) => self.note = r.error.unwrap_or_else(|| "清零失败".into()),
                    Err(e) => self.note = e,
                }
            }
            ui.add_space(8.0);
            if btn(ui, "刷新").clicked() {
                self.last_rank_poll = Instant::now() - Duration::from_secs(30);
            }
            ui.add_space(12.0);
            ui.label(
                RichText::new(
                    "物理盘累计 · 进程=按 Top 速率分摊物理盘份额（非 Process IO 原值）",
                )
                .size(12.0)
                .color(MUTED),
            );
        });
        ui.add_space(12.0);

        ui.columns(2, |cols| {
            cols[0].push_id("kpi_w", |ui| {
                card().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new("累计总写盘").size(12.0).color(MUTED));
                    ui.label(
                        RichText::new(fmt_mb(self.rank.disk_w_mb))
                            .size(22.0)
                            .strong()
                            .color(RED),
                    );
                });
            });
            cols[1].push_id("kpi_r", |ui| {
                card().show(ui, |ui| {
                    ui.set_width(ui.available_width());
                    ui.label(RichText::new("累计总读盘").size(12.0).color(MUTED));
                    ui.label(
                        RichText::new(fmt_mb(self.rank.disk_r_mb))
                            .size(22.0)
                            .strong()
                            .color(BLUE),
                    );
                });
            });
        });
        ui.add_space(12.0);

        let writers: Vec<(String, f64)> = self
            .rank
            .procs_w
            .iter()
            .take(RANK_N)
            .map(|e| (e.name.clone(), e.mb))
            .collect();
        let readers: Vec<(String, f64)> = self
            .rank
            .procs_r
            .iter()
            .take(RANK_N)
            .map(|e| (e.name.clone(), e.mb))
            .collect();
        let max_w = writers.first().map(|(_, v)| *v).unwrap_or(1.0).max(0.01);
        let max_r = readers.first().map(|(_, v)| *v).unwrap_or(1.0).max(0.01);

        // Two side-by-side cards via columns (avoids horizontal+height0 stacking)
        ui.columns(2, |cols| {
            cols[0].push_id("rank_w", |ui| {
                rank_list_card(ui, "写盘排行", "累计写量", &writers, max_w, RED);
            });
            cols[1].push_id("rank_r", |ui| {
                rank_list_card(ui, "读盘排行", "累计读量", &readers, max_r, BLUE);
            });
        });
    }

    fn page_wl(&mut self, ui: &mut egui::Ui) {
        card().show(ui, |ui| {
            section_title(ui, "白名单", "列表中的进程不会弹出告警");
            ui.horizontal(|ui| {
                ui.add_sized(
                    [240.0, 32.0],
                    egui::TextEdit::singleline(&mut self.wl_input).hint_text("输入进程名，例如 chrome"),
                );
                ui.add_space(8.0);
                if btn_pri(ui, "添加").clicked() && !self.wl_input.trim().is_empty() {
                    let n = self.wl_input.trim().to_string();
                    match rpc(Request::WhitelistAdd { name: n.clone() }) {
                        Ok(r) if r.ok => {
                            self.note = format!("已添加 {n}");
                            self.wl_input.clear();
                            self.last_poll = Instant::now() - Duration::from_secs(5);
                        }
                        Ok(r) => self.note = r.error.unwrap_or_default(),
                        Err(e) => self.note = e,
                    }
                }
                ui.add_space(8.0);
                if btn(ui, "同步").clicked() {
                    let _ = rpc(Request::ReloadWhitelist);
                    self.last_poll = Instant::now() - Duration::from_secs(5);
                }
            });
        });
        ui.add_space(14.0);

        let names = self
            .status
            .as_ref()
            .map(|s| s.whitelist.clone())
            .unwrap_or_default();

        card().show(ui, |ui| {
            if names.is_empty() {
                ui.set_min_height(100.0);
                ui.vertical_centered(|ui| {
                    ui.add_space(28.0);
                    ui.label(RichText::new("白名单为空").size(14.0).color(MUTED));
                    ui.label(RichText::new("添加后，对应进程的告警将被静默").size(12.0).color(MUTED));
                });
            } else {
                egui::Grid::new("wl")
                    .num_columns(3)
                    .spacing([20.0, 10.0])
                    .striped(true)
                    .min_col_width(40.0)
                    .show(ui, |ui| {
                        ui.label(RichText::new("#").size(11.0).color(MUTED));
                        ui.label(RichText::new("进程").size(11.0).color(MUTED));
                        ui.label(RichText::new("").size(11.0));
                        ui.end_row();
                        for (i, n) in names.iter().enumerate() {
                            ui.label(RichText::new(format!("{}", i + 1)).size(12.0).color(MUTED));
                            ui.label(RichText::new(n).size(14.0));
                            if ui.add_sized([72.0, 28.0], egui::Button::new("移除")).clicked() {
                                let _ = rpc(Request::WhitelistRemove { name: n.clone() });
                                self.last_poll = Instant::now() - Duration::from_secs(5);
                            }
                            ui.end_row();
                        }
                    });
            }
        });
    }

    fn page_codex(&mut self, ui: &mut egui::Ui) {
        let shielded = codex_list_shielded(&self.cfg.codex_home);
        let is_on = codex_is_shielded(&self.cfg.codex_home);
        let auto = self
            .status
            .as_ref()
            .map(|s| s.codex_auto_guard)
            .unwrap_or(self.cfg.codex_auto_guard);
        let logs_ram = self
            .status
            .as_ref()
            .map(|s| s.codex_logs_ram)
            .unwrap_or(self.cfg.codex_logs_ram);
        let running = self
            .status
            .as_ref()
            .map(|s| s.codex_running)
            .unwrap_or(false);
        card().show(ui, |ui| {
            section_title(
                ui,
                "Codex 防护（一键）",
                "logs 转存储 + 包装 codex 启动 · 不碰 state_*",
            );
            ui.label(
                RichText::new(self.cfg.codex_home.display().to_string())
                    .size(12.0)
                    .color(MUTED),
            );
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let st = if running {
                    ("Codex：运行中", GREEN)
                } else {
                    ("Codex：未运行", MUTED)
                };
                ui.label(RichText::new(st.0).size(12.0).color(st.1));
                ui.add_space(10.0);
                let ram = if logs_ram {
                    ("防护部署：已开", GREEN)
                } else {
                    ("防护部署：未开", AMBER)
                };
                ui.label(RichText::new(ram.0).size(12.0).color(ram.1));
                ui.add_space(10.0);
                let sh = if is_on {
                    ("硬屏蔽：开", AMBER)
                } else {
                    ("硬屏蔽：关", MUTED)
                };
                ui.label(RichText::new(sh.0).size(12.0).color(sh.1));
            });
            ui.add_space(10.0);
            ui.label(
                RichText::new(
                    "一键会：挂 logs 存储(50MB) · 登录自动 Ensure · PATH 前置 codex.cmd · 改常见快捷方式。",
                )
                .size(12.0)
                .color(MUTED),
            );
            ui.label(
                RichText::new(
                    "之后请用终端里的 codex（或改过的快捷方式）。裸 npm 入口仍可能抢在 Ensure 前开盘。",
                )
                .size(12.0)
                .color(MUTED),
            );
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                let deploy_label = if self.deploy_busy {
                    "部署中…"
                } else {
                    "一键部署防护"
                };
                if btn_pri(ui, deploy_label).clicked() && !self.deploy_busy {
                    self.ask_deploy_protect = true;
                }
                ui.add_space(8.0);
                if btn(ui, "撤销防护").clicked() && !self.deploy_busy {
                    self.ask_undeploy_protect = true;
                }
            });
            ui.add_space(14.0);
            ui.separator();
            ui.add_space(8.0);
            ui.label(RichText::new("高级 · 硬屏蔽（与 RAM 模式互斥）").size(13.0).strong());
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let mut ag = auto;
                if ui
                    .checkbox(
                        &mut ag,
                        "自动守卫（退出后硬屏蔽；RAM 模式开启时 daemon 会跳过 lock）",
                    )
                    .changed()
                {
                    match rpc(Request::SetCodexAutoGuard { enabled: ag }) {
                        Ok(r) if r.ok => {
                            self.cfg.codex_auto_guard = ag;
                            self.note = if ag {
                                "自动守卫已开".into()
                            } else {
                                "自动守卫已关".into()
                            };
                            self.last_poll = Instant::now() - Duration::from_secs(5);
                        }
                        Ok(r) => self.note = r.error.unwrap_or_default(),
                        Err(e) => self.note = e,
                    }
                }
            });
            if logs_ram {
                ui.label(
                    RichText::new("当前 logs 在 RAM/store：勿再点硬屏蔽，以免弄断符号链接。")
                        .size(12.0)
                        .color(AMBER),
                );
            } else if is_on {
                ui.label(
                    RichText::new("已硬屏蔽时直接 codex 会起不来：先「还原」或走包装启动。")
                        .size(12.0)
                        .color(AMBER),
                );
                for p in &shielded {
                    let n = p.file_name().and_then(|x| x.to_str()).unwrap_or("?");
                    ui.label(RichText::new(format!("  占位  {n}")).size(12.0).color(MUTED));
                }
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if btn(ui, "扫描").clicked() {
                    self.codex_files = codex_list_candidates(&self.cfg.codex_home);
                }
                ui.add_space(8.0);
                let can_shield = !self.codex_files.is_empty() && !is_on && !logs_ram;
                if btn(ui, "硬屏蔽防写").clicked() && can_shield {
                    self.ask_shield = true;
                }
                ui.add_space(8.0);
                if btn(ui, "还原硬屏蔽").clicked() {
                    self.ask_restore = true;
                }
            });
            ui.add_space(10.0);
            if self.codex_files.is_empty() && !is_on {
                ui.label(RichText::new("未发现可屏蔽的 logs_* 文件").color(MUTED));
            } else if !self.codex_files.is_empty() {
                ui.label(RichText::new("将处理：").size(12.0).color(MUTED));
                for p in &self.codex_files {
                    ui.label(
                        RichText::new(
                            p.file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or("?")
                                .to_string(),
                        )
                        .size(13.0),
                    );
                }
            }
            if !self.codex_note.is_empty() {
                ui.add_space(10.0);
                ui.label(RichText::new(&self.codex_note).color(GREEN).size(12.0));
            }
        });
    }

    fn load_settings_from_daemon(&mut self) {
        match rpc(Request::GetConfig) {
            Ok(r) if r.ok => {
                if let Some(c) = r.config {
                    self.settings = c.clone();
                    self.cfg = c;
                    self.settings_dirty = false;
                    self.settings_note = "已从 daemon 加载".into();
                    return;
                }
            }
            _ => {}
        }
        // offline: disk
        if let Ok(c) = Config::load() {
            self.settings = c.clone();
            self.cfg = c;
        }
        self.settings_dirty = false;
        self.settings_note = "daemon 离线 · 已读本地 config.json".into();
    }

    fn save_settings(&mut self) {
        self.settings.sample_interval_ms = self.settings.sample_interval_ms.clamp(200, 10_000);
        self.settings.write_sustain_sec = self.settings.write_sustain_sec.max(1);
        self.settings.read_sustain_sec = self.settings.read_sustain_sec.max(1);
        self.settings.cooldown_sec = self.settings.cooldown_sec.max(5);
        self.settings.codex_guard_grace_sec = self.settings.codex_guard_grace_sec.max(2);

        let etw_flip = self.settings.etw_disk != self.cfg.etw_disk;
        match rpc(Request::SaveConfig {
            config: self.settings.clone(),
        }) {
            Ok(r) if r.ok => {
                self.cfg = self.settings.clone();
                self.settings_dirty = false;
                self.settings_note = r.message.unwrap_or_else(|| "已保存".into());
                if etw_flip {
                    self.settings_note.push_str(" · 可用 tools\\enable-etw-autostart.ps1 配 Highest 自启");
                }
                self.note = self.settings_note.clone();
                self.last_poll = Instant::now() - Duration::from_secs(5);
            }
            Ok(r) => {
                self.settings_note = r.error.unwrap_or_else(|| "保存失败".into());
            }
            Err(_) => {
                // write local file so next daemon start picks up
                match self.settings.save() {
                    Ok(()) => {
                        self.cfg = self.settings.clone();
                        self.settings_dirty = false;
                        self.settings_note =
                            "已写本地 config（daemon 离线，启动后 Reload 或重启生效）".into();
                        self.note = self.settings_note.clone();
                    }
                    Err(e) => self.settings_note = format!("保存失败: {e}"),
                }
            }
        }
    }

    fn page_settings(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if btn(ui, "重新加载").clicked() {
                self.load_settings_from_daemon();
            }
            ui.add_space(8.0);
            if btn_pri(ui, "保存").clicked() {
                self.save_settings();
            }
            ui.add_space(12.0);
            if self.settings_dirty {
                ui.label(RichText::new("有未保存更改").size(12.0).color(AMBER));
            }
            if !self.settings_note.is_empty() {
                ui.label(RichText::new(&self.settings_note).size(12.0).color(MUTED));
            }
        });
        ui.add_space(12.0);

        // --- Sampling ---
        card().show(ui, |ui| {
            section_title(ui, "采样", "PDH 轮询周期");
            let mut ms = self.settings.sample_interval_ms as f32;
            ui.horizontal(|ui| {
                ui.label("间隔");
                if ui
                    .add(egui::Slider::new(&mut ms, 200.0..=2000.0).suffix(" ms").logarithmic(false))
                    .changed()
                {
                    self.settings.sample_interval_ms = ms.round() as u32;
                    self.settings_dirty = true;
                }
            });
            ui.label(
                RichText::new("越短越跟手，CPU 略高；PDH 建议 ≥200ms")
                    .size(12.0)
                    .color(MUTED),
            );
        });
        ui.add_space(10.0);

        // --- Alerts ---
        card().show(ui, |ui| {
            section_title(ui, "告警阈值", "超过且持续若干秒触发");
            let mut wb = (self.settings.write_bytes_threshold as f64) / (1024.0 * 1024.0);
            ui.horizontal(|ui| {
                ui.label("写盘");
                if ui
                    .add(egui::Slider::new(&mut wb, 1.0..=200.0).suffix(" MB/s"))
                    .changed()
                {
                    self.settings.write_bytes_threshold =
                        (wb * 1024.0 * 1024.0).round() as u64;
                    self.settings_dirty = true;
                }
            });
            let mut wi = self.settings.write_iops_threshold as f32;
            ui.horizontal(|ui| {
                ui.label("写 IOPS");
                if ui
                    .add(egui::Slider::new(&mut wi, 50.0..=5000.0).suffix(" /s"))
                    .changed()
                {
                    self.settings.write_iops_threshold = f64::from(wi);
                    self.settings_dirty = true;
                }
            });
            let mut ws = self.settings.write_sustain_sec as f32;
            ui.horizontal(|ui| {
                ui.label("写持续");
                if ui
                    .add(egui::Slider::new(&mut ws, 1.0..=30.0).suffix(" 秒"))
                    .changed()
                {
                    self.settings.write_sustain_sec = ws.round() as u32;
                    self.settings_dirty = true;
                }
            });
            let mut rb = (self.settings.read_bytes_threshold as f64) / (1024.0 * 1024.0);
            ui.horizontal(|ui| {
                ui.label("扫盘");
                if ui
                    .add(egui::Slider::new(&mut rb, 5.0..=500.0).suffix(" MB/s"))
                    .changed()
                {
                    self.settings.read_bytes_threshold =
                        (rb * 1024.0 * 1024.0).round() as u64;
                    self.settings_dirty = true;
                }
            });
            let mut rs = self.settings.read_sustain_sec as f32;
            ui.horizontal(|ui| {
                ui.label("读持续");
                if ui
                    .add(egui::Slider::new(&mut rs, 1.0..=30.0).suffix(" 秒"))
                    .changed()
                {
                    self.settings.read_sustain_sec = rs.round() as u32;
                    self.settings_dirty = true;
                }
            });
            let mut cd = self.settings.cooldown_sec as f32;
            ui.horizontal(|ui| {
                ui.label("冷却");
                if ui
                    .add(egui::Slider::new(&mut cd, 10.0..=600.0).suffix(" 秒"))
                    .changed()
                {
                    self.settings.cooldown_sec = cd.round() as u32;
                    self.settings_dirty = true;
                }
            });
        });
        ui.add_space(10.0);

        // --- Features ---
        card().show(ui, |ui| {
            section_title(ui, "功能开关", "写入 config.json");
            let mut dirty = false;
            dirty |= ui
                .checkbox(&mut self.settings.persist_stats, "告警统计落盘 (stats.jsonl)")
                .changed();
            dirty |= ui
                .checkbox(&mut self.settings.codex_notify, "Codex logs 文件变化提示")
                .changed();
            dirty |= ui
                .checkbox(
                    &mut self.settings.codex_auto_guard,
                    "Codex 自动守卫（退出后硬屏蔽；启动请用 codex-acdf）",
                )
                .changed();
            let mut grace = self.settings.codex_guard_grace_sec as f32;
            ui.horizontal(|ui| {
                ui.label("守卫宽限");
                if ui
                    .add(egui::Slider::new(&mut grace, 2.0..=60.0).suffix(" 秒"))
                    .changed()
                {
                    self.settings.codex_guard_grace_sec = grace.round() as u32;
                    dirty = true;
                }
            });
            dirty |= ui
                .checkbox(
                    &mut self.settings.codex_logs_ram,
                    "logs RAM 模式标记（与 deploy-codex-protect 一致）",
                )
                .changed();
            ui.add_space(6.0);
            ui.separator();
            ui.add_space(6.0);
            dirty |= ui
                .checkbox(
                    &mut self.settings.etw_disk,
                    "实验 ETW 磁盘追踪（更准排行 · 通常需管理员 daemon）",
                )
                .changed();
            ui.label(
                RichText::new(
                    "ETW 改动保存后需重启 daemon。永久免 UAC 自启：tools\\enable-etw-autostart.ps1",
                )
                .size(12.0)
                .color(MUTED),
            );
            if let Some(s) = &self.status {
                let st = if s.etw_active {
                    format!("当前 ETW：运行中 · 事件 {}", s.etw_events)
                } else if s.etw_disk {
                    format!(
                        "当前 ETW：配置开未运行{}",
                        s.etw_error
                            .as_ref()
                            .map(|e| format!(" — {e}"))
                            .unwrap_or_default()
                    )
                } else {
                    "当前 ETW：关".into()
                };
                ui.label(RichText::new(st).size(12.0).color(MUTED));
            }
            if dirty {
                self.settings_dirty = true;
            }
        });
        ui.add_space(10.0);

        card().show(ui, |ui| {
            section_title(ui, "路径", "");
            ui.label(
                RichText::new(format!("配置  {}", Config::path().display()))
                    .size(12.0)
                    .color(MUTED),
            );
            ui.label(
                RichText::new(format!("数据  {}", self.settings.data_dir.display()))
                    .size(12.0)
                    .color(MUTED),
            );
            ui.label(
                RichText::new(format!("Codex {}", self.settings.codex_home.display()))
                    .size(12.0)
                    .color(MUTED),
            );
        });
    }

    fn page_about(&mut self, ui: &mut egui::Ui) {
        card().show(ui, |ui| {
            ui.label(RichText::new(APP_NAME).size(20.0).strong());
            ui.label(RichText::new(APP_FULL_NAME).size(13.0).color(MUTED));
            ui.add_space(12.0);
            ui.label(format!("服务地址  {IPC_ADDR}"));
            ui.label(format!("数据目录  {}", self.cfg.data_dir.display()));
            ui.label(format!(
                "采样  {} ms",
                self.cfg.sample_period_ms()
            ));
            if let Some(s) = &self.status {
                ui.add_space(6.0);
                let etw = if s.etw_active {
                    format!("ETW 磁盘  开 · 事件 {}", s.etw_events)
                } else if s.etw_disk {
                    format!(
                        "ETW 磁盘  配置开但未运行{}",
                        s.etw_error
                            .as_ref()
                            .map(|e| format!(" ({e})"))
                            .unwrap_or_default()
                    )
                } else {
                    "ETW 磁盘  关（设置页可开）".into()
                };
                ui.label(RichText::new(etw).size(12.0).color(MUTED));
            }
            ui.add_space(8.0);
            ui.label(
                RichText::new("杀进程需 PID+进程名校验 · Codex 屏蔽需确认 · 设置可在线改阈值")
                    .size(12.0)
                    .color(MUTED),
            );
        });
    }

    fn modals(&mut self, ctx: &egui::Context) {
        if self.ask_shield {
            egui::Window::new("确认硬屏蔽（防写盘）")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.set_min_width(400.0);
                    ui.label("备份 logs_* 后改为目录占位，彻底阻止该日志写盘。");
                    ui.label(
                        RichText::new("之后 Codex 通常无法启动，直到你点「还原」。")
                            .color(AMBER),
                    );
                    ui.label(RichText::new("不碰 state_* / 会话数据。").size(12.0).color(MUTED));
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if btn(ui, "取消").clicked() {
                            self.ask_shield = false;
                        }
                        if ui
                            .add_sized(
                                [120.0, 32.0],
                                egui::Button::new(
                                    RichText::new("确认屏蔽").color(Color32::WHITE),
                                )
                                .fill(RED),
                            )
                            .clicked()
                        {
                            let bk = self.cfg.data_dir.join("codex-backup");
                            self.codex_note = match codex_shield(
                                &self.cfg.codex_home,
                                &bk,
                                &self.codex_files,
                            ) {
                                Ok(d) => format!("已屏蔽 {} 项 · Codex 需还原后才能用", d.len()),
                                Err(e) => format!("{e}"),
                            };
                            self.ask_shield = false;
                            self.codex_files = codex_list_candidates(&self.cfg.codex_home);
                        }
                    });
                });
        }
        if self.ask_restore {
            egui::Window::new("确认还原")
                .collapsible(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.set_min_width(360.0);
                    ui.label("从最新备份还原 logs_*，Codex 可再次启动。");
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if btn(ui, "取消").clicked() {
                            self.ask_restore = false;
                        }
                        if btn_pri(ui, "确认还原").clicked() {
                            let bk = self.cfg.data_dir.join("codex-backup");
                            self.codex_note =
                                match codex_restore_latest(&self.cfg.codex_home, &bk) {
                                    Ok(m) => format!("{m} · 可启动 Codex"),
                                    Err(e) => format!("{e}"),
                                };
                            self.ask_restore = false;
                            self.codex_files = codex_list_candidates(&self.cfg.codex_home);
                        }
                    });
                });
        }
        if self.ask_deploy_protect {
            egui::Window::new("一键部署 Codex 防护")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.set_min_width(420.0);
                    ui.label("将自动：");
                    ui.label("· 启用 logs 存储（有 OSFMount/ImDisk 则用 RAM，否则 Dir）");
                    ui.label("· 登录计划任务 Ensure（重启后自动恢复）");
                    ui.label("· PATH 前置 %LOCALAPPDATA%\\ACDF\\bin\\codex.cmd");
                    ui.label("· 改写名称含 codex 的常见快捷方式");
                    ui.label(
                        RichText::new("请先关掉所有 Codex 窗口。不碰 state_*。")
                            .color(AMBER)
                            .size(12.0),
                    );
                    ui.add_space(10.0);
                    ui.horizontal(|ui| {
                        if btn(ui, "取消").clicked() {
                            self.ask_deploy_protect = false;
                        }
                        if btn_pri(ui, "开始部署").clicked() {
                            self.ask_deploy_protect = false;
                            match rpc(Request::DeployCodexProtect { undo: false }) {
                                Ok(r) if r.ok => {
                                    self.codex_note = r
                                        .message
                                        .unwrap_or_else(|| "防护已部署".into());
                                    self.cfg.codex_logs_ram = true;
                                    let _ = self.cfg.save();
                                }
                                Ok(r) => {
                                    self.codex_note =
                                        r.error.unwrap_or_else(|| "部署失败".into());
                                }
                                Err(e) => self.codex_note = e,
                            }
                            self.last_poll = Instant::now() - Duration::from_secs(5);
                            self.codex_files = codex_list_candidates(&self.cfg.codex_home);
                        }
                    });
                });
        }
        if self.ask_undeploy_protect {
            egui::Window::new("撤销 Codex 防护")
                .collapsible(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.set_min_width(400.0);
                    ui.label("将关闭 logs 存储模式、登录 Ensure、PATH shim，并尝试还原快捷方式备份。");
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if btn(ui, "取消").clicked() {
                            self.ask_undeploy_protect = false;
                        }
                        if btn_pri(ui, "确认撤销").clicked() {
                            self.ask_undeploy_protect = false;
                            match rpc(Request::DeployCodexProtect { undo: true }) {
                                Ok(r) if r.ok => {
                                    self.codex_note =
                                        r.message.unwrap_or_else(|| "已撤销".into());
                                    self.cfg.codex_logs_ram = false;
                                    let _ = self.cfg.save();
                                }
                                Ok(r) => {
                                    self.codex_note =
                                        r.error.unwrap_or_else(|| "撤销失败".into());
                                }
                                Err(e) => self.codex_note = e,
                            }
                            self.last_poll = Instant::now() - Duration::from_secs(5);
                        }
                    });
                });
        }
    }
}

fn main() -> eframe::Result<()> {
    let opts = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1080.0, 760.0])
            .with_min_inner_size([900.0, 600.0])
            .with_title(APP_NAME),
        ..Default::default()
    };
    eframe::run_native(
        APP_NAME,
        opts,
        Box::new(|cc| {
            setup_fonts(&cc.egui_ctx);
            apply_theme(&cc.egui_ctx);
            Ok(Box::new(App::default()))
        }),
    )
}
