//! Application state, daemon polling, background jobs, and the window shell.

use disk_watch_core::{tr, Config, RankSnapshot, Request, Response, StatusSnapshot};
use eframe::egui::{self, Frame, Margin, Vec2};
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::process::Child;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use crate::alerts::human_alert;
use crate::ipc::rpc;
use crate::sysenv::{
    find_daemon, powershell_encoded_command, run_powershell_encoded_elevated,
    run_powershell_encoded_hidden, start_daemon_for_mode, startup_setup_script,
    startup_tasks_need_reconcile, MONITOR_TASK_NAME,
};
use crate::theme as t;
use crate::tray::{TrayCommand, TrayController, TrayWake};
use crate::ui::shell;
use crate::ui::widgets::Tone;

/// Visible sliding window (seconds). Older samples are dropped — no axis squeeze.
pub const WINDOW_SEC: f64 = 180.0;
const HIST: usize = 200; // slightly > window for edge samples
pub const TOP_N: usize = 5;
pub const RANK_N: usize = 15;
const RANK_WINDOWS: [Option<u64>; 6] = [
    Some(60 * 60),
    Some(6 * 60 * 60),
    Some(24 * 60 * 60),
    Some(3 * 24 * 60 * 60),
    Some(7 * 24 * 60 * 60),
    None,
];

struct WakeOnDrop(Arc<TrayWake>);

impl Drop for WakeOnDrop {
    fn drop(&mut self) {
        self.0.wake();
    }
}

pub(crate) fn rank_window_seconds(index: usize) -> Option<u64> {
    RANK_WINDOWS.get(index).copied().unwrap_or(None)
}

fn rank_request(index: usize) -> Request {
    match rank_window_seconds(index) {
        Some(window_sec) => Request::RankWindow { window_sec },
        None => Request::Rank,
    }
}

/// Background daemon restart / elevate finished.
pub struct DaemonJobDone {
    pub note: String,
    pub settings_note: String,
}

struct SilentJob {
    previous: bool,
    desired: bool,
}

#[derive(Clone)]
pub struct Sample {
    /// Unix seconds (wall clock) for the real-time axis.
    pub t_unix: f64,
    pub write_mb: f64,
    pub read_mb: f64,
    pub iops: f64,
    pub tops_w: HashMap<String, f64>,
    pub tops_r: HashMap<String, f64>,
}

pub struct AlertRow {
    pub head: String,
    pub detail: String,
    /// Scope-qualified title (per-app versus whole-disk). Shown on hover, where
    /// it disambiguates the raw daemon line.
    pub title: &'static str,
    pub raw: String,
    pub event_id: Option<String>,
    pub at: Instant,
    pub is_write: bool,
}

#[derive(PartialEq, Clone, Copy)]
pub enum Tab {
    Monitor,
    Rank,
    Whitelist,
    Codex,
    Settings,
    About,
}

impl Tab {
    pub const ALL: [Tab; 6] = [
        Tab::Monitor,
        Tab::Rank,
        Tab::Whitelist,
        Tab::Codex,
        Tab::Settings,
        Tab::About,
    ];

    /// Nav-rail labels, in [`Tab::ALL`] order.
    pub fn labels() -> [&'static str; 6] {
        [
            tr!("监控", "Monitor"),
            tr!("排行", "Ranking"),
            tr!("白名单", "Whitelist"),
            "Codex",
            tr!("设置", "Settings"),
            tr!("关于", "About"),
        ]
    }

    fn index(self) -> usize {
        Self::ALL.iter().position(|t| *t == self).unwrap_or(0)
    }

    /// Page title and the single line that explains what the page is for. This
    /// replaces the paragraphs that used to sit inside each panel.
    pub fn heading(self) -> (&'static str, &'static str) {
        match self {
            Tab::Monitor => (
                tr!("实时监控", "Live monitor"),
                tr!(
                    "物理盘吞吐、进程归因与最近告警",
                    "Physical-disk throughput, per-process attribution and recent alerts"
                ),
            ),
            Tab::Rank => (
                tr!("累计排行", "Ranking"),
                tr!(
                    "自上次清零以来的读写总量与进程归因",
                    "Totals since the last reset, attributed per process"
                ),
            ),
            Tab::Whitelist => (
                tr!("白名单", "Whitelist"),
                tr!(
                    "列表中的进程不会触发告警通知",
                    "Processes on this list never raise a notification"
                ),
            ),
            Tab::Codex => (
                tr!("Codex 防护", "Codex protection"),
                tr!(
                    "内存盘日志重定向与 SQLite 日志拦截",
                    "RAM-disk log redirection and SQLite log interception"
                ),
            ),
            Tab::Settings => (
                tr!("设置", "Settings"),
                tr!(
                    "阈值、采样、启动项与 ETW 权限",
                    "Thresholds, sampling, startup and ETW rights"
                ),
            ),
            Tab::About => (
                tr!("关于", "About"),
                tr!("版本、路径与运行环境", "Version, paths and runtime"),
            ),
        }
    }
}

/// Transient bottom-right message. Replaces the permanent status text that used
/// to be squeezed into the header bar.
pub struct Toast {
    pub text: String,
    pub tone: Tone,
    pub born: Instant,
}

