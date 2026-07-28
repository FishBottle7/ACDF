//! ACDF daemon (Anti Codex Disk Fxxk) — sampler + loopback IPC.
//! Security: no process kill; no auto codex shield.

use anyhow::{Context, Result};
use disk_watch_core::{
    codex_is_shielded, codex_list_candidates, codex_process_running, codex_restore_latest,
    codex_should_skip_hard_shield,
    codex_shield, AlertKind, AlertState, Config, EtwDiskProbe, RankStore, Request, Response,
    Sampler, StatusSnapshot, TopProc, Whitelist, IPC_ADDR, MUTEX_NAME,
};
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tracing::{info, warn};

#[cfg(windows)]
mod toast;

struct Shared {
    cfg: Config,
    wl: Whitelist,
    status: StatusSnapshot,
    started: Instant,
    /// Calendar day (local) for alert_*_today roll
    alert_day: chrono::NaiveDate,
    rank: RankStore,
}

const IPC_MAX_LINE: usize = 64 * 1024;
const IPC_MAX_INFLIGHT: usize = 32;

fn append_log(path: &std::path::Path, level: &str, msg: &str) {
    let _ = std::fs::create_dir_all(path.parent().unwrap_or(path));
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let ts = chrono::Local::now().format("%Y-%m-%d %H:%M:%S");
        let _ = writeln!(f, "[{ts}][{level}] {msg}");
    }
}

fn append_stat(path: &std::path::Path, line: &str) {
    let _ = std::fs::create_dir_all(path.parent().unwrap_or(path));
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{line}");
    }
}

fn scan_codex_logs(codex_home: &std::path::Path) -> Vec<String> {
    let mut found = Vec::new();
    let Ok(rd) = std::fs::read_dir(codex_home) else {
        return found;
    };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let is_file = e.file_type().map(|t| t.is_file()).unwrap_or(false);
        if !is_file {
            continue;
        }
        // notify only about tracing logs — never state/history
        if name.starts_with("logs_")
            && (name.ends_with(".sqlite")
                || name.ends_with(".sqlite-wal")
                || name.ends_with(".sqlite-shm"))
        {
            found.push(name);
        }
    }
    found
}

fn try_toast(title: &str, body: &str, whitelist: &[String], kill: &[(String, u32)]) {
    #[cfg(windows)]
    toast::show(title, body, whitelist, kill);
    #[cfg(not(windows))]
    {
        let _ = (title, body, whitelist, kill);
    }
}

#[cfg(windows)]
fn acquire_mutex() -> Result<windows::Win32::Foundation::HANDLE> {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
    use windows::Win32::System::Threading::CreateMutexW;

    let name = windows::core::HSTRING::from(MUTEX_NAME);
    unsafe {
        let h = CreateMutexW(None, true, PCWSTR(name.as_ptr())).context("CreateMutexW")?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(h);
            anyhow::bail!("another ACDF monitor is already running ({MUTEX_NAME})");
        }
        Ok(h)
    }
}

fn find_deploy_script() -> Option<std::path::PathBuf> {
    let mut cands = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            cands.push(d.join("deploy-codex-protect.ps1"));
            cands.push(d.join("tools").join("deploy-codex-protect.ps1"));
            cands.push(d.join("..").join("tools").join("deploy-codex-protect.ps1"));
            cands.push(
                d.join("..")
                    .join("..")
                    .join("..")
                    .join("tools")
                    .join("deploy-codex-protect.ps1"),
            );
        }
    }
    // dev tree: crates/disk-watch-daemon -> rust -> DiskWatch
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    cands.push(
        manifest
            .join("..")
            .join("..")
            .join("..")
            .join("tools")
            .join("deploy-codex-protect.ps1"),
    );
    cands.push(
        manifest
            .join("..")
            .join("..")
            .join("tools")
            .join("deploy-codex-protect.ps1"),
    );
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        cands.push(
            PathBuf::from(local)
                .join("ACDF")
                .join("tools")
                .join("deploy-codex-protect.ps1"),
        );
    }
    cands.into_iter().find(|p| p.is_file())
}

