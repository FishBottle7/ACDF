//! ACDF GUI — light, minimal, clean monitoring UI.
#![cfg_attr(windows, windows_subsystem = "windows")]

use disk_watch_core::{
    Config, RankSnapshot, Request, Response, StatusSnapshot, APP_FULL_NAME, APP_NAME, IPC_ADDR,
};
use eframe::egui::{self, Color32, CornerRadius, Frame, Margin, RichText, Stroke, Vec2};
use egui_plot::{Line, Plot, PlotBounds, PlotPoint, PlotPoints};
use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{Icon, TrayIcon, TrayIconBuilder, TrayIconEvent};

/// Background daemon restart / elevate finished.
struct DaemonJobDone {
    note: String,
    settings_note: String,
}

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
    rpc_timeout(req, Duration::from_secs(2), Duration::from_secs(3))
}

/// Long ops (deploy winget/RAM disk) need multi-minute read timeout.
fn rpc_timeout(req: Request, connect: Duration, read: Duration) -> Result<Response, String> {
    let mut s = TcpStream::connect_timeout(
        &IPC_ADDR
            .parse::<std::net::SocketAddr>()
            .map_err(|e| e.to_string())?,
        connect,
    )
    .map_err(|e| format!("offline: {e}"))?;
    let _ = s.set_read_timeout(Some(read));
    let _ = s.set_write_timeout(Some(Duration::from_secs(5)));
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

fn detect_ram_tool_local() -> (String, bool) {
    let osf = [
        r"C:\Program Files\OSFMount\OSFMount.com",
        r"C:\Program Files (x86)\OSFMount\OSFMount.com",
    ]
    .iter()
    .any(|p| PathBuf::from(p).is_file());
    let imdisk = std::env::var("PATH")
        .unwrap_or_default()
        .split(';')
        .any(|d| {
            !d.is_empty()
                && (PathBuf::from(d).join("imdisk.exe").is_file()
                    || PathBuf::from(d).join("imdisk").is_file())
        });
    let tool = if osf {
        "OSFMount".into()
    } else if imdisk {
        "ImDisk".into()
    } else {
        String::new()
    };
    (tool, PathBuf::from(r"R:\").exists())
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

/// tools/exp-write-hook scripts (repo or next to release binary)
fn find_exp_hook_dir() -> Option<PathBuf> {
    let mut cands = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            cands.push(d.join("tools").join("exp-write-hook"));
            cands.push(d.join("exp-write-hook"));
            cands.push(
                d.join("..")
                    .join("..")
                    .join("..")
                    .join("tools")
                    .join("exp-write-hook"),
            );
        }
    }
    let m = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    cands.push(
        m.join("..")
            .join("..")
            .join("..")
            .join("tools")
            .join("exp-write-hook"),
    );
    cands.push(m.join("..").join("..").join("tools").join("exp-write-hook"));
    cands
        .into_iter()
        .find(|p| p.join("run-silent-drop.ps1").is_file())
}

fn which_pwsh() -> String {
    for c in [
        r"C:\Program Files\PowerShell\7\pwsh.exe",
        r"C:\Program Files\PowerShell\7-preview\pwsh.exe",
    ] {
        if Path::new(c).is_file() {
            return c.to_string();
        }
    }
    "pwsh.exe".into()
}

fn human_alert(raw: &str) -> (String, String) {
    let kind = if raw.contains("WRITE") {
        "写盘"
    } else if raw.contains("READ") {
        "扫盘"
    } else {
        "告警"
    };
    let dur = int_after(raw, "dur=");
    // New per-app format: "WRITE procname(pid)=X.X MB/s（持续期均值） 全盘w=... r=... ..."
    //   → culprit string is between {kind} and " 全盘".
    let culprit = raw.find(" 全盘").and_then(|end| {
        let after_kind = raw.find(' ').map(|s| s + 1).unwrap_or(0);
        if after_kind < end {
            Some(raw[after_kind..end].to_string())
        } else {
            None
        }
    });
    let w = num_after(raw, "w=");
    let r = num_after(raw, "r=");
    let iops = num_after(raw, "iops=");

    let mut head = if let Some(ref c) = culprit {
        format!("{kind} · {c}")
    } else {
        let mut parts = vec![kind.to_string()];
        if let Some(x) = w {
            parts.push(format!("全盘写 {x:.1} MB/s"));
        }
        if let Some(x) = r {
            parts.push(format!("全盘读 {x:.1} MB/s"));
        }
        if let Some(x) = iops {
            if x > 0.0 {
                parts.push(format!("IOPS {x:.0}"));
            }
        }
        parts.join(" · ")
    };
    if let Some(d) = dur {
        head = format!("{head} · 持续 {d}s");
    }
    let detail = if let Some(c) = &culprit {
        let mut d = c.clone();
        if let Some(x) = w {
            d.push_str(&format!("\n全盘写 {x:.1} MB/s"));
        }
        if let Some(x) = r {
            d.push_str(&format!("\n全盘读 {x:.1} MB/s"));
        }
        d
    } else {
        raw.split("top=")
            .nth(1)
            .map(|s| {
                s.split(',')
                    .map(str::trim)
                    .filter(|x| !x.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "—".into())
    };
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

/// Extract (name, pid, rate MB/s) from the per-app alert raw string:
///   "WRITE procName(pid)=X.X MB/s（持续期均值） 全盘w=..."
/// Returns None fields when not a per-app alert.
fn parse_culprit(raw: &str) -> (Option<String>, Option<u32>, Option<f64>) {
    let after_kind = raw.find(' ').map(|s| s + 1).unwrap_or(0);
    let end = raw
        .find(" 全盘")
        .or_else(|| raw.find(" dur="))
        .unwrap_or(raw.len());
    if after_kind >= end {
        return (None, None, None);
    }
    let seg = &raw[after_kind..end];
    // seg = "procName(pid)=X.X MB/s（持续期均值）" or "procName=X.X MB/s（...）" (legacy)
    let rate = seg.find('=').and_then(|eq| {
        let tail = &seg[eq + 1..];
        tail.chars()
            .filter(|c| c.is_ascii_digit() || *c == '.' || *c == '-')
            .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '-')
            .collect::<String>()
            .parse::<f64>()
            .ok()
    });
    let (name, pid) = if let Some(p) = seg.find('(') {
        let n = seg[..p].to_string();
        // pid up to ')'
        let pid_s = &seg[p + 1..];
        let pid = pid_s
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect::<String>()
            .parse::<u32>()
            .ok();
        (Some(n), pid)
    } else if let Some(eq) = seg.find('=') {
        (Some(seg[..eq].to_string()), None)
    } else {
        (Some(seg.to_string()), None)
    };
    (name, pid, rate)
}

fn sanitize_proc_name(proc: &str) -> String {
    proc.chars()
        .filter(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect()
}

fn urlenc_lite(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '-' | '_' | '.' => c.to_string(),
            _ => format!("%{:02X}", c as u8),
        })
        .collect()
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
    ask_deploy_protect: bool,
    ask_undeploy_protect: bool,
    ask_dismount_ram: bool,
    deploy_busy: bool,
    codex_note: String,
    codex_note_err: bool,
    child: Option<Child>,
    cfg: Config,
    /// Editable copy for Settings tab
    settings: Config,
    settings_dirty: bool,
    settings_note: String,
    /// Non-blocking daemon restart/elevate (keeps UI responsive, no console flash)
    daemon_job_rx: Option<Receiver<DaemonJobDone>>,
    daemon_job_busy: bool,
    daemon_job_started: Option<Instant>,
    /// Background DeployCodexProtect (winget can take minutes — must not block UI thread)
    /// Tuple is (is_undo_job, response). For DismountRamDisk we use the same channel
    /// but set `dismount_busy` so the completion handling differs.
    protect_job_rx: Option<Receiver<(bool, Result<Response, String>)>>,
    dismount_busy: bool,
    hook_note: String,
    hook_err: bool,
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
    /// System tray (close window → hide; tray → show / quit). Kept for Drop.
    #[allow(dead_code)]
    tray: Option<TrayIcon>,
    tray_show: MenuItem,
    tray_quit: MenuItem,
    /// True only when user chose 退出 from tray (or OS forced quit)
    exit_requested: bool,
    /// Window currently hidden to tray
    hidden_to_tray: bool,
}

impl Default for App {
    fn default() -> Self {
        let cfg = Config::load().unwrap_or_default();
        let _ = cfg.ensure_dirs();
        let tray_show = MenuItem::new("显示 ACDF", true, None);
        let tray_quit = MenuItem::new("退出", true, None);
        let tray = build_tray(&tray_show, &tray_quit);
        Self {
            status: None,
            err: None,
            last_poll: Instant::now() - Duration::from_secs(5),
            tab: Tab::Monitor,
            wl_input: String::new(),
            note: String::new(),
            ask_deploy_protect: false,
            ask_undeploy_protect: false,
            ask_dismount_ram: false,
            deploy_busy: false,
            codex_note: String::new(),
            codex_note_err: false,
            child: None,
            settings: cfg.clone(),
            settings_dirty: false,
            settings_note: String::new(),
            daemon_job_rx: None,
            daemon_job_busy: false,
            daemon_job_started: None,
            protect_job_rx: None,
            dismount_busy: false,
            hook_note: String::new(),
            hook_err: false,
            cfg,
            hist: VecDeque::with_capacity(HIST + 2),
            series_w: Vec::new(),
            series_r: Vec::new(),
            alerts: VecDeque::new(),
            last_raw: None,
            last_sample_t: None,
            rank: RankSnapshot::default(),
            last_rank_poll: Instant::now() - Duration::from_secs(30),
            tray,
            tray_show,
            tray_quit,
            exit_requested: false,
            hidden_to_tray: false,
        }
    }
}

fn make_tray_icon() -> Option<Icon> {
    // 32×32 solid accent blue with a simple white “disk” ring — no external asset.
    const S: u32 = 32;
    let mut rgba = vec![0u8; (S * S * 4) as usize];
    let cx = (S as f32 - 1.0) * 0.5;
    let cy = cx;
    for y in 0..S {
        for x in 0..S {
            let i = ((y * S + x) * 4) as usize;
            let dx = x as f32 - cx;
            let dy = y as f32 - cy;
            let r = (dx * dx + dy * dy).sqrt();
            // outer disc
            if r <= 14.0 {
                rgba[i] = 37;
                rgba[i + 1] = 99;
                rgba[i + 2] = 235;
                rgba[i + 3] = 255;
            }
            // inner ring / hole
            if r >= 6.0 && r <= 9.5 {
                rgba[i] = 250;
                rgba[i + 1] = 250;
                rgba[i + 2] = 251;
                rgba[i + 3] = 255;
            }
            if r <= 3.5 {
                rgba[i] = 250;
                rgba[i + 1] = 250;
                rgba[i + 2] = 251;
                rgba[i + 3] = 255;
            }
        }
    }
    Icon::from_rgba(rgba, S, S).ok()
}

fn build_tray(show: &MenuItem, quit: &MenuItem) -> Option<TrayIcon> {
    let menu = Menu::new();
    let _ = menu.append(show);
    let _ = menu.append(&PredefinedMenuItem::separator());
    let _ = menu.append(quit);
    let mut b = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip(APP_NAME)
        .with_title(APP_NAME);
    if let Some(icon) = make_tray_icon() {
        b = b.with_icon(icon);
    }
    b.build().ok()
}

#[cfg(windows)]
fn show_user_toast(title: &str, body_lines: &[String], buttons: &[(String, String)]) {
    use std::sync::Once;
    use windows::core::HSTRING;
    use windows::Data::Xml::Dom::XmlDocument;
    use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
    use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};

    const AUMID: &str = "ACDF.App";
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        let id = HSTRING::from(AUMID);
        unsafe {
            let _ = SetCurrentProcessExplicitAppUserModelID(&id);
        }
        use std::os::windows::process::CommandExt;
        let _ = std::process::Command::new("reg")
            .args([
                "add",
                r"HKCU\Software\Classes\AppUserModelId\ACDF.App",
                "/v",
                "DisplayName",
                "/t",
                "REG_SZ",
                "/d",
                "ACDF",
                "/f",
            ])
            .creation_flags(0x0800_0000)
            .output();
    });

    fn esc(s: &str) -> String {
        // Build XML-escaped string using char codes to avoid touching raw entities.
        let amp = char::from_u32(0x26).unwrap(); // &
        let semi = ';';
        let mut o = String::with_capacity(s.len() + 8);
        for c in s.chars() {
            match c {
                '&' => {
                    o.push(amp);
                    o.push_str("amp");
                    o.push(semi);
                }
                '<' => {
                    o.push(amp);
                    o.push_str("lt");
                    o.push(semi);
                }
                '>' => {
                    o.push(amp);
                    o.push_str("gt");
                    o.push(semi);
                }
                '"' => {
                    o.push(amp);
                    o.push_str("quot");
                    o.push(semi);
                }
                '\'' => {
                    o.push(amp);
                    o.push_str("apos");
                    o.push(semi);
                }
                _ => o.push(c),
            }
        }
        o
    }
    let title = esc(title);
    let lines: Vec<String> = body_lines
        .iter()
        .map(|l| l.trim())
        .filter(|l| !l.is_empty())
        .take(3)
        .map(|l| esc(l))
        .collect();
    let mut text_xml = String::new();
    text_xml.push_str(&format!("<text>{title}</text>"));
    for l in &lines {
        text_xml.push_str(&format!("<text>{l}</text>"));
    }
    let actions_xml = if buttons.is_empty() {
        String::new()
    } else {
        let mut a = String::from("<actions>");
        for (label, arg) in buttons.iter().take(5) {
            // activationType="protocol" so the registered diskwatch:// handler fires.
            a.push_str(&format!(
                r#"<action content="{}" arguments="{}" activationType="protocol"/>"#,
                esc(label),
                esc(arg)
            ));
        }
        a.push_str("</actions>");
        a
    };
    let xml = format!(
        r#"<?xml version="1.0"?>
<toast activationType="protocol">
  <visual>
    <binding template="ToastGeneric">
      {text_xml}
    </binding>
  </visual>
  {actions_xml}
</toast>"#
    );
    let _ = (|| -> windows::core::Result<()> {
        let doc = XmlDocument::new()?;
        doc.LoadXml(&HSTRING::from(xml))?;
        let toast = ToastNotification::CreateToastNotification(&doc)?;
        let notifier = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(AUMID))?;
        notifier.Show(&toast)?;
        Ok(())
    })();
}