pub struct App {
    pub status: Option<StatusSnapshot>,
    pub err: Option<String>,
    last_poll: Instant,
    status_poll_rx: Option<Receiver<Result<Response, String>>>,
    last_daemon_start_attempt: Instant,
    pub tab: Tab,
    pub tab_since: Instant,
    pub wl_input: String,
    pub toast: Option<Toast>,
    pub ask_deploy_protect: bool,
    pub ask_undeploy_protect: bool,
    pub ask_dismount_ram: bool,
    pub deploy_busy: bool,
    pub codex_note: String,
    pub codex_note_err: bool,
    pub child: Option<Child>,
    pub cfg: Config,
    /// Editable copy for the Settings page.
    pub settings: Config,
    pub settings_dirty: bool,
    pub settings_note: String,
    /// Non-blocking daemon restart/elevate (keeps UI responsive, no console flash).
    daemon_job_rx: Option<Receiver<DaemonJobDone>>,
    pub daemon_job_busy: bool,
    daemon_job_started: Option<Instant>,
    /// Background DeployCodexProtect (winget can take minutes — must not block
    /// the UI thread). The tuple is (is_undo_job, response); DismountRamDisk
    /// shares the channel and is distinguished by `dismount_busy`.
    protect_job_rx: Option<Receiver<(bool, Result<Response, String>)>>,
    pub dismount_busy: bool,
    pub hook_note: String,
    pub hook_err: bool,
    pub hist: VecDeque<Sample>,
    pub series_w: Vec<String>,
    pub series_r: Vec<String>,
    pub alerts: VecDeque<AlertRow>,
    last_raw: Option<String>,
    last_sample_t: Option<f64>,
    /// Persistent rank from the daemon (`%LOCALAPPDATA%\ACDF\rank.json`).
    pub rank: RankSnapshot,
    /// 0=1h, 1=6h, 2=24h, 3=3d, 4=7d, 5=lifetime.
    pub rank_window: usize,
    /// A newly selected range must not render the previous range's snapshot.
    pub rank_loading: bool,
    /// Drives the data fade after the matching snapshot arrives.
    pub rank_transition_since: Instant,
    last_rank_poll: Instant,
    rank_poll_rx: Option<Receiver<(Option<u64>, Result<Response, String>)>>,
    /// 0 = per-process writes, 1 = per-process reads. A segmented switch instead
    /// of two stacked charts halves the monitor page's height.
    pub proc_chart: usize,
    /// System tray (close window -> hide; tray -> show / quit).
    pub tray: TrayController,
    /// Last silent-mode value pushed to the tray menu. The status poll runs at
    /// 2 Hz; re-asserting the check mark on every tick fought the native menu
    /// state and made a freshly toggled check mark disappear.
    tray_silent_shown: bool,
    /// After a local toggle the GUI is authoritative for a moment, so a status
    /// snapshot that has not yet round-tripped cannot revert the check mark.
    silent_hold_until: Option<Instant>,
    silent_job: Option<SilentJob>,
    /// True only when the user chose 退出 from the tray (or the OS forced quit).
    pub exit_requested: bool,
    /// Window currently hidden to the tray.
    pub hidden_to_tray: bool,
}

impl App {
    pub fn new(ctx: &egui::Context, tray: Option<TrayController>) -> Self {
        let mut cfg = Config::load().unwrap_or_default();
        disk_watch_core::i18n::set_lang(cfg.language);
        let _ = cfg.ensure_dirs();
        let tray = tray.unwrap_or_else(|| {
            let tray = TrayController::new(Some(ctx), cfg.silent_mode);
            tray.start_external_show_listener();
            tray
        });
        let pending_silent = tray.pending_silent();
        if let Some(desired) = pending_silent {
            cfg.silent_mode = desired;
        }
        let silent_at_start = cfg.silent_mode;
        tray.wake.attach_context(ctx);
        // eframe created the (still invisible) window before running this
        // creator; pin its HWND so tray Show can force native visibility even
        // if the first painted frame stalls.
        tray.attach_native_window();
        tray.set_silent(silent_at_start);
        let now = Instant::now();
        let last_poll = now.checked_sub(Duration::from_secs(5)).unwrap_or(now);
        let now = Instant::now();
        let last_daemon_start_attempt = now.checked_sub(Duration::from_secs(10)).unwrap_or(now);
        let now = Instant::now();
        let last_rank_poll = now.checked_sub(Duration::from_secs(30)).unwrap_or(now);

        Self {
            status: None,
            err: None,
            last_poll,
            status_poll_rx: None,
            last_daemon_start_attempt,
            tab: Tab::Monitor,
            tab_since: Instant::now(),
            wl_input: String::new(),
            toast: None,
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
            rank_window: 2,
            rank_loading: true,
            rank_transition_since: Instant::now(),
            last_rank_poll,
            rank_poll_rx: None,
            proc_chart: 0,
            tray,
            tray_silent_shown: silent_at_start,
            silent_hold_until: None,
            silent_job: pending_silent.map(|desired| SilentJob {
                previous: !desired,
                desired,
            }),
            exit_requested: false,
            hidden_to_tray: false,
        }
    }

    /// Push silent mode to the tray only when it actually changes.
    fn sync_tray_silent(&mut self, silent: bool) {
        if self.tray_silent_shown != silent {
            self.tray.set_silent(silent);
            self.tray_silent_shown = silent;
        }
    }

    fn silent_hold_active(&self) -> bool {
        self.silent_job.is_some()
            || self
                .silent_hold_until
                .map(|t| Instant::now() < t)
                .unwrap_or(false)
    }

    // ── toasts ──────────────────────────────────────────────────────────────

    pub fn say(&mut self, text: impl Into<String>) {
        self.push_toast(text, Tone::Info);
    }

    pub fn say_ok(&mut self, text: impl Into<String>) {
        self.push_toast(text, Tone::Ok);
    }

    pub fn say_warn(&mut self, text: impl Into<String>) {
        self.push_toast(text, Tone::Warn);
    }

    pub fn say_err(&mut self, text: impl Into<String>) {
        self.push_toast(text, Tone::Danger);
    }

    fn push_toast(&mut self, text: impl Into<String>, tone: Tone) {
        let text = text.into();
        if text.trim().is_empty() {
            return;
        }
        self.toast = Some(Toast {
            text,
            tone,
            born: Instant::now(),
        });
    }