fn run_deploy_codex_protect(undo: bool) -> Result<String, String> {
    let script = find_deploy_script().ok_or_else(|| {
        "deploy-codex-protect.ps1 not found (build from DiskWatch tree or copy tools/)".to_string()
    })?;
    let pwsh = which_pwsh();
    let mut cmd = std::process::Command::new(&pwsh);
    cmd.arg("-NoProfile")
        .arg("-ExecutionPolicy")
        .arg("Bypass")
        .arg("-File")
        .arg(&script);
    if undo {
        cmd.arg("-Undo");
    }
    let out = cmd
        .output()
        .map_err(|e| format!("spawn pwsh: {e}"))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let tail = format!("{stdout}\n{stderr}");
    let brief: String = tail
        .lines()
        .rev()
        .filter(|l| !l.trim().is_empty())
        .take(8)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join(" | ");
    if out.status.success() {
        Ok(if brief.is_empty() {
            if undo {
                "protect undone".into()
            } else {
                "protect deployed".into()
            }
        } else {
            brief.chars().take(500).collect()
        })
    } else {
        Err(format!(
            "deploy failed ({}): {}",
            out.status,
            brief.chars().take(400).collect::<String>()
        ))
    }
}

fn which_pwsh() -> String {
    for c in [
        r"C:\Program Files\PowerShell\7\pwsh.exe",
        r"C:\Program Files\PowerShell\7-preview\pwsh.exe",
    ] {
        if std::path::Path::new(c).is_file() {
            return c.to_string();
        }
    }
    "pwsh.exe".into()
}

