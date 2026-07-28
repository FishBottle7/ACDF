//! ACDF GUI — light, minimal, clean monitoring UI.
#![cfg_attr(windows, windows_subsystem = "windows")]

use disk_watch_core::{
    codex_list_candidates, codex_restore_latest, codex_shield, Config, Request, Response,
    StatusSnapshot, APP_FULL_NAME, APP_NAME, IPC_ADDR,
};
use eframe::egui::{self, Color32, CornerRadius, Frame, Margin, RichText, Stroke, Vec2};
use egui_plot::{Legend, Line, Plot, PlotPoints};
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

const HIST: usize = 180;
const TOP_N: usize = 5;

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
            v.push(d.join("disk-watch-daemon.exe"));
        }
    }
    let m = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    v.push(m.join("../../target/release/disk-watch-daemon.exe"));
    v.push(m.join("../../target/debug/disk-watch-daemon.exe"));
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
    let dur = int_after(raw, "dur=");
    let rate = match kind {
        "写盘" => w.map(|x| format!("{x:.1} MB/s")).unwrap_or_default(),
        "扫盘" => r.map(|x| format!("{x:.1} MB/s")).unwrap_or_default(),
        _ => String::new(),
    };
    let head = match (rate.is_empty(), dur) {
        (false, Some(d)) => format!("{kind}  {rate} · {d}s"),
        (false, None) => format!("{kind}  {rate}"),
        _ => kind.into(),
    };
    let detail = raw
        .split("top=")
        .nth(1)
        .map(|s| {
            s.split(',')
                .take(3)
                .map(str::trim)
                .filter(|x| !x.is_empty())
                .collect::<Vec<_>>()
                .join("  ·  ")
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
    t: f64,
    write_mb: f64,
    read_mb: f64,
    tops_w: HashMap<String, f64>,
    tops_r: HashMap<String, f64>,
}

struct AlertRow {
    head: String,
    detail: String,
    at: Instant,
}

#[derive(PartialEq, Clone, Copy)]
enum Tab {
    Monitor,
    Whitelist,
    Codex,
    About,
}

struct App {
    status: Option<StatusSnapshot>,
    err: Option<String>,
    last_poll: Instant,
    t0: Instant,
    tab: Tab,
    wl_input: String,
    note: String,
    codex_files: Vec<PathBuf>,
    ask_shield: bool,
    ask_restore: bool,
    codex_note: String,
    child: Option<Child>,
    cfg: Config,
    hist: VecDeque<Sample>,
    series_w: Vec<String>,
    series_r: Vec<String>,
    alerts: VecDeque<AlertRow>,
    last_raw: Option<String>,
}

impl Default for App {
    fn default() -> Self {
        let cfg = Config::load().unwrap_or_default();
        let _ = cfg.ensure_dirs();
        Self {
            status: None,
            err: None,
            last_poll: Instant::now() - Duration::from_secs(5),
            t0: Instant::now(),
            tab: Tab::Monitor,
            wl_input: String::new(),
            note: String::new(),
            codex_files: codex_list_candidates(&cfg.codex_home),
            ask_shield: false,
            ask_restore: false,
            codex_note: String::new(),
            child: None,
            cfg,
            hist: VecDeque::with_capacity(HIST + 2),
            series_w: Vec::new(),
            series_r: Vec::new(),
            alerts: VecDeque::new(),
            last_raw: None,
        }
    }
}

impl App {
    fn push(&mut self, s: &StatusSnapshot) {
        let t = self.t0.elapsed().as_secs_f64();
        let mut tops_w = HashMap::new();
        let mut tops_r = HashMap::new();
        for p in s.top_writers.iter().take(TOP_N) {
            tops_w.insert(p.name.clone(), p.write_mb_s);
            if p.write_mb_s > 0.01 && !self.series_w.contains(&p.name) && self.series_w.len() < TOP_N
            {
                self.series_w.push(p.name.clone());
            }
        }
        // Prefer real top_readers from daemon IPC
        let readers = if s.top_readers.is_empty() {
            s.top_writers.clone()
        } else {
            s.top_readers.clone()
        };
        for p in readers.iter().take(TOP_N) {
            tops_r.insert(p.name.clone(), p.read_mb_s);
            if p.read_mb_s > 0.05 && !self.series_r.contains(&p.name) && self.series_r.len() < TOP_N
            {
                self.series_r.push(p.name.clone());
            }
        }
        self.hist.push_back(Sample {
            t,
            write_mb: s.write_bps / (1024.0 * 1024.0),
            read_mb: s.read_bps / (1024.0 * 1024.0),
            tops_w,
            tops_r,
        });
        while self.hist.len() > HIST {
            self.hist.pop_front();
        }
        // re-rank series by recent peak every sample (avoid sticky dead lines)
        if self.hist.len() % 15 == 0 {
            self.rerank_series();
        }

        if let Some(raw) = &s.last_alert {
            if self.last_raw.as_ref() != Some(raw) {
                let (head, detail) = human_alert(raw);
                self.alerts.push_front(AlertRow {
                    head,
                    detail,
                    at: Instant::now(),
                });
                while self.alerts.len() > 8 {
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
                *peak_w.entry(n.clone()).or_insert(0.0) = peak_w.get(n).copied().unwrap_or(0.0).max(*v);
            }
            for (n, v) in &p.tops_r {
                *peak_r.entry(n.clone()).or_insert(0.0) = peak_r.get(n).copied().unwrap_or(0.0).max(*v);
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
        if self.last_poll.elapsed() < Duration::from_millis(1000) {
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
    }

    fn start_daemon(&mut self) {
        if rpc(Request::Ping).is_ok() {
            self.note = "监控已在运行".into();
            return;
        }
        let Some(exe) = find_daemon() else {
            self.note = "未找到 disk-watch-daemon.exe".into();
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

    fn now_t(&self) -> f64 {
        self.t0.elapsed().as_secs_f64()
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

/// Time axis relative to now; auto Y; no overlapping custom drawing.
fn plot_time(
    ui: &mut egui::Ui,
    id: &str,
    height: f32,
    now: f64,
    lines: Vec<(Color32, String, Vec<[f64; 2]>)>,
    y_name: &str,
) {
    let x_fmt = |xm: egui_plot::GridMark, _r: &std::ops::RangeInclusive<f64>| {
        let age = -xm.value;
        if age < 0.5 {
            "现在".into()
        } else if age < 60.0 {
            format!("-{:.0}s", age)
        } else if age < 3600.0 {
            format!("-{:.0}m", age / 60.0)
        } else {
            format!("-{:.1}h", age / 3600.0)
        }
    };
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

    Plot::new(id)
        .height(height)
        .allow_zoom(egui::Vec2b::FALSE)
        .allow_drag(egui::Vec2b::FALSE)
        .allow_scroll(egui::Vec2b::FALSE)
        .allow_boxed_zoom(false)
        .include_y(0.0)
        .legend(
            Legend::default()
                .position(egui_plot::Corner::RightTop)
                .text_style(egui::TextStyle::Small),
        )
        .x_axis_label("时间（距现在）")
        .y_axis_label(y_name)
        .x_axis_formatter(x_fmt)
        .y_axis_formatter(y_fmt)
        .set_margin_fraction(Vec2::new(0.06, 0.14))
        .show_axes([true, true])
        .show_grid(true)
        .show(ui, |plot_ui| {
            for (color, name, pts) in lines {
                if pts.len() < 2 {
                    continue;
                }
                let rel: PlotPoints = pts.iter().map(|p| [p[0] - now, p[1]]).collect();
                plot_ui.line(Line::new(rel).name(name).color(color).width(2.0));
            }
        });
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.poll();
        ctx.request_repaint_after(Duration::from_millis(400));

        // Top nav — airy
        egui::TopBottomPanel::top("nav")
            .exact_height(56.0)
            .frame(
                Frame::new()
                    .fill(SURFACE)
                    .stroke(Stroke::new(1.0, BORDER))
                    .inner_margin(Margin::symmetric(20, 0)),
            )
            .show(ctx, |ui| {
                ui.horizontal_centered(|ui| {
                    ui.vertical(|ui| {
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.label(RichText::new(APP_NAME).size(16.0).strong().color(TEXT));
                            ui.label(RichText::new(APP_FULL_NAME).size(12.0).color(MUTED));
                        });
                    });
                    ui.add_space(28.0);
                    for (t, lab) in [
                        (Tab::Monitor, "监控"),
                        (Tab::Whitelist, "白名单"),
                        (Tab::Codex, "Codex"),
                        (Tab::About, "关于"),
                    ] {
                        let sel = self.tab == t;
                        let label = if sel {
                            RichText::new(lab).size(14.0).strong().color(ACCENT)
                        } else {
                            RichText::new(lab).size(14.0).color(MUTED)
                        };
                        if ui.add(egui::SelectableLabel::new(sel, label)).clicked() {
                            self.tab = t;
                        }
                        ui.add_space(16.0);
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
                    .inner_margin(Margin::symmetric(24, 16)),
            )
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        match self.tab {
                            Tab::Monitor => self.page_monitor(ui),
                            Tab::Whitelist => self.page_wl(ui),
                            Tab::Codex => self.page_codex(ui),
                            Tab::About => self.page_about(ui),
                        }
                        ui.add_space(24.0);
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
        let now = self.now_t();

        // KPI — one equal row
        let gap = 12.0;
        let n = 4.0;
        let w = ((ui.available_width() - gap * (n - 1.0)) / n).floor().max(120.0);
        ui.horizontal(|ui| {
            self.kpi_box(ui, w, "写盘", format!("{:.2}", s.write_bps / (1024.0 * 1024.0)), "MB/s", RED);
            ui.add_space(gap);
            self.kpi_box(ui, w, "读盘", format!("{:.2}", s.read_bps / (1024.0 * 1024.0)), "MB/s", BLUE);
            ui.add_space(gap);
            self.kpi_box(ui, w, "写 IOPS", format!("{:.0}", s.write_iops), "次/秒", AMBER);
            ui.add_space(gap);
            self.kpi_box(
                ui,
                w,
                "今日告警",
                format!("{} / {}", s.alert_write_today, s.alert_read_today),
                "写 / 读",
                PURPLE,
            );
        });

        ui.add_space(16.0);

        // Disk throughput
        card().show(ui, |ui| {
            section_title(ui, "磁盘吞吐", "最近约 3 分钟 · 横轴为距现在的时间");
            let w_line: Vec<[f64; 2]> = self.hist.iter().map(|p| [p.t, p.write_mb]).collect();
            let r_line: Vec<[f64; 2]> = self.hist.iter().map(|p| [p.t, p.read_mb]).collect();
            plot_time(
                ui,
                "disk",
                180.0,
                now,
                vec![
                    (RED, "写盘".into(), w_line),
                    (BLUE, "读盘".into(), r_line),
                ],
                "MB/s",
            );
        });

        ui.add_space(14.0);

        // Process write
        card().show(ui, |ui| {
            section_title(ui, "进程写盘趋势", "按近期峰值自动更新 Top 进程");
            let lines: Vec<_> = self
                .series_w
                .iter()
                .enumerate()
                .map(|(i, name)| {
                    let pts: Vec<[f64; 2]> = self
                        .hist
                        .iter()
                        .map(|p| [p.t, *p.tops_w.get(name).unwrap_or(&0.0)])
                        .collect();
                    (color_i(i), name.clone(), pts)
                })
                .collect();
            if lines.is_empty() {
                ui.label(RichText::new("采集中…").color(MUTED));
            } else {
                plot_time(ui, "pw", 170.0, now, lines, "MB/s");
            }
        });

        ui.add_space(14.0);

        // Process read (best-effort from writer list until IPC has top_readers)
        card().show(ui, |ui| {
            section_title(ui, "进程读盘趋势", "Top 读盘进程（扫盘场景）");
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
                        .map(|p| [p.t, *p.tops_r.get(name).unwrap_or(&0.0)])
                        .collect();
                    (color_i(i + 2), name.clone(), pts)
                })
                .collect();
            if lines.is_empty() {
                ui.label(RichText::new("采集中…").color(MUTED));
            } else {
                plot_time(ui, "pr", 170.0, now, lines, "MB/s");
            }
        });

        ui.add_space(14.0);

        // Bottom two columns with equal width
        let avail = ui.available_width();
        let col_w = ((avail - 14.0) / 2.0).max(280.0);
        ui.horizontal(|ui| {
            ui.allocate_ui_with_layout(
                Vec2::new(col_w, 0.0),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    card().show(ui, |ui| {
                        ui.set_width(col_w - 8.0);
                        section_title(ui, "当前进程", "");
                        egui::Grid::new("proc")
                            .num_columns(4)
                            .spacing([16.0, 8.0])
                            .striped(true)
                            .min_col_width(56.0)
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
                },
            );
            ui.add_space(14.0);
            ui.allocate_ui_with_layout(
                Vec2::new(col_w, 0.0),
                egui::Layout::top_down(egui::Align::Min),
                |ui| {
                    card().show(ui, |ui| {
                        ui.set_width(col_w - 8.0);
                        section_title(ui, "最近告警", "");
                        if self.alerts.is_empty() {
                            ui.label(RichText::new("暂无告警").size(13.0).color(MUTED));
                        }
                        for a in self.alerts.iter().take(6) {
                            let ago = a.at.elapsed().as_secs();
                            let ago = if ago < 60 {
                                format!("{ago} 秒前")
                            } else {
                                format!("{} 分钟前", ago / 60)
                            };
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(&a.head).size(13.0).strong());
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(RichText::new(ago).size(11.0).color(MUTED));
                                    },
                                );
                            });
                            ui.label(RichText::new(&a.detail).size(12.0).color(MUTED));
                            ui.add_space(10.0);
                        }
                    });
                },
            );
        });
    }

    fn kpi_box(&self, ui: &mut egui::Ui, width: f32, label: &str, val: String, unit: &str, c: Color32) {
        ui.allocate_ui_with_layout(
            Vec2::new(width, 72.0),
            egui::Layout::top_down(egui::Align::Min),
            |ui| {
                card().show(ui, |ui| {
                    ui.set_min_size(Vec2::new(width - 6.0, 56.0));
                    ui.label(RichText::new(label).size(12.0).color(MUTED));
                    ui.add_space(4.0);
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(val).size(22.0).strong().color(c));
                        ui.add_space(4.0);
                        ui.label(RichText::new(unit).size(12.0).color(MUTED));
                    });
                });
            },
        );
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
        card().show(ui, |ui| {
            section_title(ui, "Codex 日志限制", "仅处理 logs_*，不碰 state；必须确认");
            ui.label(
                RichText::new(self.cfg.codex_home.display().to_string())
                    .size(12.0)
                    .color(MUTED),
            );
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                if btn(ui, "扫描").clicked() {
                    self.codex_files = codex_list_candidates(&self.cfg.codex_home);
                }
                ui.add_space(8.0);
                if btn_pri(ui, "屏蔽").clicked() && !self.codex_files.is_empty() {
                    self.ask_shield = true;
                }
                ui.add_space(8.0);
                if btn(ui, "还原").clicked() {
                    self.ask_restore = true;
                }
            });
            ui.add_space(12.0);
            if self.codex_files.is_empty() {
                ui.label(RichText::new("未发现 logs_* 文件").color(MUTED));
            } else {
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
                ui.label(RichText::new(&self.codex_note).color(GREEN));
            }
        });
    }

    fn page_about(&mut self, ui: &mut egui::Ui) {
        card().show(ui, |ui| {
            ui.label(RichText::new(APP_NAME).size(20.0).strong());
            ui.label(RichText::new(APP_FULL_NAME).size(13.0).color(MUTED));
            ui.add_space(12.0);
            ui.label(format!("服务地址  {IPC_ADDR}"));
            ui.label(format!("数据目录  {}", self.cfg.data_dir.display()));
            ui.add_space(8.0);
            ui.label(
                RichText::new("杀进程需 PID+进程名校验 · Codex 屏蔽需确认")
                    .size(12.0)
                    .color(MUTED),
            );
        });
    }

    fn modals(&mut self, ctx: &egui::Context) {
        if self.ask_shield {
            egui::Window::new("确认屏蔽")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.set_min_width(360.0);
                    ui.label("将备份并占位 logs_* 文件？");
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if btn(ui, "取消").clicked() {
                            self.ask_shield = false;
                        }
                        if ui
                            .add_sized(
                                [96.0, 32.0],
                                egui::Button::new(RichText::new("确认").color(Color32::WHITE))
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
                                Ok(d) => format!("已处理 {} 项", d.len()),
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
                    ui.label("从最新备份还原？");
                    ui.horizontal(|ui| {
                        if btn(ui, "取消").clicked() {
                            self.ask_restore = false;
                        }
                        if btn_pri(ui, "确认").clicked() {
                            let bk = self.cfg.data_dir.join("codex-backup");
                            self.codex_note =
                                match codex_restore_latest(&self.cfg.codex_home, &bk) {
                                    Ok(m) => m,
                                    Err(e) => format!("{e}"),
                                };
                            self.ask_restore = false;
                            self.codex_files = codex_list_candidates(&self.cfg.codex_home);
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