    // ── sampling ────────────────────────────────────────────────────────────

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
            *tops_w.entry(p.name.clone()).or_insert(0.0) += p.write_mb_s;
        }
        let readers = if s.top_readers.is_empty() {
            s.top_writers.clone()
        } else {
            s.top_readers.clone()
        };
        for p in readers.iter().take(TOP_N) {
            *tops_r.entry(p.name.clone()).or_insert(0.0) += p.read_mb_s;
        }
        self.hist.push_back(Sample {
            t_unix,
            write_mb,
            read_mb,
            iops: s.write_iops,
            tops_w,
            tops_r,
        });
        // Drop anything older than the sliding window (lazy keep).
        let cut = t_unix - WINDOW_SEC;
        while self.hist.front().map(|p| p.t_unix < cut).unwrap_or(false) {
            self.hist.pop_front();
        }
        while self.hist.len() > HIST {
            self.hist.pop_front();
        }
        self.rerank_series();

        if s.recent_alerts.is_empty() {
            if let Some(raw) = &s.last_alert {
                self.upsert_alert(raw);
            }
        } else {
            // The daemon sends newest first; ingest oldest first so new rows
            // retain that order while existing episode rows update in place.
            for raw in s.recent_alerts.iter().rev() {
                self.upsert_alert(raw);
            }
        }
    }

    fn upsert_alert(&mut self, raw: &str) {
        let event_id = crate::alerts::alert_event_id(raw).map(str::to_owned);
        if let Some(event_id) = event_id.as_deref() {
            if let Some(row) = self
                .alerts
                .iter_mut()
                .find(|row| row.event_id.as_deref() == Some(event_id))
            {
                if row.raw != raw {
                    let (head, detail) = human_alert(raw);
                    row.head = head;
                    row.detail = detail;
                    row.title = crate::alerts::alert_title(raw);
                    row.raw = raw.to_owned();
                    row.is_write = crate::alerts::alert_is_write(raw);
                }
                self.last_raw = Some(raw.to_owned());
                return;
            }
        } else if self
            .alerts
            .iter()
            .any(|row| row.event_id.is_none() && row.raw == raw)
        {
            self.last_raw = Some(raw.to_owned());
            return;
        } else if self.last_raw.as_deref() == Some(raw) {
            return;
        }

        let (head, detail) = human_alert(raw);
        self.alerts.push_front(AlertRow {
            head,
            detail,
            title: crate::alerts::alert_title(raw),
            raw: raw.to_owned(),
            event_id,
            at: Instant::now(),
            is_write: crate::alerts::alert_is_write(raw),
        });
        while self.alerts.len() > 12 {
            self.alerts.pop_back();
        }
        self.last_raw = Some(raw.to_owned());
    }

    fn rerank_series(&mut self) {
        let mut peak_w: HashMap<String, f64> = HashMap::new();
        let mut peak_r: HashMap<String, f64> = HashMap::new();
        for p in &self.hist {
            for (n, v) in &p.tops_w {
                let e = peak_w.entry(n.clone()).or_insert(0.0);
                *e = e.max(*v);
            }
            for (n, v) in &p.tops_r {
                let e = peak_r.entry(n.clone()).or_insert(0.0);
                *e = e.max(*v);
            }
        }
        let mut vw: Vec<_> = peak_w.into_iter().collect();
        vw.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        self.series_w = vw.into_iter().take(TOP_N).map(|(n, _)| n).collect();
        let mut vr: Vec<_> = peak_r.into_iter().collect();
        vr.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
        self.series_r = vr.into_iter().take(TOP_N).map(|(n, _)| n).collect();
    }

    fn apply_status_poll(&mut self, result: Result<Response, String>) {
        match result {
            Ok(response) if response.ok => {
                let Some(mut status) = response.status else {
                    self.err = Some(
                        tr!(
                            "监控服务未返回状态",
                            "The monitor service returned no status"
                        )
                        .into(),
                    );
                    self.status = None;
                    return;
                };
                self.push(&status);
                // While a tray toggle is being saved, a stale daemon snapshot
                // must not roll the optimistic local state back.
                if self.silent_hold_active() {
                    status.silent_mode = self.cfg.silent_mode;
                } else {
                    self.cfg.silent_mode = status.silent_mode;
                    if !self.settings_dirty {
                        self.settings.silent_mode = status.silent_mode;
                    }
                    self.sync_tray_silent(status.silent_mode);
                }
                self.status = Some(status);
                self.err = None;
            }
            Ok(response) => {
                self.err = Some(response.error.unwrap_or_else(|| {
                    tr!(
                        "监控服务拒绝了状态请求",
                        "The monitor service refused the status request"
                    )
                    .into()
                }));
                self.status = None;
            }
            Err(error) => {
                self.err = Some(error);
                self.status = None;
            }
        }
    }

    fn finish_status_poll(&mut self) {
        let result = match self.status_poll_rx.as_ref().map(Receiver::try_recv) {
            Some(Ok(result)) => Some(result),
            Some(Err(TryRecvError::Disconnected)) => Some(Err(tr!(
                "状态查询任务意外中断",
                "The status query ended unexpectedly"
            )
            .into())),
            Some(Err(TryRecvError::Empty)) | None => None,
        };
        if let Some(result) = result {
            self.status_poll_rx = None;
            self.apply_status_poll(result);
        }
    }

    fn finish_rank_poll(&mut self) {
        let result = match self.rank_poll_rx.as_ref().map(Receiver::try_recv) {
            Some(Ok(result)) => Some(result),
            Some(Err(TryRecvError::Disconnected)) => None,
            Some(Err(TryRecvError::Empty)) | None => return,
        };
        self.rank_poll_rx = None;
        let Some((expected_window, Ok(response))) = result else {
            return;
        };
        if !response.ok || expected_window != rank_window_seconds(self.rank_window) {
            return;
        }
        let Some(rank) = response.rank else {
            return;
        };
        // Also catches an incompatible old daemon that ignores RankWindow.
        if rank.window_sec != expected_window {
            return;
        }
        let range_changed = self.rank_loading || self.rank.window_sec != rank.window_sec;
        self.rank = rank;
        self.rank_loading = false;
        if range_changed {
            self.rank_transition_since = Instant::now();
        }
    }

    fn poll(&mut self) {
        self.finish_status_poll();
        self.finish_rank_poll();

        // Routine IPC never runs on the render thread. In particular, a stale
        // daemon can consume the full socket timeout without delaying a frame.
        let period = Duration::from_millis(self.cfg.sample_period_ms().max(200));
        if self.status_poll_rx.is_none() && self.last_poll.elapsed() >= period {
            self.last_poll = Instant::now();
            let (tx, rx) = mpsc::channel();
            self.status_poll_rx = Some(rx);
            let wake = std::sync::Arc::clone(&self.tray.wake);
            thread::spawn(move || {
                let _ = tx.send(rpc(Request::Status));
                wake.wake();
            });
        }

        // Rank is heavier and changes slowly, so it gets its own worker.
        if self.rank_poll_rx.is_none() && self.last_rank_poll.elapsed() >= Duration::from_secs(3) {
            self.last_rank_poll = Instant::now();
            let rank_window = self.rank_window;
            let expected_window = rank_window_seconds(rank_window);
            let (tx, rx) = mpsc::channel();
            self.rank_poll_rx = Some(rx);
            let wake = std::sync::Arc::clone(&self.tray.wake);
            thread::spawn(move || {
                let result = rpc(rank_request(rank_window));
                let _ = tx.send((expected_window, result));
                wake.wake();
            });
        }
    }

    pub fn force_status_refresh(&mut self) {
        let now = Instant::now();
        self.last_poll = now.checked_sub(Duration::from_secs(5)).unwrap_or(now);
    }

    pub fn force_rank_refresh(&mut self) {
        let now = Instant::now();
        self.last_rank_poll = now.checked_sub(Duration::from_secs(30)).unwrap_or(now);
    }

    // ── tray ────────────────────────────────────────────────────────────────

    fn poll_tray(&mut self, ctx: &egui::Context) {
        while let Ok(command) = self.tray.events.try_recv() {
            match command {
                TrayCommand::Show => {
                    self.hidden_to_tray = false;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                    ctx.request_repaint();
                }
                TrayCommand::Quit => {
                    self.exit_requested = true;
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                TrayCommand::ToggleSilent => {
                    self.begin_silent_toggle();
                }
                TrayCommand::SilentPersisted { desired, result } => {
                    self.finish_silent_toggle(desired, result);
                }
            }
        }
    }

    fn set_silent_locally(&mut self, silent: bool) {
        self.cfg.silent_mode = silent;
        self.settings.silent_mode = silent;
        if let Some(status) = self.status.as_mut() {
            status.silent_mode = silent;
        }
        self.tray.set_silent(silent);
        self.tray_silent_shown = silent;
    }

    fn begin_silent_toggle(&mut self) {
        if self.silent_job.is_some() {
            self.tray.set_silent(self.cfg.silent_mode);
            return;
        }
        // muda has already flipped the native check mark. Derive the intent
        // from application state so the menu and config cannot disagree.
        let previous = self.cfg.silent_mode;
        let desired = !previous;
        self.silent_hold_until = Some(Instant::now() + Duration::from_secs(3));
        self.set_silent_locally(desired);
        self.silent_job = Some(SilentJob { previous, desired });
        self.tray.begin_silent_persist(desired);
    }

    fn finish_silent_toggle(&mut self, desired: bool, result: Result<(), String>) {
        let job = self.silent_job.take().unwrap_or(SilentJob {
            previous: !desired,
            desired,
        });
        self.tray.finish_silent_persist(desired, result.is_ok());
        match result {
            Ok(()) => {
                self.set_silent_locally(job.desired);
                self.silent_hold_until = Some(Instant::now() + Duration::from_secs(3));
                if job.desired {
                    self.say_warn(tr!(
                        "已开启静默模式 · 继续采集但不弹通知",
                        "Silent mode on · still measuring, no notifications"
                    ));
                } else {
                    self.say_ok(tr!("已关闭静默模式", "Silent mode off"));
                }
            }
            Err(error) => {
                self.set_silent_locally(job.previous);
                self.silent_hold_until = None;
                self.say_err(error);
            }
        }
    }

    // ── daemon lifecycle ────────────────────────────────────────────────────

    pub fn start_daemon(&mut self) {
        if self.status.is_some() {
            self.say(tr!("监控已在运行", "The monitor is already running"));
            return;
        }
        if self.status_poll_rx.is_some() {
            self.say(tr!(
                "正在检测监控状态，请稍候",
                "Checking the monitor state, one moment"
            ));
            return;
        }
        self.last_daemon_start_attempt = Instant::now();
        match start_daemon_for_mode(self.cfg.etw_disk) {
            Ok(child) => {
                self.child = child;
                if self.cfg.etw_disk {
                    self.say(tr!(
                        "已请求以管理员权限启动监控",
                        "Requested an elevated monitor start"
                    ));
                } else {
                    self.say_ok(tr!("监控已启动", "Monitor started"));
                }
                self.force_status_refresh();
            }
            Err(e) => self.say_err(e),
        }
    }

    /// If offline, start a normal-user daemon (ETW may soft-fail). Never leave
    /// the UI without a backend.
    fn ensure_daemon_online(&mut self) {
        if self.daemon_job_busy || self.status.is_some() || self.err.is_none() {
            return;
        }
        if self.last_daemon_start_attempt.elapsed() < Duration::from_secs(3) {
            return;
        }
        self.last_daemon_start_attempt = Instant::now();
        match start_daemon_for_mode(self.cfg.etw_disk) {
            Ok(child) => {
                self.child = child;
                self.force_status_refresh();
            }
            Err(error) => {
                if self.cfg.etw_disk {
                    self.say_warn(tr!(
                        format!(
                            "ETW 需要先在设置页保存一次并同意 UAC（{MONITOR_TASK_NAME}：{error}）"
                        ),
                        format!(
                            "ETW needs one Save on the Settings page plus a UAC prompt ({MONITOR_TASK_NAME}: {error})"
                        )
                    ));
                }
            }
        }
    }

    fn finish_daemon_job(&mut self, done: DaemonJobDone) {
        self.daemon_job_rx = None;
        self.daemon_job_busy = false;
        self.daemon_job_started = None;
        self.child = None;
        self.say(done.note);
        self.settings_note = done.settings_note;
        // ETW-enabled configurations must not race the Highest task with a
        // normal-user daemon: the latter would win the global mutex and make
        // every later task start fail with ETW access denied.
        if rpc(Request::Ping).is_err() {
            if let Ok(child) = start_daemon_for_mode(self.cfg.etw_disk) {
                self.child = child;
            }
        }
        self.force_status_refresh();
        self.poll();
        if let Some(s) = &self.status {
            if s.etw_active {
                self.settings_note = tr!(
                    format!("ETW 运行中 · 事件 {}", s.etw_events),
                    format!("ETW running · {} events", s.etw_events)
                );
            } else if self.cfg.etw_disk && s.running {
                let extra = s.etw_error.clone().unwrap_or_else(|| {
                    tr!(
                        "ETW 需要管理员权限，请保存设置并同意 UAC",
                        "ETW needs administrator rights: save the settings and accept UAC"
                    )
                    .into()
                });
                if self.settings_note.len() < 8 {
                    self.settings_note = extra;
                }
            }
        }
    }

    fn poll_daemon_job(&mut self) {
        // Safety: never stick busy forever (that used to freeze the UI and
        // leave the daemon dead).
        if self.daemon_job_busy {
            if let Some(t0) = self.daemon_job_started {
                if t0.elapsed() > Duration::from_secs(70) {
                    self.finish_daemon_job(DaemonJobDone {
                        note: tr!(
                            "配置超时 · 监控已重新启动",
                            "Configuration timed out · monitor restarted"
                        )
                        .into(),
                        settings_note: tr!(
                            "多半是 UAC 弹窗被取消了。请再点一次「保存」，并在弹窗里选「是」。",
                            "The UAC prompt was most likely dismissed. Press Save again and choose Yes."
                        )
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
                    note: tr!(
                        "配置意外中断 · 监控已恢复",
                        "Configuration was interrupted · monitor restored"
                    )
                    .into(),
                    settings_note: tr!(
                        "请再点一次「保存」；仍然不行就到监控页点「启动服务」。",
                        "Press Save again; if it still fails, use Start service on the Monitor page."
                    )
                    .into(),
                });
            }
        }
    }

    /// Reconcile the daemon and tray logon tasks with the saved settings.
    pub fn begin_startup_configuration(
        &mut self,
        etw_enabled: bool,
        tray_enabled: bool,
        require_elevation: bool,
    ) {
        if self.daemon_job_busy {
            return;
        }
        self.daemon_job_busy = true;
        self.daemon_job_started = Some(Instant::now());
        if require_elevation {
            self.say_warn(tr!(
                "正在配置启动项 · 请允许 UAC",
                "Configuring startup · accept the UAC prompt"
            ));
        } else {
            self.say(tr!("正在配置开机启动…", "Configuring autostart…"));
        }
        self.settings_note = tr!(
            "正在后台处理，界面可以继续操作",
            "Working in the background; the window stays usable"
        )
        .into();
        let (tx, rx) = mpsc::channel();
        self.daemon_job_rx = Some(rx);
        let daemon = find_daemon();
        let gui = std::env::current_exe().ok().filter(|path| path.is_file());
        let wake = Arc::clone(&self.tray.wake);
        thread::spawn(move || {
            let _wake_on_drop = WakeOnDrop(wake);
            let ensure_online = || {
                if rpc(Request::Ping).is_err() {
                    let _ = start_daemon_for_mode(etw_enabled);
                    thread::sleep(Duration::from_millis(600));
                }
            };

            let Some(daemon) = daemon else {
                ensure_online();
                let _ = tx.send(DaemonJobDone {
                    note: tr!(
                        "找不到监控程序 acdf-daemon.exe",
                        "acdf-daemon.exe not found"
                    )
                    .into(),
                    settings_note: tr!(
                        "请先完成一次 release 构建，再回来保存设置。",
                        "Run a release build first, then save the settings again."
                    )
                    .into(),
                });
                return;
            };
            let Some(gui) = gui else {
                ensure_online();
                let _ = tx.send(DaemonJobDone {
                    note: tr!("找不到 GUI 程序自身", "The GUI executable was not found").into(),
                    settings_note: tr!(
                        "无法登记开机启动，其余设置已经保存。",
                        "Autostart could not be registered; every other setting was saved."
                    )
                    .into(),
                });
                return;
            };

            let setup_script =
                startup_setup_script(etw_enabled, tray_enabled, require_elevation, &daemon, &gui);
            let encoded_command = powershell_encoded_command(&setup_script);
            let work_dir = daemon.parent().unwrap_or_else(|| Path::new("."));

            let setup_result = if require_elevation {
                run_powershell_encoded_elevated(&encoded_command, work_dir)
            } else {
                run_powershell_encoded_hidden(&encoded_command, work_dir)
            };
            if let Err(error) = setup_result {
                ensure_online();
                let _ = tx.send(DaemonJobDone {
                    note: if require_elevation {
                        tr!("需要管理员权限", "Administrator rights required").into()
                    } else {
                        tr!("启动项配置失败", "Autostart configuration failed").into()
                    },
                    settings_note: error,
                });
                return;
            }

            for _ in 0..50 {
                thread::sleep(Duration::from_millis(200));
                if rpc(Request::Ping).is_ok() {
                    break;
                }
            }
            ensure_online();
            let st = rpc(Request::Status).ok().and_then(|r| r.status);
            let tray_state = if tray_enabled {
                tr!("已开", "on")
            } else {
                tr!("已关", "off")
            };
            let (note, settings_note) = if etw_enabled {
                if st.as_ref().map(|s| s.etw_active).unwrap_or(false) {
                    let events = st.as_ref().map(|s| s.etw_events).unwrap_or(0);
                    (
                        tr!("ETW 已开启并开始采集", "ETW is on and collecting").into(),
                        tr!(
                            format!(
                                "监控以管理员权限运行 · 开机启动托盘{tray_state} · 已收到 {events} 条事件"
                            ),
                            format!(
                                "Monitor runs elevated · tray autostart {tray_state} · {events} events received"
                            )
                        ),
                    )
                } else {
                    let why = st.and_then(|s| s.etw_error).unwrap_or_else(|| {
                        tr!(
                            "正在启动，稍等几秒再看状态",
                            "Still starting; check again in a few seconds"
                        )
                        .into()
                    });
                    (
                        tr!("开机启动已登记", "Autostart registered").into(),
                        tr!(
                            format!("开机启动托盘{tray_state}；ETW 还未就绪：{why}"),
                            format!("Tray autostart {tray_state}; ETW is not ready yet: {why}")
                        ),
                    )
                }
            } else {
                (
                    tr!("开机启动已更新", "Autostart updated").into(),
                    tr!(
                        format!("ETW 已关闭 · 监控以普通权限运行 · 开机启动托盘{tray_state}"),
                        format!(
                            "ETW is off · monitor runs unelevated · tray autostart {tray_state}"
                        )
                    ),
                )
            };
            let _ = tx.send(DaemonJobDone {
                note,
                settings_note,
            });
        });
    }

    // ── Codex protect / dismount jobs ───────────────────────────────────────

    pub fn start_protect_job(&mut self, undo: bool) {
        if self.deploy_busy {
            return;
        }
        self.deploy_busy = true;
        self.codex_note_err = false;
        self.codex_note = if undo {
            tr!("正在撤销防护…", "Reverting protection…").into()
        } else {
            tr!(
                "正在部署：可能要先下载工具并建立内存盘，请耐心等待，弹出 UAC 时选「是」。",
                "Deploying: the RAM-disk tool may have to be downloaded and the volume created. This takes a while — choose Yes on the UAC prompt."
            )
            .into()
        };
        let (tx, rx) = mpsc::channel();
        self.protect_job_rx = Some(rx);
        let wake = Arc::clone(&self.tray.wake);
        thread::spawn(move || {
            // 10 min: winget install + RAM volume + symlink.
            let r = crate::ipc::rpc_timeout(
                Request::DeployCodexProtect { undo },
                Duration::from_secs(5),
                Duration::from_secs(600),
            );
            let _ = tx.send((undo, r));
            wake.wake();
        });
    }

    pub fn start_dismount_job(&mut self) {
        if self.dismount_busy || self.deploy_busy {
            return;
        }
        self.dismount_busy = true;
        self.codex_note_err = false;
        self.codex_note = tr!("正在卸下内存盘…", "Dismounting the RAM disk…").into();
        let (tx, rx) = mpsc::channel();
        self.protect_job_rx = Some(rx);
        let wake = Arc::clone(&self.tray.wake);
        thread::spawn(move || {
            // Dismount is usually < 10 s; allow room for slow driver IO.
            let r = crate::ipc::rpc_timeout(
                Request::DismountRamDisk,
                Duration::from_secs(5),
                Duration::from_secs(60),
            );
            let _ = tx.send((false, r));
            wake.wake();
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
                                tr!("已卸下内存盘", "RAM disk dismounted").into()
                            } else if undo {
                                tr!("已撤销", "Reverted").into()
                            } else {
                                tr!("防护已部署", "Protection deployed").into()
                            }
                        });
                        if !was_dismount {
                            self.cfg.codex_logs_ram = !undo;
                            let _ = self.cfg.save();
                        }
                        let head = if was_dismount {
                            tr!("内存盘已卸下", "RAM disk dismounted")
                        } else if undo {
                            tr!("防护已撤销", "Protection reverted")
                        } else {
                            tr!("防护已部署", "Protection deployed")
                        };
                        self.say_ok(head);
                    }
                    Ok(r) => {
                        self.codex_note_err = true;
                        self.codex_note = r
                            .error
                            .unwrap_or_else(|| tr!("操作失败", "The operation failed").into());
                        self.say_err(tr!(
                            "操作失败 · 详情见 Codex 页",
                            "Operation failed · details on the Codex page"
                        ));
                    }
                    Err(e) => {
                        self.codex_note_err = true;
                        let log_name = if was_dismount {
                            "last-dismount.log"
                        } else {
                            "last-deploy.log"
                        };
                        self.codex_note = tr!(
                            format!(
                                "{e}\n\n提示：请确认监控服务正在运行；操作较慢时请耐心等待 UAC 弹窗，不要连续点击。\n完整日志：%LOCALAPPDATA%\\ACDF\\{log_name}"
                            ),
                            format!(
                                "{e}\n\nCheck that the monitor service is running, and wait for the UAC prompt instead of clicking again.\nFull log: %LOCALAPPDATA%\\ACDF\\{log_name}"
                            )
                        );
                        self.say_err(tr!(
                            "操作失败 · 详情见 Codex 页",
                            "Operation failed · details on the Codex page"
                        ));
                    }
                }
                self.force_status_refresh();
            }
            Err(TryRecvError::Empty) => {}
            Err(TryRecvError::Disconnected) => {
                self.protect_job_rx = None;
                self.deploy_busy = false;
                self.dismount_busy = false;
                self.codex_note_err = true;
                self.codex_note = tr!(
                    "后台任务意外退出，请重试。",
                    "The background job exited unexpectedly. Please try again."
                )
                .into();
                self.say_err(tr!(
                    "后台任务意外退出，请重试",
                    "The background job exited unexpectedly — try again"
                ));
            }
        }
    }

    // ── settings persistence ────────────────────────────────────────────────

    pub fn load_settings_from_daemon(&mut self) {
        if let Ok(r) = rpc(Request::GetConfig) {
            if r.ok {
                if let Some(c) = r.config {
                    self.settings = c.clone();
                    self.cfg = c;
                    self.sync_tray_silent(self.cfg.silent_mode);
                    self.settings_dirty = false;
                    self.settings_note = tr!(
                        "已读取当前生效的配置",
                        "Loaded the configuration currently in effect"
                    )
                    .into();
                    return;
                }
            }
        }
        // Offline: read the config file directly.
        if let Ok(c) = Config::load() {
            self.settings = c.clone();
            self.cfg = c;
            self.sync_tray_silent(self.cfg.silent_mode);
        }
        self.settings_dirty = false;
        self.settings_note = tr!(
            "监控未运行 · 已读取本地配置文件",
            "Monitor offline · read the local config file"
        )
        .into();
    }

    /// Interface language applies immediately — it is a display preference, not
    /// a monitoring threshold, so it never waits behind the Save button.
    pub fn set_language(&mut self, ctx: &egui::Context, language: disk_watch_core::Lang) {
        if self.cfg.language == language && self.settings.language == language {
            return;
        }
        self.cfg.language = language;
        self.settings.language = language;
        self.apply_language(ctx);
        // Persist the effective config only: unsaved threshold edits stay
        // pending, and both copies already carry the new language.
        let saved = match rpc(Request::SaveConfigV2 {
            config: self.cfg.clone(),
        }) {
            Ok(response) if response.ok => Ok(()),
            Ok(response) => Err(response.error.unwrap_or_default()),
            Err(_) => self.cfg.save().map_err(|e| e.to_string()),
        };
        match saved {
            Ok(()) => self.say_ok(tr!("界面语言已切换", "Interface language changed")),
            Err(error) => self.say_err(tr!(
                format!("语言已切换，但保存失败：{error}"),
                format!("Language changed, but saving failed: {error}")
            )),
        }
    }

    /// Push `cfg.language` into everything that caches it: the string catalogue,
    /// the font stack, the native tray menu, and the alert feed.
    fn apply_language(&mut self, ctx: &egui::Context) {
        disk_watch_core::i18n::set_lang(self.cfg.language);
        t::setup_fonts(ctx);
        self.tray.set_silent(self.cfg.silent_mode);
        self.tray_silent_shown = self.cfg.silent_mode;
        // Alert rows hold text rendered at ingest time; re-render them from the
        // raw line so the feed does not stay in the previous language.
        for row in self.alerts.iter_mut() {
            let (head, detail) = human_alert(&row.raw);
            row.head = head;
            row.detail = detail;
            row.title = crate::alerts::alert_title(&row.raw);
        }
        // Status notes report something that already happened, and part of their
        // wording comes back from the daemon, so they cannot be re-rendered.
        // Drop them rather than leave lines in the language just left behind.
        self.settings_note.clear();
        self.codex_note.clear();
        self.hook_note.clear();
    }

    /// A config read back from the daemon — or edited by hand — can carry a
    /// different language than the one this process is rendering.
    fn sync_language(&mut self, ctx: &egui::Context) {
        if disk_watch_core::i18n::lang() != self.cfg.language {
            self.apply_language(ctx);
        }
    }

    pub fn save_settings(&mut self) {
        if self.daemon_job_busy {
            self.settings_note = tr!(
                "上一步配置还在进行中，请稍候",
                "The previous configuration step is still running"
            )
            .into();
            return;
        }
        self.settings.sample_interval_ms = self.settings.sample_interval_ms.clamp(200, 10_000);
        self.settings.write_sustain_sec = self.settings.write_sustain_sec.max(1);
        self.settings.read_sustain_sec = self.settings.read_sustain_sec.max(1);
        self.settings.cooldown_sec = self.settings.cooldown_sec.max(5);

        let previous_etw = self.cfg.etw_disk;
        let etw_changed = self.settings.etw_disk != previous_etw;
        let tray_changed = self.settings.start_gui_at_login != self.cfg.start_gui_at_login;
        let etw_on_but_dead =
            self.settings.etw_disk && self.status.as_ref().map(|s| !s.etw_active).unwrap_or(true);
        let want_etw = self.settings.etw_disk;
        let want_tray = self.settings.start_gui_at_login;
        let task_drift = find_daemon()
            .zip(std::env::current_exe().ok())
            .map(|(daemon, gui)| startup_tasks_need_reconcile(&daemon, &gui, want_etw, want_tray))
            .unwrap_or(true);

        match rpc(Request::SaveConfigV2 {
            config: self.settings.clone(),
        }) {
            Ok(r) if r.ok => {
                self.cfg = self.settings.clone();
                self.sync_tray_silent(self.cfg.silent_mode);
                self.settings_dirty = false;
            }
            Ok(r) => {
                self.settings_note = r
                    .error
                    .unwrap_or_else(|| tr!("保存失败", "Saving failed").into());
                self.say_err(self.settings_note.clone());
                return;
            }
            Err(_) => match self.settings.save() {
                Ok(()) => {
                    self.cfg = self.settings.clone();
                    self.sync_tray_silent(self.cfg.silent_mode);
                    self.settings_dirty = false;
                }
                Err(e) => {
                    self.settings_note =
                        tr!(format!("保存失败: {e}"), format!("Saving failed: {e}"));
                    self.say_err(self.settings_note.clone());
                    return;
                }
            },
        }

        // Reconcile both startup tasks. Turning ETW on, or replacing an old
        // Highest task while turning it off, requires one UAC confirmation.
        if etw_changed || tray_changed || etw_on_but_dead || task_drift {
            self.begin_startup_configuration(want_etw, want_tray, want_etw || previous_etw);
        } else {
            self.say_ok(tr!("设置已保存", "Settings saved"));
            self.settings_note = tr!("已保存", "Saved").into();
            self.force_status_refresh();
        }
    }

    pub fn set_guardian(&mut self, enabled: bool) {
        match rpc(Request::SetGuardian { enabled }) {
            Ok(response) if response.ok => {
                self.hook_err = false;
                self.cfg.codex_hook_enabled = enabled;
                self.settings.codex_hook_enabled = enabled;
                self.hook_note = if enabled {
                    tr!(
                        "已启用：会自动装好日志拦截，并开始统计命中情况。",
                        "Enabled: the log interception is installed automatically and hits are counted."
                    )
                    .into()
                } else {
                    tr!(
                        "已停止自动守护。已经装上的日志拦截仍然生效，不会被自动移除。",
                        "Automatic guarding stopped. An already installed interception stays in place and is not removed."
                    )
                    .into()
                };
                self.say_ok(if enabled {
                    tr!("日志保护已启用", "Log protection enabled")
                } else {
                    tr!("自动守护已停止", "Automatic guarding stopped")
                });
                self.force_status_refresh();
            }
            Ok(response) => {
                self.hook_err = true;
                self.hook_note = response.error.unwrap_or_else(|| {
                    tr!(
                        "监控服务拒绝了这次请求",
                        "The monitor service refused the request"
                    )
                    .into()
                });
            }
            Err(error) => {
                self.hook_err = true;
                self.hook_note = tr!(
                    format!("无法切换日志保护：{error}"),
                    format!("Cannot toggle log protection: {error}")
                );
            }
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.poll_tray(ctx);
        // Close (X) -> hide to tray; only tray Quit really terminates.
        if ctx.input(|i| i.viewport().close_requested()) && !self.exit_requested {
            if self.tray.available() {
                ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                self.tray.hide_window();
                self.hidden_to_tray = true;
            } else {
                // A failed tray initialization must not leave an invisible
                // process with no user-visible exit path.
                self.exit_requested = true;
            }
        }
        self.poll_daemon_job();
        self.poll_protect_job();

        // No delayed eframe repaint is allowed while hidden. In eframe 0.31 an
        // expired deadline switches winit to ControlFlow::Poll before asking an
        // invisible HWND to redraw; Windows may never deliver that generated
        // WM_PAINT, so Poll remains latched. Tray callbacks and every worker
        // completion post an explicit one-frame wake instead.
        if self.hidden_to_tray {
            return;
        }

        let before = self.hist.len();
        // Keep charts/status alive even during a UAC job.
        self.poll();
        self.sync_language(ctx);
        if self.status.is_none() && !self.daemon_job_busy {
            self.ensure_daemon_online();
        }
        let mut repaint = if self.daemon_job_busy
            || self.deploy_busy
            || self.dismount_busy
            || self.silent_job.is_some()
        {
            Duration::from_millis(300)
        } else {
            Duration::from_millis(self.cfg.sample_period_ms().max(200))
        };
        if self.toast.is_some() {
            repaint = repaint.min(Duration::from_millis(250));
        }
        self.tray.schedule_visible_repaint(repaint);
        if self.hist.len() != before {
            ctx.request_repaint();
        }

        let online = self.status.is_some();
        let uptime = self.status.as_ref().map(|s| s.uptime_sec / 60);
        let silent = self.cfg.silent_mode;

        egui::SidePanel::left("rail")
            .exact_width(shell::RAIL_W)
            .resizable(false)
            // egui's own separator plus a frame stroke stacked into one hard
            // rule. The rail paints its own soft edge instead.
            .show_separator_line(false)
            .frame(Frame::new().fill(t::SURFACE))
            .show(ctx, |ui| {
                if let Some(i) =
                    shell::nav_rail(ui, &Tab::labels(), self.tab.index(), online, uptime, silent)
                {
                    let next = Tab::ALL[i];
                    if next != self.tab {
                        if next == Tab::Settings {
                            self.load_settings_from_daemon();
                        }
                        self.tab = next;
                        self.tab_since = Instant::now();
                    }
                }
            });

        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(t::CANVAS)
                    .inner_margin(Margin::symmetric(24, 18)),
            )
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("scroll")
                    .auto_shrink([false, false])
                    // No page is long enough to need a scroll handle, and an
                    // always-present bar next to the cards only adds noise.
                    // The wheel still scrolls.
                    .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
                    .show(ui, |ui| {
                        // Never force the scroll area wider than the viewport.
                        let w = ui.available_width();
                        ui.set_max_width(w);
                        let since = self.tab_since;
                        shell::transition(ui, since, |ui| match self.tab {
                            Tab::Monitor => self.page_monitor(ui),
                            Tab::Rank => self.page_rank(ui),
                            Tab::Whitelist => self.page_whitelist(ui),
                            Tab::Codex => self.page_codex(ui),
                            Tab::Settings => self.page_settings(ui),
                            Tab::About => self.page_about(ui),
                        });
                        ui.add_space(16.0);
                    });
            });

        self.modals(ctx);

        if let Some(toast) = &self.toast {
            shell::toast(ctx, &toast.text, toast.born, toast.tone);
            if toast.born.elapsed() > Duration::from_secs(7) {
                self.toast = None;
            }
        }
    }
}