/// Detect OSFMount / ImDisk and whether R: (default ACDF RAM letter) exists.
fn detect_ram_tool() -> (String, bool) {
    let osf = [
        r"C:\Program Files\OSFMount\OSFMount.com",
        r"C:\Program Files (x86)\OSFMount\OSFMount.com",
    ]
    .iter()
    .any(|p| PathBuf::from(p).is_file());
    let imdisk = which_in_path("imdisk.exe") || which_in_path("imdisk");
    let tool = if osf {
        "OSFMount".to_string()
    } else if imdisk {
        "ImDisk".to_string()
    } else {
        String::new()
    };
    let drive_ready = PathBuf::from(r"R:\").exists();
    (tool, drive_ready)
}

fn which_in_path(name: &str) -> bool {
    if let Ok(path) = std::env::var("PATH") {
        for dir in path.split(';') {
            if dir.is_empty() {
                continue;
            }
            let p = PathBuf::from(dir).join(name);
            if p.is_file() {
                return true;
            }
        }
    }
    false
}

fn handle_request(shared: &Mutex<Shared>, req: Request) -> Response {
    let mut g = match shared.lock() {
        Ok(g) => g,
        Err(e) => return Response::err(format!("lock: {e}")),
    };
    match req {
        Request::Ping => Response::ok_pong(env!("CARGO_PKG_VERSION")),
        Request::Status => {
            g.status.running = true;
            g.status.uptime_sec = g.started.elapsed().as_secs();
            g.status.persist_stats = g.cfg.persist_stats;
            g.status.codex_notify = g.cfg.codex_notify;
            g.status.codex_auto_guard = g.cfg.codex_auto_guard;
            g.status.codex_logs_ram =
                g.cfg.codex_logs_ram || codex_should_skip_hard_shield(&g.cfg.codex_home);
            let (tool, drive) = detect_ram_tool();
            g.status.ram_tool = tool;
            g.status.ram_drive_ready = drive;
            g.status.codex_running = codex_process_running();
            g.status.codex_shielded = codex_is_shielded(&g.cfg.codex_home);
            g.status.etw_disk = g.cfg.etw_disk;
            g.status.whitelist = g.wl.list();
            Response::ok_status(g.status.clone())
        }
        Request::Rank => Response::ok_rank(g.rank.snapshot()),
        Request::RankReset => match g.rank.reset() {
            Ok(()) => Response::ok_msg("rank cleared"),
            Err(e) => Response::err(e.to_string()),
        },
        Request::CodexUnlock => {
            let home = g.cfg.codex_home.clone();
            let bk = g.cfg.data_dir.join("codex-backup");
            drop(g);
            match codex_restore_latest(&home, &bk) {
                Ok(m) => Response::ok_msg(m),
                Err(e) => Response::err(e.to_string()),
            }
        }
        Request::CodexLock => {
            let home = g.cfg.codex_home.clone();
            if codex_should_skip_hard_shield(&home) {
                return Response::ok_msg("skip lock: logs on RAM/store (codex_logs_ram)");
            }
            let bk = g.cfg.data_dir.join("codex-backup");
            let files = codex_list_candidates(&home);
            drop(g);
            if files.is_empty() {
                return Response::ok_msg("already locked or no logs");
            }
            match codex_shield(&home, &bk, &files) {
                Ok(d) => Response::ok_msg(format!("locked {} items", d.len())),
                Err(e) => Response::err(e.to_string()),
            }
        }
        Request::SetCodexAutoGuard { enabled } => {
            g.cfg.codex_auto_guard = enabled;
            match g.cfg.save() {
                Ok(()) => Response::ok_msg(if enabled {
                    "codex_auto_guard on"
                } else {
                    "codex_auto_guard off"
                }),
                Err(e) => Response::err(e.to_string()),
            }
        }
        Request::GetConfig => Response::ok_config(g.cfg.clone()),
        Request::SaveConfig { mut config } => {
            // Keep runtime data_dir unless user explicitly changed it to non-empty
            if config.data_dir.as_os_str().is_empty() {
                config.data_dir = g.cfg.data_dir.clone();
            }
            // Clamp sample period
            config.sample_interval_ms = config.sample_interval_ms.clamp(200, 10_000);
            let etw_changed = config.etw_disk != g.cfg.etw_disk;
            match config.save() {
                Ok(()) => {
                    g.cfg = config;
                    g.status.persist_stats = g.cfg.persist_stats;
                    g.status.codex_notify = g.cfg.codex_notify;
                    g.status.codex_auto_guard = g.cfg.codex_auto_guard;
                    g.status.codex_logs_ram = g.cfg.codex_logs_ram;
                    g.status.etw_disk = g.cfg.etw_disk;
                    let extra = if etw_changed {
                        " · etw_disk 已变（客户端可自动重启 daemon）"
                    } else {
                        ""
                    };
                    Response::ok_msg(format!("settings saved{extra}"))
                }
                Err(e) => Response::err(e.to_string()),
            }
        }
        Request::DeployCodexProtect { undo } => {
            drop(g);
            match run_deploy_codex_protect(undo) {
                Ok(msg) => {
                    // reload flags from config/marker
                    if let Ok(mut gg) = shared.lock() {
                        if let Ok(c) = Config::load() {
                            gg.cfg = c;
                        }
                        gg.cfg.codex_logs_ram = if undo {
                            codex_should_skip_hard_shield(&gg.cfg.codex_home)
                        } else {
                            true
                        };
                        let _ = gg.cfg.save();
                    }
                    Response::ok_msg(msg)
                }
                Err(e) => Response::err(e),
            }
        }
        Request::ReloadWhitelist => {
            let path = g.cfg.whitelist_path();
            g.wl.reload(&path);
            Response::ok_msg(format!("reloaded {} entries", g.wl.list().len()))
        }
        Request::WhitelistList => Response::ok_whitelist(g.wl.list()),
        Request::WhitelistAdd { name } => {
            let path = g.cfg.whitelist_path();
            match g.wl.add(&name, &path) {
                Ok(()) => Response::ok_msg(format!("added {name}")),
                Err(e) => Response::err(e.to_string()),
            }
        }
        Request::WhitelistRemove { name } => {
            let path = g.cfg.whitelist_path();
            match g.wl.remove(&name, &path) {
                Ok(()) => Response::ok_msg(format!("removed {name}")),
                Err(e) => Response::err(e.to_string()),
            }
        }
        Request::ReloadConfig => match Config::load() {
            Ok(c) => {
                g.cfg = c;
                Response::ok_msg("config reloaded")
            }
            Err(e) => Response::err(e.to_string()),
        },
    }
}

fn client_session(
    shared: Arc<Mutex<Shared>>,
    stream: TcpStream,
    gate: Arc<std::sync::atomic::AtomicUsize>,
) {
    use std::sync::atomic::Ordering;
    gate.fetch_add(1, Ordering::SeqCst);
    let _guard = scopeguard_lite(|| {
        gate.fetch_sub(1, Ordering::SeqCst);
    });

    let Ok(reader_stream) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(reader_stream);
    let mut line = String::new();
    if reader.read_line(&mut line).is_err() {
        return;
    }
    if line.len() > IPC_MAX_LINE {
        let mut stream = stream;
        let _ = writeln!(
            stream,
            "{}",
            serde_json::to_string(&Response::err("line too long")).unwrap_or_default()
        );
        return;
    }
    let resp = match serde_json::from_str::<Request>(line.trim()) {
        Ok(req) => handle_request(&shared, req),
        Err(e) => Response::err(format!("bad json: {e}")),
    };
    if let Ok(s) = serde_json::to_string(&resp) {
        let mut stream = stream;
        let _ = writeln!(stream, "{s}");
    }
}

fn scopeguard_lite<F: FnOnce()>(f: F) -> ScopeGuard<F> {
    ScopeGuard(Some(f))
}
struct ScopeGuard<F: FnOnce()>(Option<F>);
impl<F: FnOnce()> Drop for ScopeGuard<F> {
    fn drop(&mut self) {
        if let Some(f) = self.0.take() {
            f();
        }
    }
}

fn spawn_ipc(shared: Arc<Mutex<Shared>>) -> Result<()> {
    let listener = TcpListener::bind(IPC_ADDR).with_context(|| format!("bind {IPC_ADDR}"))?;
    info!(%IPC_ADDR, "IPC listening (loopback only)");
    let gate = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let inflight = gate.load(std::sync::atomic::Ordering::SeqCst);
            if inflight >= IPC_MAX_INFLIGHT {
                // refuse quietly
                continue;
            }
            let shared = Arc::clone(&shared);
            let gate = Arc::clone(&gate);
            thread::spawn(move || client_session(shared, stream, gate));
        }
    });
    Ok(())
}

fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "info".into()),
        )
        .init();

    // One-shot toast test: disk-watch-daemon --test-toast
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--test-toast") {
        #[cfg(windows)]
        {
            toast::show(
                "高频写盘",
                "8.5MB/s 持续 5s\npwsh=7.9 | edge=0.3",
                &["pwsh".into()],
                &[("pwsh".into(), 99999)], // fake pid for UI test only
            );
            info!("test toast sent (sender should be ACDF, not PowerShell)");
            // give WinRT a moment
            std::thread::sleep(Duration::from_secs(2));
        }
        return Ok(());
    }

    #[cfg(windows)]
    let _mutex = acquire_mutex()?;
    #[cfg(not(windows))]
    {
        anyhow::bail!("Windows only");
    }

    let cfg = Config::load().unwrap_or_default();
    cfg.ensure_dirs()?;
    let log_path = cfg.log_path();
    let stats_path = cfg.stats_path();

    append_log(
        &log_path,
        "main",
        &format!(
            "ACDF daemon started persist={} codex_notify={} etw_disk={} ipc={}",
            cfg.persist_stats, cfg.codex_notify, cfg.etw_disk, IPC_ADDR
        ),
    );

    // Experimental ETW DiskIO (opt-in). Fail soft → stay on PDH.
    let mut etw: Option<EtwDiskProbe> = None;
    if cfg.etw_disk {
        match EtwDiskProbe::start() {
            Ok(p) => {
                info!("ETW disk probe started (experimental)");
                append_log(&log_path, "etw", "DiskIO session started");
                etw = Some(p);
            }
            Err(e) => {
                warn!("ETW disk probe failed: {e}");
                append_log(&log_path, "etw", &format!("start failed: {e}"));
            }
        }
    }

    let rank = RankStore::load(&cfg.data_dir);
    let shared = Arc::new(Mutex::new(Shared {
        wl: Whitelist::load(&cfg.whitelist_path()),
        status: StatusSnapshot {
            running: true,
            persist_stats: cfg.persist_stats,
            codex_notify: cfg.codex_notify,
            etw_disk: cfg.etw_disk,
            etw_active: etw.as_ref().map(|e| e.is_alive()).unwrap_or(false),
            etw_error: etw.as_ref().and_then(|e| e.error()),
            ..Default::default()
        },
        cfg,
        started: Instant::now(),
        alert_day: chrono::Local::now().date_naive(),
        rank,
    }));

    spawn_ipc(Arc::clone(&shared))?;

    let mut sampler = Sampler::new().context("sampler")?;
    let mut alerts = AlertState::new();
    let mut last_wl = Instant::now();
    let mut last_codex = Instant::now();
    let mut last_codex_names: Vec<String> = Vec::new();
    let mut last_codex_alive = codex_process_running();
    let mut codex_gone_since: Option<Instant> = None;
    let mut last_guard_tick = Instant::now() - Duration::from_secs(10);

    info!("sampling loop");
    loop {
        let sample_interval = {
            let g = match shared.lock() {
                Ok(g) => g,
                Err(e) => e.into_inner(),
            };
            Duration::from_millis(g.cfg.sample_period_ms())
        };

        {
            let mut g = match shared.lock() {
                Ok(g) => g,
                Err(e) => e.into_inner(),
            };
            let period = g.cfg.whitelist_reload_sec.max(5) as u64;
            if last_wl.elapsed() >= Duration::from_secs(period) {
                let path = g.cfg.whitelist_path();
                g.wl.reload(&path);
                last_wl = Instant::now();
            }
        }

        let (cfg_snap, wl_snap) = {
            let g = match shared.lock() {
                Ok(g) => g,
                Err(e) => e.into_inner(),
            };
            (g.cfg.clone(), g.wl.clone())
        };

        // Single PDH collect per loop (no triple tick)
        match sampler.tick(5) {
            Ok((snap, tops_w, tops_r)) => {
                {
                    let mut g = match shared.lock() {
                        Ok(g) => g,
                        Err(e) => e.into_inner(),
                    };
                    g.status.write_bps = snap.write_bps;
                    g.status.read_bps = snap.read_bps;
                    g.status.write_iops = snap.write_iops;
                    g.status.top_writers = tops_w
                        .iter()
                        .map(|p| TopProc {
                            name: p.name.clone(),
                            pid: p.pid,
                            write_mb_s: p.write_bps / (1024.0 * 1024.0),
                            read_mb_s: p.read_bps / (1024.0 * 1024.0),
                        })
                        .collect();
                    g.status.top_readers = tops_r
                        .iter()
                        .map(|p| TopProc {
                            name: p.name.clone(),
                            pid: p.pid,
                            write_mb_s: p.write_bps / (1024.0 * 1024.0),
                            read_mb_s: p.read_bps / (1024.0 * 1024.0),
                        })
                        .collect();
                    let t_unix = snap.ts.timestamp() as f64
                        + f64::from(snap.ts.timestamp_subsec_millis()) / 1000.0;

                    // Rank: prefer ETW byte deltas when session alive; else PDH rate×dt
                    let used_etw = if let Some(probe) = etw.as_ref() {
                        if probe.is_alive() {
                            let d = probe.take_delta();
                            g.status.etw_active = true;
                            g.status.etw_events = probe.events_total();
                            g.status.etw_error = None;
                            if d.events > 0 || d.write_bytes > 0 || d.read_bytes > 0 {
                                g.rank.on_etw_bytes(
                                    t_unix,
                                    d.write_bytes,
                                    d.read_bytes,
                                    &d.writers,
                                    &d.readers,
                                );
                            }
                            true
                        } else {
                            g.status.etw_active = false;
                            g.status.etw_error = probe.error();
                            false
                        }
                    } else {
                        g.status.etw_active = false;
                        false
                    };
                    if !used_etw {
                        let writers: Vec<(String, f64)> = g
                            .status
                            .top_writers
                            .iter()
                            .map(|p| (p.name.clone(), p.write_mb_s))
                            .collect();
                        let readers: Vec<(String, f64)> = g
                            .status
                            .top_readers
                            .iter()
                            .map(|p| (p.name.clone(), p.read_mb_s))
                            .collect();
                        g.rank.on_sample(
                            t_unix,
                            snap.write_bps / (1024.0 * 1024.0),
                            snap.read_bps / (1024.0 * 1024.0),
                            &writers,
                            &readers,
                        );
                    }
                }

                // Roll "today" counters at local midnight
                {
                    let mut g = match shared.lock() {
                        Ok(g) => g,
                        Err(e) => e.into_inner(),
                    };
                    let today = chrono::Local::now().date_naive();
                    if today != g.alert_day {
                        g.alert_day = today;
                        g.status.alert_write_today = 0;
                        g.status.alert_read_today = 0;
                    }
                }

                let outcomes = alerts.on_tick(&cfg_snap, &snap, &tops_w, &tops_r, &wl_snap);
                for o in outcomes {
                    let kind = match o.kind {
                        AlertKind::Write => "WRITE",
                        AlertKind::Read => "READ",
                    };
                    let top_s: String = o
                        .tops
                        .iter()
                        .take(3)
                        .map(|p| {
                            let mb = if o.kind == AlertKind::Write {
                                p.write_bps
                            } else {
                                p.read_bps
                            } / (1024.0 * 1024.0);
                            if p.pid > 0 {
                                format!("{}({})={:.1}MB/s", p.name, p.pid, mb)
                            } else {
                                format!("{}={:.1}MB/s", p.name, mb)
                            }
                        })
                        .collect::<Vec<_>>()
                        .join(", ");

                    if o.suppressed {
                        append_log(
                            &log_path,
                            "SUPPRESS",
                            &format!(
                                "{kind} w={:.1}MB/s r={:.1}MB/s top={top_s}",
                                o.avg_write_bps / (1024.0 * 1024.0),
                                o.avg_read_bps / (1024.0 * 1024.0)
                            ),
                        );
                    } else {
                        let msg = format!(
                            "{kind} w={:.1}MB/s r={:.1}MB/s iops={:.0} dur={}s top={top_s}",
                            o.avg_write_bps / (1024.0 * 1024.0),
                            o.avg_read_bps / (1024.0 * 1024.0),
                            o.avg_write_iops,
                            o.duration_sec
                        );
                        append_log(&log_path, "ALERT", &msg);
                        {
                            let mut g = shared.lock().unwrap();
                            g.status.last_alert = Some(msg.clone());
                            match o.kind {
                                AlertKind::Write => g.status.alert_write_today += 1,
                                AlertKind::Read => g.status.alert_read_today += 1,
                            }
                        }
                        let title = match o.kind {
                            AlertKind::Write => "高频写盘",
                            AlertKind::Read => "扫盘",
                        };
                        let body = format!(
                            "{:.1} MB/s · 已持续 ≥{}s\n{top_s}",
                            if o.kind == AlertKind::Write {
                                o.avg_write_bps
                            } else {
                                o.avg_read_bps
                            } / (1024.0 * 1024.0),
                            o.duration_sec.max(1)
                        );
                        // 加白 + 杀进程(PID+进程名, handler 会二次校验)
                        let self_pid = std::process::id();
                        let offenders: Vec<_> = o
                            .tops
                            .iter()
                            .filter(|p| !wl_snap.contains(&p.name))
                            .collect();
                        let wl_btns: Vec<String> = offenders
                            .iter()
                            .take(1)
                            .map(|p| p.name.clone())
                            .collect();
                        let kill_btns: Vec<(String, u32)> = offenders
                            .iter()
                            .filter(|p| p.pid > 0 && p.pid != self_pid)
                            .take(1)
                            .map(|p| (p.name.clone(), p.pid))
                            .collect();
                        try_toast(title, &body, &wl_btns, &kill_btns);
                        info!(%kind, %top_s, "alert");
                    }

                    if cfg_snap.persist_stats {
                        let rec = serde_json::json!({
                            "ts": chrono::Utc::now().to_rfc3339(),
                            "kind": kind,
                            "wbps": o.avg_write_bps,
                            "rbps": o.avg_read_bps,
                            "wiops": o.avg_write_iops,
                            "suppressed": o.suppressed,
                            "top": o.tops.iter().map(|p| serde_json::json!({
                                "n": p.name, "p": p.pid,
                                "w": p.write_bps/(1024.0*1024.0),
                                "r": p.read_bps/(1024.0*1024.0),
                            })).collect::<Vec<_>>(),
                        });
                        append_stat(&stats_path, &rec.to_string());
                    }
                }
            }
            Err(e) => {
                warn!("sample: {e}");
                append_log(&log_path, "ERR", &format!("sample: {e}"));
                thread::sleep(Duration::from_secs(5));
                continue;
            }
        }

        {
            let g = shared.lock().unwrap();
            let notify = g.cfg.codex_notify;
            let auto_guard = g.cfg.codex_auto_guard;
            let grace = g.cfg.codex_guard_grace_sec.max(2) as u64;
            let period = g.cfg.codex_scan_period_sec as u64;
            let home = g.cfg.codex_home.clone();
            let bk = g.cfg.data_dir.join("codex-backup");
            let skip_hard = g.cfg.codex_logs_ram || codex_should_skip_hard_shield(&home);
            drop(g);

            // Auto guard: process up → unlock; process down (grace) → hard lock
            // When logs RAM/store mode is on, never hard-shield (would break symlinks).
            if auto_guard && last_guard_tick.elapsed() >= Duration::from_millis(800) {
                last_guard_tick = Instant::now();
                let alive = codex_process_running();
                if alive && !last_codex_alive {
                    codex_gone_since = None;
                    if codex_is_shielded(&home) {
                        match codex_restore_latest(&home, &bk) {
                            Ok(m) => {
                                append_log(&log_path, "codex", &format!("auto unlock: {m}"));
                                info!("codex auto unlock");
                            }
                            Err(e) => {
                                append_log(&log_path, "ERR", &format!("auto unlock: {e}"));
                            }
                        }
                    }
                } else if !alive && last_codex_alive {
                    codex_gone_since = Some(Instant::now());
                } else if !alive {
                    if let Some(t0) = codex_gone_since {
                        if t0.elapsed() >= Duration::from_secs(grace) {
                            if skip_hard {
                                append_log(
                                    &log_path,
                                    "codex",
                                    "auto lock skipped (logs RAM/store mode)",
                                );
                            } else {
                                let files = codex_list_candidates(&home);
                                if !files.is_empty() {
                                    match codex_shield(&home, &bk, &files) {
                                        Ok(d) => {
                                            append_log(
                                                &log_path,
                                                "codex",
                                                &format!("auto lock after exit: {} items", d.len()),
                                            );
                                            info!("codex auto lock");
                                            try_toast(
                                                "Codex 日志已屏蔽",
                                                "进程已退出，logs_* 目录占位防写",
                                                &[],
                                                &[],
                                            );
                                        }
                                        Err(e) => {
                                            append_log(
                                                &log_path,
                                                "ERR",
                                                &format!("auto lock: {e}"),
                                            );
                                        }
                                    }
                                }
                            }
                            codex_gone_since = None;
                        }
                    } else if !codex_is_shielded(&home) && !codex_list_candidates(&home).is_empty()
                    {
                        // Idle with real logs: optional arm after boot (only if never saw codex this run)
                        // Skip aggressive lock on first boot — wait until codex ran once.
                    }
                }
                if alive {
                    codex_gone_since = None;
                }
                last_codex_alive = alive;
            }

            if notify && last_codex.elapsed() >= Duration::from_secs(period.max(30)) {
                last_codex = Instant::now();
                let found = scan_codex_logs(&home);
                if !found.is_empty() && found != last_codex_names {
                    last_codex_names = found.clone();
                    let msg = if auto_guard {
                        format!("检测到: {} — 自动守卫已开，退出后会屏蔽", found.join(", "))
                    } else {
                        format!("检测到: {} — 请在 GUI 确认后屏蔽", found.join(", "))
                    };
                    append_log(&log_path, "codex", &msg);
                    try_toast("codex 写盘文件", &msg, &[], &[]);
                }
                if found.is_empty() {
                    last_codex_names.clear();
                }
            }
        }

        thread::sleep(sample_interval);
    }
}
