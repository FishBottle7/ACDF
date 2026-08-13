//! Application state, daemon polling, background jobs, and the window shell.

use disk_watch_core::{Config, RankSnapshot, Request, Response, StatusSnapshot};
use eframe::egui::{self, Frame, Margin, Vec2};
use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::process::Child;
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::{Duration, Instant};

use crate::alerts::human_alert;
use crate::ipc::{persist_silent_mode, rpc};
use crate::sysenv::{
    find_daemon, powershell_encoded_command, run_powershell_encoded_elevated,
    run_powershell_encoded_hidden, start_daemon_for_mode, startup_setup_script,
    startup_tasks_need_reconcile, MONITOR_TASK_NAME,
};
use crate::theme as t;
use crate::tray::{TrayCommand, TrayController};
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
    /// Scope-qualified title ("单应用高频写盘" vs "物理盘高频写入"). Shown on
    /// hover, where it disambiguates the raw daemon line.
    pub title: &'static str,
    pub raw: String,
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
    pub const LABELS: [&'static str; 6] = ["监控", "排行", "白名单", "Codex", "设置", "关于"];

    fn index(self) -> usize {
        Self::ALL.iter().position(|t| *t == self).unwrap_or(0)
    }

    /// Page title and the single line that explains what the page is for. This
    /// replaces the paragraphs that used to sit inside each panel.
    pub fn heading(self) -> (&'static str, &'static str) {
        match self {
            Tab::Monitor => ("实时监控", "物理盘吞吐、进程归因与最近告警"),
            Tab::Rank => ("累计排行", "自上次清零以来的读写总量与进程归因"),
            Tab::Whitelist => ("白名单", "列表中的进程不会触发告警通知"),
            Tab::Codex => ("Codex 防护", "内存盘日志重定向与 SQLite 日志拦截"),
            Tab::Settings => ("设置", "阈值、采样、启动项与 ETW 权限"),
            Tab::About => ("关于", "版本、路径与运行环境"),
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
    /// True only when the user chose 退出 from the tray (or the OS forced quit).
    pub exit_requested: bool,
    /// Window currently hidden to the tray.
    pub hidden_to_tray: bool,
}

impl App {
    pub fn new(ctx: &egui::Context, tray: Option<TrayController>) -> Self {
        let cfg = Config::load().unwrap_or_default();
        let _ = cfg.ensure_dirs();
        let silent_at_start = cfg.silent_mode;
        let tray = tray.unwrap_or_else(|| {
            let tray = TrayController::new(Some(ctx), cfg.silent_mode);
            tray.start_external_show_listener();
            tray
        });
        tray.wake.attach_context(ctx);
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
            proc_chart: 0,
            tray,
            tray_silent_shown: silent_at_start,
            silent_hold_until: None,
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
        self.silent_hold_until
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

        if let Some(raw) = &s.last_alert {
            if self.last_raw.as_ref() != Some(raw) {
                let (head, detail) = human_alert(raw);
                self.alerts.push_front(AlertRow {
                    head,
                    detail,
                    title: crate::alerts::alert_title(raw),
                    raw: raw.clone(),
                    at: Instant::now(),
                    is_write: crate::alerts::alert_is_write(raw),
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

    fn poll(&mut self) {
        // Match daemon cadence (default 500 ms) so the UI isn't the bottleneck.
        let period = Duration::from_millis(self.cfg.sample_period_ms().max(200));
        if self.last_poll.elapsed() >= period {
            self.last_poll = Instant::now();
            match rpc(Request::Status) {
                Ok(r) if r.ok => {
                    if let Some(mut s) = r.status {
                        self.push(&s);
                        // Right after a tray toggle the GUI wins: the daemon may not
                        // have re-published its status yet, and adopting a stale
                        // `false` here is what used to clear the check mark.
                        if self.silent_hold_active() {
                            s.silent_mode = self.cfg.silent_mode;
                        } else {
                            self.cfg.silent_mode = s.silent_mode;
                            if !self.settings_dirty {
                                self.settings.silent_mode = s.silent_mode;
                            }
                            self.sync_tray_silent(s.silent_mode);
                        }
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
        // Rank is heavier / changes slowly — every 3 s.
        if self.last_rank_poll.elapsed() >= Duration::from_secs(3) {
            self.last_rank_poll = Instant::now();
            let expected_window = rank_window_seconds(self.rank_window);
            if let Ok(r) = rpc(rank_request(self.rank_window)) {
                if r.ok {
                    if let Some(rank) = r.rank {
                        // Never let a delayed/stale response populate a newly
                        // selected range. This also catches an incompatible old
                        // daemon that does not return the requested window.
                        if rank.window_sec == expected_window {
                            let range_changed =
                                self.rank_loading || self.rank.window_sec != rank.window_sec;
                            self.rank = rank;
                            self.rank_loading = false;
                            if range_changed {
                                self.rank_transition_since = Instant::now();
                            }
                        }
                    }
                }
            }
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
                    ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                TrayCommand::ToggleSilent => {
                    // muda has already flipped the native check mark, but derive
                    // the intent from our own state rather than reading it back,
                    // so the two can never disagree.
                    let desired = !self.cfg.silent_mode;
                    self.silent_hold_until = Some(Instant::now() + Duration::from_secs(3));
                    match persist_silent_mode(desired) {
                        Ok(_) => {
                            self.cfg.silent_mode = desired;
                            self.settings.silent_mode = desired;
                            if let Some(status) = self.status.as_mut() {
                                status.silent_mode = desired;
                            }
                            self.tray_silent_shown = !desired;
                            self.sync_tray_silent(desired);
                            if desired {
                                self.say_warn("已开启静默模式 · 继续采集但不弹通知");
                            } else {
                                self.say_ok("已关闭静默模式");
                            }
                        }
                        Err(error) => {
                            self.say_err(error);
                            // Roll the check mark back to the state that is
                            // actually persisted.
                            self.silent_hold_until = None;
                            self.tray_silent_shown = desired;
                            self.sync_tray_silent(self.cfg.silent_mode);
                        }
                    }
                }
            }
        }
    }

    // ── daemon lifecycle ────────────────────────────────────────────────────

    pub fn start_daemon(&mut self) {
        if rpc(Request::Ping).is_ok() {
            self.say("监控已在运行");
            return;
        }
        self.last_daemon_start_attempt = Instant::now();
        match start_daemon_for_mode(self.cfg.etw_disk) {
            Ok(child) => {
                self.child = child;
                if self.cfg.etw_disk {
                    self.say("已请求以管理员权限启动监控");
                } else {
                    self.say_ok("监控已启动");
                }
                self.force_status_refresh();
            }
            Err(e) => self.say_err(e),
        }
    }

    /// If offline, start a normal-user daemon (ETW may soft-fail). Never leave
    /// the UI without a backend.
    fn ensure_daemon_online(&mut self) {
        if self.daemon_job_busy {
            return;
        }
        if rpc(Request::Ping).is_ok() {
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
                    self.say_warn(format!(
                        "ETW 需要先在设置页保存一次并同意 UAC（{MONITOR_TASK_NAME}：{error}）"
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
                self.settings_note = format!("ETW 运行中 · 事件 {}", s.etw_events);
            } else if self.cfg.etw_disk && s.running {
                let extra = s
                    .etw_error
                    .clone()
                    .unwrap_or_else(|| "ETW 需要管理员权限，请保存设置并同意 UAC".into());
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
                        note: "配置超时 · 监控已重新启动".into(),
                        settings_note:
                            "多半是 UAC 弹窗被取消了。请再点一次「保存」，并在弹窗里选「是」。"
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
                    note: "配置意外中断 · 监控已恢复".into(),
                    settings_note: "请再点一次「保存」；仍然不行就到监控页点「启动服务」。".into(),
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
            self.say_warn("正在配置启动项 · 请允许 UAC");
        } else {
            self.say("正在配置开机启动…");
        }
        self.settings_note = "正在后台处理，界面可以继续操作".into();
        let (tx, rx) = mpsc::channel();
        self.daemon_job_rx = Some(rx);
        let daemon = find_daemon();
        let gui = std::env::current_exe().ok().filter(|path| path.is_file());
        thread::spawn(move || {
            let ensure_online = || {
                if rpc(Request::Ping).is_err() {
                    let _ = start_daemon_for_mode(etw_enabled);
                    thread::sleep(Duration::from_millis(600));
                }
            };

            let Some(daemon) = daemon else {
                ensure_online();
                let _ = tx.send(DaemonJobDone {
                    note: "找不到监控程序 acdf-daemon.exe".into(),
                    settings_note: "请先完成一次 release 构建，再回来保存设置。".into(),
                });
                return;
            };
            let Some(gui) = gui else {
                ensure_online();
                let _ = tx.send(DaemonJobDone {
                    note: "找不到 GUI 程序自身".into(),
                    settings_note: "无法登记开机启动，其余设置已经保存。".into(),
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
                        "需要管理员权限".into()
                    } else {
                        "启动项配置失败".into()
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
            let (note, settings_note) = if etw_enabled {
                if st.as_ref().map(|s| s.etw_active).unwrap_or(false) {
                    (
                        "ETW 已开启并开始采集".into(),
                        format!(
                            "监控以管理员权限运行 · 开机启动托盘{} · 已收到 {} 条事件",
                            if tray_enabled { "已开" } else { "已关" },
                            st.as_ref().map(|s| s.etw_events).unwrap_or(0)
                        ),
                    )
                } else {
                    (
                        "开机启动已登记".into(),
                        format!(
                            "开机启动托盘{}；ETW 还未就绪：{}",
                            if tray_enabled { "已开" } else { "已关" },
                            st.and_then(|s| s.etw_error)
                                .unwrap_or_else(|| "正在启动，稍等几秒再看状态".into())
                        ),
                    )
                }
            } else {
                (
                    "开机启动已更新".into(),
                    format!(
                        "ETW 已关闭 · 监控以普通权限运行 · 开机启动托盘{}",
                        if tray_enabled { "已开" } else { "已关" }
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
            "正在撤销防护…".into()
        } else {
            "正在部署：可能要先下载工具并建立内存盘，请耐心等待，弹出 UAC 时选「是」。".into()
        };
        let (tx, rx) = mpsc::channel();
        self.protect_job_rx = Some(rx);
        thread::spawn(move || {
            // 10 min: winget install + RAM volume + symlink.
            let r = crate::ipc::rpc_timeout(
                Request::DeployCodexProtect { undo },
                Duration::from_secs(5),
                Duration::from_secs(600),
            );
            let _ = tx.send((undo, r));
        });
    }

    pub fn start_dismount_job(&mut self) {
        if self.dismount_busy || self.deploy_busy {
            return;
        }
        self.dismount_busy = true;
        self.codex_note_err = false;
        self.codex_note = "正在卸下内存盘…".into();
        let (tx, rx) = mpsc::channel();
        self.protect_job_rx = Some(rx);
        thread::spawn(move || {
            // Dismount is usually < 10 s; allow room for slow driver IO.
            let r = crate::ipc::rpc_timeout(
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
                        let head = if was_dismount {
                            "内存盘已卸下"
                        } else if undo {
                            "防护已撤销"
                        } else {
                            "防护已部署"
                        };
                        self.say_ok(head);
                    }
                    Ok(r) => {
                        self.codex_note_err = true;
                        self.codex_note = r.error.unwrap_or_else(|| "操作失败".into());
                        self.say_err("操作失败 · 详情见 Codex 页");
                    }
                    Err(e) => {
                        self.codex_note_err = true;
                        let log_name = if was_dismount {
                            "last-dismount.log"
                        } else {
                            "last-deploy.log"
                        };
                        self.codex_note = format!(
                            "{e}\n\n提示：请确认监控服务正在运行；操作较慢时请耐心等待 UAC 弹窗，不要连续点击。\n完整日志：%LOCALAPPDATA%\\ACDF\\{log_name}"
                        );
                        self.say_err("操作失败 · 详情见 Codex 页");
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
                self.codex_note = "后台任务意外退出，请重试。".into();
                self.say_err("后台任务意外退出，请重试");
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
                    self.settings_note = "已读取当前生效的配置".into();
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
        self.settings_note = "监控未运行 · 已读取本地配置文件".into();
    }

    pub fn save_settings(&mut self) {
        if self.daemon_job_busy {
            self.settings_note = "上一步配置还在进行中，请稍候".into();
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
                self.settings_note = r.error.unwrap_or_else(|| "保存失败".into());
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
                    self.settings_note = format!("保存失败: {e}");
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
            self.say_ok("设置已保存");
            self.settings_note = "已保存".into();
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
                    "已启用：会自动装好日志拦截，并开始统计命中情况。".into()
                } else {
                    "已停止自动守护。已经装上的日志拦截仍然生效，不会被自动移除。".into()
                };
                self.say_ok(if enabled {
                    "日志保护已启用"
                } else {
                    "自动守护已停止"
                });
                self.force_status_refresh();
            }
            Ok(response) => {
                self.hook_err = true;
                self.hook_note = response
                    .error
                    .unwrap_or_else(|| "监控服务拒绝了这次请求".into());
            }
            Err(error) => {
                self.hook_err = true;
                self.hook_note = format!("无法切换日志保护：{error}");
            }
        }
    }
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        self.poll_tray(ctx);
        // Close (X) → hide to tray; only tray「退出」really quits.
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
        let before = self.hist.len();
        // Keep charts/status alive even during a UAC job.
        self.poll();
        if self.status.is_none() && !self.daemon_job_busy {
            self.ensure_daemon_online();
        }
        let repaint = if self.hidden_to_tray {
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
                    shell::nav_rail(ui, &Tab::LABELS, self.tab.index(), online, uptime, silent)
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