/// Split the current row into two equal columns with a gutter.
///
/// Both column `Ui`s are handed to a single closure so a caller can touch
/// `&mut self` in each half without tripping the borrow checker.
pub fn two_columns(ui: &mut egui::Ui, gap: f32, add: impl FnOnce(&mut egui::Ui, &mut egui::Ui)) {
    use egui::{Align, Layout, Rect, UiBuilder};

    let full = ui.available_width();
    let half = ((full - gap) * 0.5).max(240.0);
    let top = ui.cursor().min;
    // Generous max height: a top-down child may exceed its max_rect, and the
    // enclosing ScrollArea owns clipping either way.
    let h = ui.available_height().max(2000.0);

    let mut left = ui.new_child(
        UiBuilder::new()
            .id_salt("col_l")
            .max_rect(Rect::from_min_size(top, Vec2::new(half, h)))
            .layout(Layout::top_down(Align::Min)),
    );
    left.set_min_width(half);
    left.set_max_width(half);

    let mut right = ui.new_child(
        UiBuilder::new()
            .id_salt("col_r")
            .max_rect(Rect::from_min_size(
                top + Vec2::new(half + gap, 0.0),
                Vec2::new(half, h),
            ))
            .layout(Layout::top_down(Align::Min)),
    );
    right.set_min_width(half);
    right.set_max_width(half);

    add(&mut left, &mut right);

    let used = left.min_rect().union(right.min_rect());
    ui.advance_cursor_after_rect(used);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rank_window_indices_match_the_visible_selector() {
        assert_eq!(rank_window_seconds(0), Some(60 * 60));
        assert_eq!(rank_window_seconds(1), Some(6 * 60 * 60));
        assert_eq!(rank_window_seconds(2), Some(24 * 60 * 60));
        assert_eq!(rank_window_seconds(3), Some(3 * 24 * 60 * 60));
        assert_eq!(rank_window_seconds(4), Some(7 * 24 * 60 * 60));
        assert_eq!(rank_window_seconds(5), None);
        assert_eq!(rank_window_seconds(usize::MAX), None);
    }
}