#[cfg(not(windows))]
fn show_user_toast(_title: &str, _body_lines: &[String], _buttons: &[(String, String)]) {}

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
        while self.hist.front().map(|p| p.t_unix < cut).unwrap_or(false) {
            self.hist.pop_front();
        }
        while self.hist.len() > HIST {
            self.hist.pop_front();
        }
        self.rerank_series();

        if let Some(raw) = &s.last_alert {
            if self.last_raw.as_ref() != Some(raw) {
                let (head, detail) = human_alert(raw);
                let is_write = raw.contains("WRITE");
                let title = if is_write {
                    "单应用高频写盘"
                } else if raw.contains("READ") {
                    "单应用扫盘"
                } else {
                    "ACDF 告警"
                };
                // Body: one concise summary line + culprit detail line, no duplicate.
                // Split culprit from full-disk aggregate in the new format:
                //   "WRITE procName(pid)=X.X MB/s（持续期均值） 全盘w=... r=... iops=... dur=Ns"
                let (culprit_name, culprit_pid, culprit_rate) = parse_culprit(raw);
                let dur = int_after(raw, "dur=").unwrap_or(0);
                let mut body_lines: Vec<String> = Vec::new();
                if let (Some(n), Some(r)) = (culprit_name.as_ref(), culprit_rate) {
                    let head_line = if is_write {
                        format!("{n} 写 {r:.1} MB/s · 持续 {dur}s")
                    } else {
                        format!("{n} 读 {r:.1} MB/s · 持续 {dur}s")
                    };
                    body_lines.push(head_line);
                    if let Some(w) = num_after(raw, "w=") {
                        if w > 0.0 {
                            body_lines.push(format!("全盘写 {w:.1} MB/s"));
                        }
                    }
                    if let Some(r2) = num_after(raw, "r=") {
                        if r2 > 0.0 {
                            body_lines.push(format!("全盘读 {r2:.1} MB/s"));
                        }
                    }
                } else {
                    body_lines.push(head.clone());
                    body_lines.push(detail.replace('\n', " · "));
                }

                // Buttons: 加白 (if culprit not already in whitelist) + 杀进程 (if pid>0)
                let wl: Vec<String> = self
                    .status
                    .as_ref()
                    .map(|s| s.whitelist.clone())
                    .unwrap_or_default();
                let mut buttons: Vec<(String, String)> = Vec::new();
                if let Some(n) = culprit_name.as_ref() {
                    if !wl.iter().any(|w| w.eq_ignore_ascii_case(n)) {
                        // diskwatch://whitelist?proc=<name>
                        let safe = sanitize_proc_name(n);
                        if !safe.is_empty() {
                            buttons.push((
                                format!("加白: {safe}"),
                                format!("diskwatch://whitelist?proc={safe}"),
                            ));
                        }
                    }
                }
                if let Some(pid) = culprit_pid {
                    if pid > 0 {
                        let n = culprit_name.clone().unwrap_or_default();
                        let safe = sanitize_proc_name(&n);
                        let arg = format!("diskwatch://kill?pid={pid}&name={}", urlenc_lite(&safe));
                        buttons.push((
                            if safe.is_empty() {
                                format!("杀进程: {pid}")
                            } else {
                                format!("杀进程: {safe}")
                            },
                            arg,
                        ));
                    }
                }

                show_user_toast(title, &body_lines, &buttons);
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

    fn poll_tray(&mut self, ctx: &egui::Context) {
        // Menu clicks
        while let Ok(ev) = MenuEvent::receiver().try_recv() {
            if ev.id == self.tray_show.id() {
                self.hidden_to_tray = false;
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                ctx.request_repaint();
            } else if ev.id == self.tray_quit.id() {
                self.exit_requested = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
        // Tray icon click → show
        while let Ok(ev) = TrayIconEvent::receiver().try_recv() {
            match ev {
                TrayIconEvent::Click {
                    button: tray_icon::MouseButton::Left,
                    button_state: tray_icon::MouseButtonState::Up,
                    ..
                }
                | TrayIconEvent::DoubleClick {
                    button: tray_icon::MouseButton::Left,
                    ..
                } => {
                    self.hidden_to_tray = false;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                    ctx.request_repaint();
                }
                _ => {}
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
        match spawn_daemon_process() {
            Ok(c) => {
                self.child = Some(c);
                self.note = "已启动".into();
                self.last_poll = Instant::now() - Duration::from_secs(5);
            }
            Err(e) => self.note = e,
        }
    }

    /// If offline, start a normal-user daemon (ETW may soft-fail). Never leave UI without backend.
    fn ensure_daemon_online(&mut self) {
        if self.daemon_job_busy {
            return;
        }
        if rpc(Request::Ping).is_ok() {
            return;
        }
        match spawn_daemon_process() {
            Ok(c) => {
                self.child = Some(c);
                self.last_poll = Instant::now() - Duration::from_secs(5);
                if self.note.is_empty() || self.note.contains("离线") {
                    self.note = "已自动启动 daemon".into();
                }
            }
            Err(_) => {}
        }
    }

    fn finish_daemon_job(&mut self, done: DaemonJobDone) {
        self.daemon_job_rx = None;
        self.daemon_job_busy = false;
        self.daemon_job_started = None;
        self.child = None;
        self.note = done.note;
        self.settings_note = done.settings_note;
        // Always bring daemon back if still offline (UAC cancel / timeout / script error)
        if rpc(Request::Ping).is_err() {
            let _ = spawn_daemon_process().map(|c| {
                self.child = Some(c);
            });
        }
        self.last_poll = Instant::now() - Duration::from_secs(5);
        // one deferred poll next frame — avoid blocking UI thread
        self.poll();
        if let Some(s) = &self.status {
            if s.etw_active {
                self.settings_note = format!("ETW 运行中 · 事件 {}", s.etw_events);
                if !self.note.contains("ETW") {
                    self.note = "daemon 在线 · ETW 运行中".into();
                }
            } else if self.cfg.etw_disk && !s.running {
                // ignore
            } else if self.cfg.etw_disk && !s.etw_active {
                let extra = s
                    .etw_error
                    .clone()
                    .unwrap_or_else(|| "需管理员任务才能开 ETW".into());
                if self.settings_note.len() < 8 {
                    self.settings_note = extra;
                }
            }
        }
    }

    fn poll_daemon_job(&mut self) {
        // Safety: never stick busy forever (was freezing UI + leaving daemon dead)
        if self.daemon_job_busy {
            if let Some(t0) = self.daemon_job_started {
                if t0.elapsed() > Duration::from_secs(70) {
                    self.finish_daemon_job(DaemonJobDone {
                        note: "操作超时 · 已尝试恢复 daemon".into(),
                        settings_note: "UAC 可能被取消。daemon 已用普通权限拉起（ETW 可能仍关）"
                            .into(),
                    });
                    return;
                }
            }
        }
        let Some(rx) = self.daemon_job_rx.as_ref() else {
            return;
        };
        match rx.try_recv() {
            Ok(done) => self.finish_daemon_job(done),
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.finish_daemon_job(DaemonJobDone {
                    note: "后台任务异常结束 · 已恢复 daemon".into(),
                    settings_note: "请重试保存，或手动启动服务".into(),
                });
            }
        }
    }

    /// One-click: UAC once → write Highest/Limited logon task → start daemon. No manual steps.
    fn begin_etw_permanent_autostart(&mut self, enable: bool) {
        if self.daemon_job_busy {
            return;
        }
        self.daemon_job_busy = true;
        self.daemon_job_started = Some(Instant::now());
        self.note = if enable {
            "正在自动配置 ETW（请允许 UAC）…".into()
        } else {
            "正在关闭 ETW 自启…".into()
        };
        self.settings_note = "后台处理中，界面可继续用。".into();
        let (tx, rx) = mpsc::channel();
        self.daemon_job_rx = Some(rx);
        let daemon = find_daemon();
        thread::spawn(move || {
            let result_path = std::env::temp_dir().join("acdf-etw-autostart-result.txt");
            let _ = std::fs::remove_file(&result_path);

            let ensure_online = || {
                if rpc(Request::Ping).is_err() {
                    let _ = spawn_daemon_process();
                    thread::sleep(Duration::from_millis(600));
                }
            };

            let Some(daemon) = daemon else {
                ensure_online();
                let _ = tx.send(DaemonJobDone {
                    note: "未找到 acdf-daemon.exe".into(),
                    settings_note: "请先 cargo build --release".into(),
                });
                return;
            };

            // Self-contained temp script (no fragile multi-arg ShellExecute)
            let setup_ps1 = match write_etw_setup_temp_script(enable, &daemon, &result_path) {
                Ok(p) => p,
                Err(e) => {
                    ensure_online();
                    let _ = tx.send(DaemonJobDone {
                        note: "无法生成配置脚本".into(),
                        settings_note: e,
                    });
                    return;
                }
            };

            let launched = run_powershell_script_elevated(&setup_ps1);
            if !launched {
                ensure_online();
                let _ = tx.send(DaemonJobDone {
                    note: "需要管理员权限".into(),
                    settings_note: "UAC 未允许。请再点保存并在弹窗点「是」。".into(),
                });
                return;
            }

            let mut status_line: Option<String> = None;
            for _ in 0..100 {
                thread::sleep(Duration::from_millis(400));
                if let Ok(raw) = std::fs::read_to_string(&result_path) {
                    let raw = raw.trim().to_string();
                    if raw.starts_with("OK|") || raw.starts_with("ERR|") {
                        status_line = Some(raw);
                        break;
                    }
                }
            }

            let (note, settings_note) = match status_line.as_deref() {
                Some(line) if line.starts_with("OK|") => {
                    for _ in 0..50 {
                        thread::sleep(Duration::from_millis(200));
                        if rpc(Request::Ping).is_ok() {
                            break;
                        }
                    }
                    ensure_online();
                    let st = rpc(Request::Status).ok().and_then(|r| r.status);
                    if enable {
                        if st.as_ref().map(|s| s.etw_active).unwrap_or(false) {
                            (
                                "ETW 已自动配置并运行".into(),
                                format!(
                                    "登录最高权限自启已开 · 事件 {}",
                                    st.as_ref().map(|s| s.etw_events).unwrap_or(0)
                                ),
                            )
                        } else {
                            (
                                "自启任务已写好".into(),
                                format!(
                                    "daemon 在线；ETW 会话：{}",
                                    st.and_then(|s| s.etw_error)
                                        .unwrap_or_else(|| "启动中，稍候看状态".into())
                                ),
                            )
                        }
                    } else {
                        ("ETW 已关闭".into(), "已改回普通用户自启".into())
                    }
                }
                Some(line) if line.starts_with("ERR|") => {
                    ensure_online();
                    (
                        "自动配置失败".into(),
                        line.trim_start_matches("ERR|").to_string(),
                    )
                }
                _ => {
                    ensure_online();
                    (
                        "未完成（可能未点 UAC）".into(),
                        "请再保存一次，弹窗出现时点「是」。服务已保持在线。".into(),
                    )
                }
            };
            let _ = std::fs::remove_file(&result_path);
            let _ = std::fs::remove_file(&setup_ps1);
            let _ = tx.send(DaemonJobDone {
                note,
                settings_note,
            });
        });
    }
}

fn spawn_daemon_process() -> Result<Child, String> {
    let exe = find_daemon().ok_or_else(|| "未找到 acdf-daemon.exe".to_string())?;
    let mut cmd = Command::new(&exe);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.spawn().map_err(|e| format!("启动失败: {e}"))
}

/// Silent UAC: ShellExecuteW "runas" — no console flash.
#[cfg(windows)]
fn shell_execute_runas(file: &Path, args: &str, work_dir: &Path) -> bool {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

    let file_w: Vec<u16> = file
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let dir_w: Vec<u16> = work_dir
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let args_w: Vec<u16> = args.encode_utf16().chain(std::iter::once(0)).collect();
    let op: Vec<u16> = "runas\0".encode_utf16().collect();
    unsafe {
        let ret = ShellExecuteW(
            None,
            PCWSTR(op.as_ptr()),
            PCWSTR(file_w.as_ptr()),
            PCWSTR(args_w.as_ptr()),
            PCWSTR(dir_w.as_ptr()),
            SW_HIDE,
        );
        ret.0 as isize > 32
    }
}

fn find_powershell_host() -> Option<PathBuf> {
    let candidates = [
        r"C:\Program Files\PowerShell\7\pwsh.exe",
        r"C:\Program Files\PowerShell\7-preview\pwsh.exe",
        r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe",
    ];
    for c in candidates {
        let p = PathBuf::from(c);
        if p.is_file() {
            return Some(p);
        }
    }
    if let Ok(path) = std::env::var("PATH") {
        for d in path.split(';') {
            if d.is_empty() {
                continue;
            }
            for name in ["pwsh.exe", "powershell.exe"] {
                let p = PathBuf::from(d).join(name);
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    None
}

/// Temp self-contained setup script so elevation only needs `-File path` (reliable).
fn write_etw_setup_temp_script(
    enable: bool,
    daemon: &Path,
    result_file: &Path,
) -> Result<PathBuf, String> {
    let daemon_s = daemon.display().to_string().replace('\'', "''");
    let wd = daemon
        .parent()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| ".".into())
        .replace('\'', "''");
    let result_s = result_file.display().to_string().replace('\'', "''");
    let cfg_dir = dirs_next_data_local()
        .unwrap_or_else(|| PathBuf::from(r".\ACDF-data"))
        .join("ACDF");
    let cfg_path = cfg_dir.join("config.json");
    let cfg_dir_s = cfg_dir.display().to_string().replace('\'', "''");
    let cfg_path_s = cfg_path.display().to_string().replace('\'', "''");
    let etw = if enable { "$true" } else { "$false" };
    let run_level = if enable { "Highest" } else { "Limited" };
    let body = format!(
        r#"$ErrorActionPreference = 'Stop'
$ResultFile = '{result_s}'
function Write-Result([string]$s,[string]$m) {{
  Set-Content -LiteralPath $ResultFile -Value ($s + '|' + $m) -Encoding utf8 -Force
}}
try {{
  $id = [Security.Principal.WindowsIdentity]::GetCurrent()
  $p = [Security.Principal.WindowsPrincipal]::new($id)
  if (-not $p.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {{
    throw 'not elevated'
  }}
  $daemon = '{daemon_s}'
  $wd = '{wd}'
  $cfgDir = '{cfg_dir_s}'
  $cfgPath = '{cfg_path_s}'
  if (-not (Test-Path -LiteralPath $cfgDir)) {{ New-Item -ItemType Directory -Path $cfgDir -Force | Out-Null }}
  $obj = [ordered]@{{}}
  if (Test-Path -LiteralPath $cfgPath) {{
    try {{
      $old = Get-Content -LiteralPath $cfgPath -Raw -Encoding UTF8 | ConvertFrom-Json
      foreach ($prop in $old.PSObject.Properties) {{ $obj[$prop.Name] = $prop.Value }}
    }} catch {{}}
  }}
  $obj['etw_disk'] = {etw}
  if (-not $obj.Contains('sample_interval_ms')) {{ $obj['sample_interval_ms'] = 500 }}
  ($obj | ConvertTo-Json) | Set-Content -LiteralPath $cfgPath -Encoding UTF8
  $taskName = 'ACDF-Monitor'
  $user = $env:USERNAME
  if (Get-ScheduledTask -TaskName $taskName -EA SilentlyContinue) {{
    Unregister-ScheduledTask -TaskName $taskName -Confirm:$false
  }}
  $action = New-ScheduledTaskAction -Execute $daemon -WorkingDirectory $wd
  $trigger = New-ScheduledTaskTrigger -AtLogOn -User "$env:USERDOMAIN\$user"
  $settings = New-ScheduledTaskSettingsSet -AllowStartIfOnBatteries -DontStopIfGoingOnBatteries -StartWhenAvailable -RestartCount 3 -RestartInterval (New-TimeSpan -Minutes 1)
  $principal = New-ScheduledTaskPrincipal -UserId $user -LogonType Interactive -RunLevel {run_level}
  Register-ScheduledTask -TaskName $taskName -Action $action -Trigger $trigger -Settings $settings -Principal $principal -Force | Out-Null
  Get-Process acdf-daemon -EA SilentlyContinue | Stop-Process -Force -EA SilentlyContinue
  Start-Sleep -Milliseconds 700
  Start-ScheduledTask -TaskName $taskName -EA SilentlyContinue
  Start-Sleep -Milliseconds 1000
  $t = Get-ScheduledTask -TaskName $taskName -EA SilentlyContinue
  if (-not $t) {{ throw 'task missing' }}
  Write-Result 'OK' ("RunLevel=" + $t.Principal.RunLevel + ';etw={etw}')
}} catch {{
  Write-Result 'ERR' $_.Exception.Message
  exit 1
}}
"#
    );
    let path = std::env::temp_dir().join(format!("acdf-etw-setup-{}.ps1", std::process::id()));
    std::fs::write(&path, body).map_err(|e| e.to_string())?;
    Ok(path)
}

fn dirs_next_data_local() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
}

#[cfg(windows)]
fn run_powershell_script_elevated(script: &Path) -> bool {
    let dir = script.parent().unwrap_or_else(|| Path::new("."));
    // Prefer WindowsPowerShell for runas: -WindowStyle Hidden is reliable.
    // pwsh sometimes still flashes a console under UAC elevation.
    let host = PathBuf::from(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe");
    let host = if host.is_file() {
        host
    } else if let Some(h) = find_powershell_host() {
        h
    } else {
        return false;
    };
    // -WindowStyle Hidden first so console is never shown after UAC.
    let args = format!(
        "-WindowStyle Hidden -NoProfile -ExecutionPolicy Bypass -File \"{}\"",
        script.display()
    );
    shell_execute_runas(&host, &args, dir)
}

#[cfg(not(windows))]
fn run_powershell_script_elevated(_script: &Path) -> bool {
    false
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
    ui.add_sized([96.0, 32.0], egui::Button::new(RichText::new(t).size(13.0)))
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
            let (track, _) = ui.allocate_exact_size(Vec2::new(track_w, 5.0), egui::Sense::hover());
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
                ui.painter().rect_filled(rect, 1.0, *color);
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
        self.poll_tray(ctx);
        // Close (X) → hide to tray; only tray「退出」really quits.
        if ctx.input(|i| i.viewport().close_requested()) {
            if !self.exit_requested {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                self.hidden_to_tray = true;
                self.note = "已最小化到托盘 · 右键托盘可退出".into();
            }
        }
        self.poll_daemon_job();
        self.poll_protect_job();
        let before = self.hist.len();
        // Keep charts/status alive even during UAC job (was freezing + showing offline)
        self.poll();
        if self.status.is_none() && !self.daemon_job_busy {
            self.ensure_daemon_online();
        }
        let repaint = if self.hidden_to_tray {
            // Still poll daemon while hidden, but slower
            Duration::from_millis(1000)
        } else if self.daemon_job_busy || self.deploy_busy {
            Duration::from_millis(300)
        } else {
            Duration::from_millis(self.cfg.sample_period_ms().max(200))
        };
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
            let w_line: Vec<[f64; 2]> = self.hist.iter().map(|p| [p.t_unix, p.write_mb]).collect();
            let r_line: Vec<[f64; 2]> = self.hist.iter().map(|p| [p.t_unix, p.read_mb]).collect();
            plot_time(
                ui,
                "disk",
                chart_h,
                vec![(RED, "写盘".into(), w_line), (BLUE, "读盘".into(), r_line)],
                "MB/s",
            );
        });

        ui.add_space(12.0);

        card().show(ui, |ui| {
            let (title, sub) = if s.etw_active {
                ("进程写盘", "ETW 实际磁盘 I/O · 固定时间窗")
            } else {
                ("进程 I/O 候选", "PDH 逻辑写 I/O · 非物理盘字节")
            };
            section_title(ui, title, sub);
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
            let (title, sub) = if s.etw_active {
                ("进程读盘", "ETW 实际磁盘 I/O · 固定时间窗")
            } else {
                ("进程 I/O 候选", "PDH 逻辑读 I/O · 非物理盘字节")
            };
            section_title(ui, title, sub);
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
            let (title, sub) = if s.etw_active {
                ("当前磁盘进程", "ETW 实际字节")
            } else {
                ("当前 I/O 候选", "PDH 逻辑 I/O")
            };
            section_title(ui, title, sub);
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
        let etw_exact = self
            .status
            .as_ref()
            .map(|status| status.etw_active)
            .unwrap_or(false);
        let rank_note = if etw_exact {
            "物理盘累计 · 进程=ETW 内核 DiskIO 精确归因"
        } else {
            "物理盘累计 · 进程=保守估算（其余计入未归因）"
        };
        let rank_sub = if etw_exact {
            "ETW 累计"
        } else {
            "保守估算"
        };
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
            ui.label(RichText::new(rank_note).size(12.0).color(MUTED));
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
                    ui.label(
                        RichText::new(format!("未归因 {}", fmt_mb(self.rank.unattributed_w_mb)))
                            .size(12.0)
                            .color(MUTED),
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
                    ui.label(
                        RichText::new(format!("未归因 {}", fmt_mb(self.rank.unattributed_r_mb)))
                            .size(12.0)
                            .color(MUTED),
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
                rank_list_card(ui, "写盘排行", rank_sub, &writers, max_w, RED);
            });
            cols[1].push_id("rank_r", |ui| {
                rank_list_card(ui, "读盘排行", rank_sub, &readers, max_r, BLUE);
            });
        });
    }

    fn page_wl(&mut self, ui: &mut egui::Ui) {
        card().show(ui, |ui| {
            section_title(ui, "白名单", "列表中的进程不会弹出告警");
            ui.horizontal(|ui| {
                ui.add_sized(
                    [240.0, 32.0],
                    egui::TextEdit::singleline(&mut self.wl_input)
                        .hint_text("输入进程名，例如 chrome"),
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
                    ui.label(
                        RichText::new("添加后，对应进程的告警将被静默")
                            .size(12.0)
                            .color(MUTED),
                    );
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
                            if ui
                                .add_sized([72.0, 28.0], egui::Button::new("移除"))
                                .clicked()
                            {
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
        let (ram_tool, ram_drive) = self
            .status
            .as_ref()
            .map(|s| (s.ram_tool.clone(), s.ram_drive_ready))
            .unwrap_or_else(|| (String::new(), false));
        // offline fallback probe (same paths as daemon)
        let (ram_tool, ram_drive) = if self.status.is_none() {
            detect_ram_tool_local()
        } else {
            (ram_tool, ram_drive)
        };

        card().show(ui, |ui| {
            section_title(ui, "Codex", "");
            ui.horizontal(|ui| {
                let st = if running {
                    ("Codex 运行中", GREEN)
                } else {
                    ("Codex 未运行", MUTED)
                };
                ui.label(RichText::new(st.0).size(12.0).color(st.1));
                ui.add_space(12.0);
                let ram = if logs_ram {
                    ("防护已开", GREEN)
                } else {
                    ("防护未开", AMBER)
                };
                ui.label(RichText::new(ram.0).size(12.0).color(ram.1));
            });
            ui.add_space(10.0);
            // RAM tool row
            ui.horizontal(|ui| {
                if ram_tool.is_empty() {
                    ui.label(RichText::new("内存盘工具：未安装").size(13.0).color(RED));
                    ui.label(
                        RichText::new("（一键部署会 winget 装 OSFMount）")
                            .size(12.0)
                            .color(MUTED),
                    );
                } else {
                    ui.label(
                        RichText::new(format!("内存盘工具：{ram_tool}"))
                            .size(13.0)
                            .color(GREEN),
                    );
                    ui.add_space(12.0);
                    if ram_drive {
                        ui.label(RichText::new("R: 已挂载").size(12.0).color(GREEN));
                    } else {
                        ui.label(
                            RichText::new("R: 未挂载（部署/登录 Ensure 会建盘）")
                                .size(12.0)
                                .color(AMBER),
                        );
                    }
                }
            });
            ui.add_space(12.0);
            ui.label(
                RichText::new(
                    "只把 logs_*.sqlite 链到真内存盘，减少 SSD 擦写；并包装 codex 启动。",
                )
                .size(12.0)
                .color(MUTED),
            );
            ui.label(
                RichText::new("建盘会弹 UAC，必须点「是」。请先关掉所有 Codex。")
                    .size(12.0)
                    .color(MUTED),
            );
            ui.add_space(12.0);
            ui.horizontal(|ui| {
                let deploy_label = if self.deploy_busy {
                    "部署中…"
                } else if ram_tool.is_empty() {
                    "安装工具并部署"
                } else if !ram_drive || !logs_ram {
                    "一键部署"
                } else {
                    "重新部署"
                };
                if btn_pri(ui, deploy_label).clicked() && !self.deploy_busy {
                    self.ask_deploy_protect = true;
                }
                ui.add_space(8.0);
                if btn(ui, "撤销").clicked() && !self.deploy_busy {
                    self.ask_undeploy_protect = true;
                }
                ui.add_space(8.0);
                let dismount_label = if self.dismount_busy { "卸盘中…" } else { "卸下内存盘" };
                let dismount_enabled = !self.deploy_busy && !self.dismount_busy && ram_drive;
                ui.add_enabled_ui(dismount_enabled, |ui| {
                    if btn(ui, dismount_label).clicked() {
                        self.ask_dismount_ram = true;
                    }
                });
            });
            if !self.codex_note.is_empty() {
                ui.add_space(12.0);
                let col = if self.codex_note_err { RED } else { GREEN };
                ui.label(
                    RichText::new(if self.codex_note_err {
                        "部署结果（可滚动）· 完整日志 %LOCALAPPDATA%\\ACDF\\last-deploy.log"
                    } else {
                        "部署结果"
                    })
                    .size(12.0)
                    .color(MUTED),
                );
                let note = self.codex_note.clone();
                egui::ScrollArea::vertical()
                    .id_salt("codex_deploy_log")
                    .max_height(240.0)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.set_min_width(ui.available_width());
                        ui.add(
                            egui::Label::new(
                                RichText::new(&note).size(12.0).color(col).monospace(),
                            )
                            .wrap(),
                        );
                    });
                if self.codex_note_err {
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        if btn(ui, "打开完整日志").clicked() {
                            let p = self.cfg.data_dir.join("last-deploy.log");
                            let _ = Command::new("explorer")
                                .arg(format!("/select,{}", p.to_string_lossy()))
                                .spawn();
                        }
                        if btn(ui, "复制错误").clicked() {
                            ui.ctx().copy_text(self.codex_note.clone());
                            self.note = "已复制到剪贴板".into();
                        }
                    });
                }
            }
        });

        ui.add_space(14.0);
        // --- ACDF guardian: daemon-controlled, Frida remains isolated in its worker. ---
        card().show(ui, |ui| {
            section_title(ui, "ACDF 守护器", "自动覆盖全部 Codex · 独立进程");
            ui.label(
                RichText::new("实验模式：对 .codex\\logs_*.sqlite* 写入返回假成功；SQLite 多进程可能临时出现 I/O 错误。")
                    .size(12.0)
                    .color(AMBER),
            );
            let guardian = self.status.as_ref().map(|s| s.guardian.clone()).unwrap_or_default();
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let total = guardian.codex_pids.len();
                let covered = guardian.attached_pids.len();
                let (text, color) = if guardian.enabled && guardian.running && total == 0 {
                    ("运行中 · 等待 Codex".to_string(), GREEN)
                } else if guardian.enabled && guardian.running && covered == total {
                    (format!("已覆盖 {covered}/{total} 个 Codex"), GREEN)
                } else if guardian.enabled && guardian.running {
                    (format!("正在覆盖 {covered}/{total} 个 Codex"), AMBER)
                } else if guardian.enabled {
                    ("已启用 · guardian 未运行".to_string(), RED)
                } else {
                    ("未启用".to_string(), MUTED)
                };
                ui.label(RichText::new(text).size(12.0).color(color));
            });
            ui.add_space(8.0);
            ui.label(
                RichText::new(format!(
                    "累计阻止主机写调用 {} 次 · {:.2} MiB\n抑制刷新 {} 次 · 匹配句柄 {} 次 · 挂载会话 {} 次\n当前跟踪 {} 个句柄（这些数字不是 SSD 物理 NAND 擦除次数）",
                    guardian.dropped_write_calls,
                    guardian.dropped_bytes as f64 / 1048576.0,
                    guardian.suppressed_flush_calls,
                    guardian.matched_handles,
                    guardian.attach_sessions,
                    guardian.tracked_handles,
                ))
                .size(13.0)
                .color(TEXT),
            );
            if let Some(error) = guardian.last_error.as_deref() {
                ui.add_space(6.0);
                ui.label(RichText::new(error).size(11.0).color(RED));
            }
            ui.add_space(10.0);
            ui.horizontal(|ui| {
                if guardian.enabled {
                    if btn(ui, "停止 ACDF 守护器").clicked() {
                        self.set_guardian(false);
                    }
                } else if btn_pri(ui, "启用 ACDF 守护器").clicked() {
                    self.set_guardian(true);
                }
                ui.add_space(8.0);
                if btn(ui, "监视 logs 大小").clicked() {
                    self.start_measure_logs();
                }
                ui.add_space(8.0);
                if btn(ui, "打开实验目录").clicked() {
                    if let Some(dir) = find_exp_hook_dir() {
                        let _ = Command::new("explorer").arg(dir.to_string_lossy().as_ref()).spawn();
                    } else {
                        self.hook_err = true;
                        self.hook_note =
                            "找不到 tools/exp-write-hook（请从 DiskWatch 源码树运行 GUI）".into();
                    }
                }
            });
            if !self.hook_note.is_empty() {
                ui.add_space(10.0);
                let col = if self.hook_err { RED } else { GREEN };
                ui.label(RichText::new(&self.hook_note).size(12.0).color(col));
            }
        });
    }

    fn set_guardian(&mut self, enabled: bool) {
        match rpc(Request::SetGuardian { enabled }) {
            Ok(response) if response.ok => {
                self.hook_err = false;
                self.cfg.codex_hook_enabled = enabled;
                self.settings.codex_hook_enabled = enabled;
                self.hook_note = if enabled {
                    "ACDF 守护器已启用；daemon 将自动覆盖全部 Codex。".into()
                } else {
                    "ACDF 守护器已停止。".into()
                };
                self.last_poll = Instant::now() - Duration::from_secs(5);
            }
            Ok(response) => {
                self.hook_err = true;
                self.hook_note = response.error.unwrap_or_else(|| "daemon 拒绝请求".into());
            }
            Err(error) => {
                self.hook_err = true;
                self.hook_note = format!("无法控制 guardian: {error}");
            }
        }
    }

    fn start_measure_logs(&mut self) {
        let Some(dir) = find_exp_hook_dir() else {
            self.hook_err = true;
            self.hook_note = "找不到 exp-write-hook".into();
            return;
        };
        let script = dir.join("measure-logs.ps1");
        let pwsh = which_pwsh();
        #[cfg(windows)]
        use std::os::windows::process::CommandExt;
        let mut cmd = Command::new(&pwsh);
        cmd.args([
            "-NoProfile",
            "-ExecutionPolicy",
            "Bypass",
            "-File",
            script.to_string_lossy().as_ref(),
            "-Watch",
        ]);
        #[cfg(windows)]
        cmd.creation_flags(0x0000_0010);
        match cmd.spawn() {
            Ok(_) => {
                self.hook_err = false;
                self.hook_note = "已打开 logs 大小监视窗口（-Watch）。".into();
            }
            Err(e) => {
                self.hook_err = true;
                self.hook_note = format!("监视启动失败: {e}");
            }
        }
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
        if self.daemon_job_busy {
            self.settings_note = "daemon 操作进行中…".into();
            return;
        }
        self.settings.sample_interval_ms = self.settings.sample_interval_ms.clamp(200, 10_000);
        self.settings.write_sustain_sec = self.settings.write_sustain_sec.max(1);
        self.settings.read_sustain_sec = self.settings.read_sustain_sec.max(1);
        self.settings.cooldown_sec = self.settings.cooldown_sec.max(5);

        let etw_changed = self.settings.etw_disk != self.cfg.etw_disk;
        let etw_on_but_dead =
            self.settings.etw_disk && self.status.as_ref().map(|s| !s.etw_active).unwrap_or(true);
        let want_etw = self.settings.etw_disk;

        match rpc(Request::SaveConfig {
            config: self.settings.clone(),
        }) {
            Ok(r) if r.ok => {
                self.cfg = self.settings.clone();
                self.settings_dirty = false;
            }
            Ok(r) => {
                self.settings_note = r.error.unwrap_or_else(|| "保存失败".into());
                return;
            }
            Err(_) => match self.settings.save() {
                Ok(()) => {
                    self.cfg = self.settings.clone();
                    self.settings_dirty = false;
                }
                Err(e) => {
                    self.settings_note = format!("保存失败: {e}");
                    return;
                }
            },
        }

        // Checking ETW = fully auto: UAC once + Highest logon task + start (no manual script).
        // Also re-run if already on but ETW dead / task never registered.
        if want_etw && (etw_changed || etw_on_but_dead) {
            self.begin_etw_permanent_autostart(true);
        } else if !want_etw && etw_changed {
            self.begin_etw_permanent_autostart(false);
        } else {
            self.note = "设置已保存".into();
            self.settings_note = "已保存".into();
            self.last_poll = Instant::now() - Duration::from_secs(5);
        }
    }

    fn page_settings(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if btn(ui, "重新加载").clicked() {
                self.load_settings_from_daemon();
            }
            ui.add_space(8.0);
            let save_lab = if self.daemon_job_busy {
                "处理中…"
            } else {
                "保存"
            };
            if btn_pri(ui, save_lab).clicked() && !self.daemon_job_busy {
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
        ui.add_space(10.0);

        let mut dirty = false;
        let full = ui.available_width();
        let gap = 12.0;
        let half = ((full - gap) * 0.5).max(280.0);

        ui.horizontal_top(|ui| {
            ui.allocate_ui_with_layout(
                Vec2::new(half, 0.0),
                egui::Layout::top_down(egui::Align::Min).with_cross_justify(true),
                |ui| {
                    ui.set_min_width(half);
                    ui.set_max_width(half);
                    card().show(ui, |ui| {
                        section_title(ui, "采样与冷却", "");
                        let mut ms = self.settings.sample_interval_ms as f32;
                        let mut cd = self.settings.cooldown_sec as f32;
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.label(RichText::new("采样").size(12.0).color(MUTED));
                                if ui
                                    .add(
                                        egui::Slider::new(&mut ms, 200.0..=2000.0)
                                            .suffix(" ms")
                                            .min_decimals(0),
                                    )
                                    .changed()
                                {
                                    self.settings.sample_interval_ms = ms.round() as u32;
                                    dirty = true;
                                }
                            });
                            ui.add_space(10.0);
                            ui.vertical(|ui| {
                                ui.label(RichText::new("冷却").size(12.0).color(MUTED));
                                if ui
                                    .add(egui::Slider::new(&mut cd, 10.0..=600.0).suffix(" s"))
                                    .changed()
                                {
                                    self.settings.cooldown_sec = cd.round() as u32;
                                    dirty = true;
                                }
                            });
                        });
                    });
                    ui.add_space(8.0);
                    card().show(ui, |ui| {
                        section_title(ui, "告警阈值", "超阈并持续");
                        let mut wb =
                            (self.settings.write_bytes_threshold as f64) / (1024.0 * 1024.0);
                        let mut wi = self.settings.write_iops_threshold as f32;
                        let mut ws = self.settings.write_sustain_sec as f32;
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.label(RichText::new("写盘").size(12.0).color(MUTED));
                                if ui
                                    .add(egui::Slider::new(&mut wb, 1.0..=200.0).suffix(" MB/s"))
                                    .changed()
                                {
                                    self.settings.write_bytes_threshold =
                                        (wb * 1024.0 * 1024.0).round() as u64;
                                    dirty = true;
                                }
                            });
                            ui.add_space(8.0);
                            ui.vertical(|ui| {
                                ui.label(RichText::new("IOPS").size(12.0).color(MUTED));
                                if ui
                                    .add(egui::Slider::new(&mut wi, 50.0..=5000.0).suffix("/s"))
                                    .changed()
                                {
                                    self.settings.write_iops_threshold = f64::from(wi);
                                    dirty = true;
                                }
                            });
                            ui.add_space(8.0);
                            ui.vertical(|ui| {
                                ui.label(RichText::new("持续").size(12.0).color(MUTED));
                                if ui
                                    .add(egui::Slider::new(&mut ws, 1.0..=30.0).suffix(" s"))
                                    .changed()
                                {
                                    self.settings.write_sustain_sec = ws.round() as u32;
                                    dirty = true;
                                }
                            });
                        });
                        ui.add_space(6.0);
                        let mut rb =
                            (self.settings.read_bytes_threshold as f64) / (1024.0 * 1024.0);
                        let mut rs = self.settings.read_sustain_sec as f32;
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.label(RichText::new("扫盘").size(12.0).color(MUTED));
                                if ui
                                    .add(egui::Slider::new(&mut rb, 5.0..=500.0).suffix(" MB/s"))
                                    .changed()
                                {
                                    self.settings.read_bytes_threshold =
                                        (rb * 1024.0 * 1024.0).round() as u64;
                                    dirty = true;
                                }
                            });
                            ui.add_space(8.0);
                            ui.vertical(|ui| {
                                ui.label(RichText::new("持续").size(12.0).color(MUTED));
                                if ui
                                    .add(egui::Slider::new(&mut rs, 1.0..=30.0).suffix(" s"))
                                    .changed()
                                {
                                    self.settings.read_sustain_sec = rs.round() as u32;
                                    dirty = true;
                                }
                            });
                        });
                    });
                    ui.add_space(8.0);
                    card().show(ui, |ui| {
                        section_title(
                            ui,
                            "单应用阈值",
                            "单个应用持续超标才报警",
                        );
                        let mut awb =
                            (self.settings.app_write_bytes_threshold as f64) / (1024.0 * 1024.0);
                        let mut arb =
                            (self.settings.app_read_bytes_threshold as f64) / (1024.0 * 1024.0);
                        let mut aratio = self.settings.app_read_write_ratio as f32;
                        ui.horizontal(|ui| {
                            ui.vertical(|ui| {
                                ui.label(RichText::new("单写").size(12.0).color(MUTED));
                                if ui
                                    .add(
                                        egui::Slider::new(&mut awb, 0.2..=50.0).suffix(" MB/s"),
                                    )
                                    .changed()
                                {
                                    self.settings.app_write_bytes_threshold =
                                        (awb * 1024.0 * 1024.0).round() as u64;
                                    dirty = true;
                                }
                            });
                            ui.add_space(10.0);
                            ui.vertical(|ui| {
                                ui.label(RichText::new("单读").size(12.0).color(MUTED));
                                if ui
                                    .add(
                                        egui::Slider::new(&mut arb, 1.0..=500.0).suffix(" MB/s"),
                                    )
                                    .changed()
                                {
                                    self.settings.app_read_bytes_threshold =
                                        (arb * 1024.0 * 1024.0).round() as u64;
                                    dirty = true;
                                }
                            });
                        });
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("读/写比").size(12.0).color(MUTED));
                            if ui
                                .add(
                                    egui::Slider::new(&mut aratio, 1.0..=20.0)
                                        .min_decimals(1)
                                        .max_decimals(1),
                                )
                                .changed()
                            {
                                self.settings.app_read_write_ratio = f64::from(aratio);
                                dirty = true;
                            }
                        });
                        ui.label(
                            RichText::new("告警显示该应用持续期平均速度；持续秒数沿用上面的「持续」设置。")
                                .size(11.0)
                                .color(MUTED),
                        );
                    });
                },
            );

            ui.add_space(gap);

            ui.allocate_ui_with_layout(
                Vec2::new(half, 0.0),
                egui::Layout::top_down(egui::Align::Min).with_cross_justify(true),
                |ui| {
                    ui.set_min_width(half);
                    ui.set_max_width(half);
                    card().show(ui, |ui| {
                        section_title(ui, "功能开关", "保存可重启/弹 UAC");
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing.x = 14.0;
                            dirty |= ui
                                .checkbox(&mut self.settings.persist_stats, "告警落盘")
                                .on_hover_text("stats.jsonl")
                                .changed();
                            dirty |= ui
                                .checkbox(&mut self.settings.codex_notify, "Codex 提示")
                                .on_hover_text("仅提示 logs_*，不屏蔽")
                                .changed();
                            dirty |= ui
                                .checkbox(&mut self.settings.codex_logs_ram, "logs 防护")
                                .on_hover_text("Codex 页一键部署内存盘")
                                .changed();
                        });
                        ui.add_space(8.0);
                        ui.separator();
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            dirty |= ui
                                .checkbox(
                                    &mut self.settings.etw_disk,
                                    "ETW 磁盘（永久管理员自启）",
                                )
                                .on_hover_text(
                                    "勾选并保存：UAC 一次 → 登录任务 Highest，以后开机自动提权跑 ETW",
                                )
                                .changed();
                            if let Some(s) = &self.status {
                                let (txt, col) = if s.etw_active {
                                    (format!("运行中 · 事件 {}", s.etw_events), GREEN)
                                } else if s.etw_disk {
                                    ("未运行".into(), AMBER)
                                } else {
                                    ("关".into(), MUTED)
                                };
                                ui.label(RichText::new(txt).size(12.0).color(col));
                            }
                        });
                        ui.label(
                            RichText::new(
                                "保存时写入计划任务 ACDF-Monitor。取消勾选并保存 → 改回普通用户自启。",
                            )
                            .size(11.0)
                            .color(MUTED),
                        );
                    });
                    ui.add_space(8.0);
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
                },
            );
        });

        if dirty {
            self.settings_dirty = true;
        }
    }

    fn page_about(&mut self, ui: &mut egui::Ui) {
        card().show(ui, |ui| {
            ui.label(RichText::new(APP_NAME).size(20.0).strong());
            ui.label(RichText::new(APP_FULL_NAME).size(13.0).color(MUTED));
            ui.add_space(12.0);
            ui.label(format!("服务地址  {IPC_ADDR}"));
            ui.label(format!("数据目录  {}", self.cfg.data_dir.display()));
            ui.label(format!("采样  {} ms", self.cfg.sample_period_ms()));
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
                RichText::new("杀进程需 PID+进程名校验 · 设置可在线改阈值")
                    .size(12.0)
                    .color(MUTED),
            );
        });
    }

    fn start_protect_job(&mut self, undo: bool) {
        if self.deploy_busy {
            return;
        }
        self.deploy_busy = true;
        self.codex_note_err = false;
        self.codex_note = if undo {
            "正在撤销防护…".into()
        } else {
            "正在部署（可能含 winget/建盘，请稍候，可点 UAC）…".into()
        };
        let (tx, rx) = mpsc::channel();
        self.protect_job_rx = Some(rx);
        thread::spawn(move || {
            // 10 min: winget install + RAM volume + symlink
            let r = rpc_timeout(
                Request::DeployCodexProtect { undo },
                Duration::from_secs(5),
                Duration::from_secs(600),
            );
            let _ = tx.send((undo, r));
        });
    }

    fn start_dismount_job(&mut self) {
        if self.dismount_busy || self.deploy_busy {
            return;
        }
        self.dismount_busy = true;
        self.codex_note_err = false;
        self.codex_note = "正在卸下内存盘…".into();
        let (tx, rx) = mpsc::channel();
        self.protect_job_rx = Some(rx);
        thread::spawn(move || {
            // dismount generally < 10s; allow generous buffer for slow driver IO
            let r = rpc_timeout(
                Request::DismountRamDisk,
                Duration::from_secs(5),
                Duration::from_secs(60),
            );
            let _ = tx.send((false, r));
        });
    }

    fn poll_protect_job(&mut self) {
        let Some(rx) = self.protect_job_rx.as_ref() else {
            return;
        };
        match rx.try_recv() {
            Ok((undo, res)) => {
                self.protect_job_rx = None;
                let was_dismount = self.dismount_busy;
                self.deploy_busy = false;
                self.dismount_busy = false;
                match res {
                    Ok(r) if r.ok => {
                        self.codex_note_err = false;
                        self.codex_note = r.message.unwrap_or_else(|| {
                            if was_dismount {
                                "已卸下内存盘".into()
                            } else if undo {
                                "已撤销".into()
                            } else {
                                "防护已部署".into()
                            }
                        });
                        if !was_dismount {
                            self.cfg.codex_logs_ram = !undo;
                            let _ = self.cfg.save();
                        }
                    }
                    Ok(r) => {
                        self.codex_note_err = true;
                        self.codex_note = r.error.unwrap_or_else(|| "操作失败".into());
                    }
                    Err(e) => {
                        self.codex_note_err = true;
                        let log_name = if was_dismount { "last-dismount.log" } else { "last-deploy.log" };
                        self.codex_note = format!(
                            "{e}\n\n提示: daemon 需在听 17865；操作很慢时请等 UAC，勿连点。\n完整日志: %LOCALAPPDATA%\\ACDF\\{log_name}"
                        );
                    }
                }
                self.last_poll = Instant::now() - Duration::from_secs(5);
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.protect_job_rx = None;
                self.deploy_busy = false;
                self.dismount_busy = false;
                self.codex_note_err = true;
                self.codex_note = "后台线程异常退出".into();
            }
        }
    }

    fn modals(&mut self, ctx: &egui::Context) {
        if self.ask_deploy_protect {
            egui::Window::new("部署 Codex 防护")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.set_min_width(420.0);
                    ui.label("只链 logs_*.sqlite 到真内存盘。");
                    ui.label("· 未检测到工具 → winget 安装 OSFMount");
                    ui.label("· 建 >=256MB 内存盘（OSFMount 需管理员/UAC）· 包装 codex");
                    ui.label(
                        RichText::new("请先关掉 Codex。会弹 UAC，需点「是」。失败不会假装成功。")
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
                            self.start_protect_job(false);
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
                    ui.label("关闭 logs 链接、登录任务、PATH 包装，并尝试还原快捷方式。");
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if btn(ui, "取消").clicked() {
                            self.ask_undeploy_protect = false;
                        }
                        if btn_pri(ui, "确认撤销").clicked() {
                            self.ask_undeploy_protect = false;
                            self.start_protect_job(true);
                        }
                    });
                });
        }
        if self.ask_dismount_ram {
            egui::Window::new("卸下内存盘")
                .collapsible(false)
                .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
                .show(ctx, |ui| {
                    ui.set_min_width(420.0);
                    ui.label("立刻卸下 R: 内存盘。盘上数据将丢失（RAM 盘是易失的）。");
                            ui.label("logs_*.sqlite 的软链接不会被改动：若未被「撤销」还原，盘挂了之后链接会悬空，直到下次「重新部署」自动重建。");
                            ui.label("如需同时恢复 logs 落盘到 SSD，请改用「撤销」按钮。");
                            ui.add_space(8.0);
                            ui.horizontal(|ui| {
                                if btn(ui, "取消").clicked() {
                                    self.ask_dismount_ram = false;
                                }
                                if btn_pri(ui, "确认卸下").clicked() {
                                    self.ask_dismount_ram = false;
                                    self.start_dismount_job();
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
