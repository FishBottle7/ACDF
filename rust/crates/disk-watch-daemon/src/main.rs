//! ACDF daemon (Anti Codex Disk Fxxk) — sampler + loopback IPC.
//! Security: no process kill; no log hard-shield.
#![cfg_attr(windows, windows_subsystem = "windows")]

use anyhow::{Context, Result};
use disk_watch_core::{
    codex_has_logs_reparse, codex_is_logs_ram_mode, codex_process_running, AlertKind, AlertState,
    Config, EtwDiskDelta, EtwDiskProbe, ProcessIo, RankStore, Request, Response, Sampler,
    StatusSnapshot, TopProc, Whitelist, IPC_ADDR, MUTEX_NAME,
};
use std::fs::OpenOptions;
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};
use tracing::{info, warn};

mod guardian;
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
const LIVE_PROCESS_LIMIT: usize = 5;
const RANK_PROCESS_LIMIT: usize = 40;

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

fn etw_process_rates(
    amounts: &[(String, u64)],
    elapsed_sec: f64,
    pdh_processes: &[ProcessIo],
    write: bool,
) -> Vec<ProcessIo> {
    let elapsed_sec = elapsed_sec.max(0.001);
    amounts
        .iter()
        .filter(|(name, bytes)| !name.is_empty() && *bytes > 0)
        .map(|(name, bytes)| {
            let bps = *bytes as f64 / elapsed_sec;
            let pid = pdh_processes
                .iter()
                .find(|p| p.name.eq_ignore_ascii_case(name))
                .map(|p| p.pid)
                .unwrap_or(0);
            ProcessIo {
                name: name.clone(),
                pid,
                write_bps: if write { bps } else { 0.0 },
                read_bps: if write { 0.0 } else { bps },
            }
        })
        .collect()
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

fn find_ram_script() -> Option<std::path::PathBuf> {
    // Same lookup strategy as find_deploy_script, but for codex-logs-ram.ps1.
    let mut cands = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(d) = exe.parent() {
            cands.push(d.join("codex-logs-ram.ps1"));
            cands.push(d.join("tools").join("codex-logs-ram.ps1"));
            cands.push(d.join("..").join("tools").join("codex-logs-ram.ps1"));
            cands.push(
                d.join("..")
                    .join("..")
                    .join("..")
                    .join("tools")
                    .join("codex-logs-ram.ps1"),
            );
        }
    }
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    cands.push(
        manifest
            .join("..")
            .join("..")
            .join("..")
            .join("tools")
            .join("codex-logs-ram.ps1"),
    );
    cands.push(
        manifest
            .join("..")
            .join("..")
            .join("tools")
            .join("codex-logs-ram.ps1"),
    );
    if let Ok(local) = std::env::var("LOCALAPPDATA") {
        cands.push(
            PathBuf::from(local)
                .join("ACDF")
                .join("tools")
                .join("codex-logs-ram.ps1"),
        );
    }
    cands.into_iter().find(|p| p.is_file())
}

fn run_dismount_ram_disk() -> Result<String, String> {
    let script = find_ram_script().ok_or_else(|| {
        "找不到 codex-logs-ram.ps1（请从 DiskWatch 源码树运行或复制 tools/）".to_string()
    })?;
    let pwsh = which_pwsh();
    let mut cmd = std::process::Command::new(&pwsh);
    cmd.arg("-NoProfile")
        .arg("-ExecutionPolicy")
        .arg("Bypass")
        .arg("-File")
        .arg(&script)
        .arg("-DismountRamDisk");
    cmd.env("PYTHONIOENCODING", "utf-8");
    cmd.env("NO_COLOR", "1");
    let out = cmd.output().map_err(|e| format!("无法启动 pwsh: {e}"))?;
    let stdout = decode_console_bytes(&out.stdout);
    let stderr = decode_console_bytes(&out.stderr);
    let raw = strip_ansi(&format!("{stdout}\n{stderr}"));
    let full: String = raw
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .collect::<Vec<_>>()
        .join("\n");

    // Persist log for debugging, mirror deploy path naming.
    let log_path = {
        let p = disk_watch_core::data_dir().join("last-dismount.log");
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let header = format!(
            "=== {} DismountRamDisk exit={:?} ===\n",
            chrono::Local::now().to_rfc3339(),
            out.status.code()
        );
        let _ = std::fs::write(&p, format!("{header}{full}\n"));
        p
    };
    let log_hint = format!("完整日志: {}", log_path.display());

    if out.status.success() {
        let summary = full
            .lines()
            .rev()
            .find(|l| {
                let t = l.trim();
                !t.is_empty() && !t.starts_with('[')
            })
            .unwrap_or("已卸下内存盘");
        Ok(format!("{summary}\n{log_hint}"))
    } else {
        let code = out
            .status
            .code()
            .map(|c| c.to_string())
            .unwrap_or_else(|| "?".into());
        let body = if full.is_empty() {
            "(无脚本输出)".into()
        } else {
            full
        };
        Err(format!("卸盘失败 (exit {code})。\n{body}\n{log_hint}"))
    }
}

fn strip_ansi(s: &str) -> String {
    // CSI ... cmd  and bare [31;1m style from PowerShell
    let re_csi = regex_lite_csi(s);
    let re_bracket = {
        let mut out = String::with_capacity(re_csi.len());
        let bytes = re_csi.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'[' {
                let mut j = i + 1;
                while j < bytes.len() && (bytes[j].is_ascii_digit() || bytes[j] == b';') {
                    j += 1;
                }
                if j < bytes.len() && bytes[j] == b'm' {
                    i = j + 1;
                    continue;
                }
            }
            out.push(bytes[i] as char);
            i += 1;
        }
        out
    };
    re_bracket
        .chars()
        .filter(|c| *c == '\n' || *c == '\r' || *c == '\t' || !c.is_control())
        .collect()
}

fn regex_lite_csi(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'[' {
            i += 2;
            while i < bytes.len() {
                let b = bytes[i];
                i += 1;
                if b.is_ascii_alphabetic() {
                    break;
                }
            }
            continue;
        }
        out.push(bytes[i] as char);
        i += 1;
    }
    out
}

fn decode_console_bytes(bytes: &[u8]) -> String {
    // Prefer UTF-8 (deploy scripts set OutputEncoding). Fall back lossy.
    match std::str::from_utf8(bytes) {
        Ok(s) => s.to_string(),
        Err(_) => String::from_utf8_lossy(bytes).into_owned(),
    }
}

fn run_deploy_codex_protect(undo: bool) -> Result<String, String> {
    let script = find_deploy_script().ok_or_else(|| {
        "找不到 deploy-codex-protect.ps1（请从 DiskWatch 源码树运行或复制 tools/）".to_string()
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
    cmd.env("PYTHONIOENCODING", "utf-8");
    cmd.env("NO_COLOR", "1");
    let out = cmd.output().map_err(|e| format!("无法启动 pwsh: {e}"))?;
    let stdout = decode_console_bytes(&out.stdout);
    let stderr = decode_console_bytes(&out.stderr);
    let raw = strip_ansi(&format!("{stdout}\n{stderr}"));

    // Drop only pure VT junk / empty; keep full story for GUI
    let noise = [
        "physical disk number",
        "automatically used",
        "this option is ignored",
        "unused physical disk",
    ];
    let full: String = raw
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.trim().is_empty())
        .filter(|l| !noise.iter().any(|n| l.contains(n)))
        .collect::<Vec<_>>()
        .join("\n");

    // Always persist last deploy output for debugging
    let log_path = {
        let p = disk_watch_core::data_dir().join("last-deploy.log");
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let header = format!(
            "=== {} undo={} exit={:?} ===\n",
            chrono::Local::now().to_rfc3339(),
            undo,
            out.status.code()
        );
        let _ = std::fs::write(&p, format!("{header}{full}\n"));
        p
    };
    let log_hint = format!("完整日志: {}", log_path.display());

    if out.status.success() {
        let summary = full
            .lines()
            .rev()
            .find(|l| {
                let t = l.trim();
                !t.is_empty() && !t.starts_with('[')
            })
            .unwrap_or(if undo {
                "防护已撤销"
            } else {
                "防护已部署"
            });
        Ok(format!("{summary}\n{log_hint}"))
    } else {
        let code = out
            .status
            .code()
            .map(|c| c.to_string())
            .unwrap_or_else(|| "?".into());
        // Full text for GUI scroll (cap only extreme dumps)
        let body = if full.chars().count() > 8000 {
            let take: String = full.chars().rev().take(6000).collect();
            let take: String = take.chars().rev().collect();
            format!("...(前面省略)...\n{take}")
        } else if full.is_empty() {
            "(无脚本输出)".into()
        } else {
            full
        };
        Err(format!("部署失败 (exit {code})\n{log_hint}\n\n{body}"))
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
            g.status.app_write_bytes_threshold = g.cfg.app_write_bytes_threshold;
            g.status.app_read_bytes_threshold = g.cfg.app_read_bytes_threshold;
            g.status.codex_logs_ram = g.cfg.codex_logs_ram
                || codex_is_logs_ram_mode(&g.cfg.codex_home)
                || codex_has_logs_reparse(&g.cfg.codex_home);
            let (tool, drive) = detect_ram_tool();
            g.status.ram_tool = tool;
            g.status.ram_drive_ready = drive;
            g.status.codex_running = codex_process_running();
            g.status.etw_disk = g.cfg.etw_disk;
            g.status.guardian.enabled = g.cfg.codex_hook_enabled;
            g.status.whitelist = g.wl.list();
            Response::ok_status(g.status.clone())
        }
        Request::Rank => Response::ok_rank(g.rank.snapshot()),
        Request::RankReset => match g.rank.reset() {
            Ok(()) => Response::ok_msg("rank cleared"),
            Err(e) => Response::err(e.to_string()),
        },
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
                    g.status.codex_logs_ram = g.cfg.codex_logs_ram;
                    g.status.etw_disk = g.cfg.etw_disk;
                    g.status.guardian.enabled = g.cfg.codex_hook_enabled;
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
                    if let Ok(mut gg) = shared.lock() {
                        if let Ok(c) = Config::load() {
                            gg.cfg = c;
                        }
                        gg.cfg.codex_logs_ram = if undo {
                            codex_is_logs_ram_mode(&gg.cfg.codex_home)
                                || codex_has_logs_reparse(&gg.cfg.codex_home)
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
        Request::DismountRamDisk => {
            drop(g);
            match run_dismount_ram_disk() {
                Ok(msg) => Response::ok_msg(msg),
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
                g.status.guardian.enabled = g.cfg.codex_hook_enabled;
                Response::ok_msg("config reloaded")
            }
            Err(e) => Response::err(e.to_string()),
        },
        Request::SetGuardian { enabled } => {
            g.cfg.codex_hook_enabled = enabled;
            g.status.guardian.enabled = enabled;
            match g.cfg.save() {
                Ok(()) => Response::ok_msg(if enabled {
                    "ACDF guardian enabled"
                } else {
                    "ACDF guardian disabled"
                }),
                Err(e) => Response::err(e.to_string()),
            }
        }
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
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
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
    let mut etw_start_error: Option<String> = None;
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
                etw_start_error = Some(e);
            }
        }
    }

    let rank = RankStore::load(&cfg.data_dir);
    let guardian_status = guardian::initial_status(cfg.codex_hook_enabled);
    let shared = Arc::new(Mutex::new(Shared {
        wl: Whitelist::load(&cfg.whitelist_path()),
        status: StatusSnapshot {
            running: true,
            persist_stats: cfg.persist_stats,
            codex_notify: cfg.codex_notify,
            etw_disk: cfg.etw_disk,
            etw_active: etw.as_ref().map(|e| e.is_alive()).unwrap_or(false),
            etw_error: etw
                .as_ref()
                .and_then(|e| e.error())
                .or_else(|| etw_start_error.clone()),
            guardian: guardian_status,
            ..Default::default()
        },
        cfg,
        started: Instant::now(),
        alert_day: chrono::Local::now().date_naive(),
        rank,
    }));

    spawn_ipc(Arc::clone(&shared))?;
    guardian::spawn_manager(Arc::clone(&shared), log_path.clone());

    let mut sampler = Sampler::new().context("sampler")?;
    let mut alerts = AlertState::new();
    let mut last_wl = Instant::now();
    let mut last_codex = Instant::now();
    let mut last_codex_names: Vec<String> = Vec::new();
    let mut last_sample_tick = Instant::now();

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

        // Keep a wider PDH candidate set for conservative fallback attribution.
        match sampler.tick(RANK_PROCESS_LIMIT) {
            Ok((snap, pdh_w, pdh_r)) => {
                let elapsed_sec = last_sample_tick.elapsed().as_secs_f64().clamp(0.2, 3.0);
                last_sample_tick = Instant::now();
                let etw_delta: Option<EtwDiskDelta> = etw
                    .as_ref()
                    .filter(|probe| probe.is_alive())
                    .map(|probe| probe.take_delta());
                let process_io_exact = etw_delta.is_some();
                let (alert_w, alert_r) = if let Some(delta) = etw_delta.as_ref() {
                    (
                        etw_process_rates(&delta.writers, elapsed_sec, &pdh_w, true),
                        etw_process_rates(&delta.readers, elapsed_sec, &pdh_r, false),
                    )
                } else {
                    (
                        pdh_w.iter().take(LIVE_PROCESS_LIMIT).cloned().collect(),
                        pdh_r.iter().take(LIVE_PROCESS_LIMIT).cloned().collect(),
                    )
                };

                {
                    let mut g = match shared.lock() {
                        Ok(g) => g,
                        Err(e) => e.into_inner(),
                    };
                    g.status.write_bps = snap.write_bps;
                    g.status.read_bps = snap.read_bps;
                    g.status.write_iops = snap.write_iops;
                    g.status.top_writers = alert_w
                        .iter()
                        .take(LIVE_PROCESS_LIMIT)
                        .map(|p| TopProc {
                            name: p.name.clone(),
                            pid: p.pid,
                            write_mb_s: p.write_bps / (1024.0 * 1024.0),
                            read_mb_s: p.read_bps / (1024.0 * 1024.0),
                        })
                        .collect();
                    g.status.top_readers = alert_r
                        .iter()
                        .take(LIVE_PROCESS_LIMIT)
                        .map(|p| TopProc {
                            name: p.name.clone(),
                            pid: p.pid,
                            write_mb_s: p.write_bps / (1024.0 * 1024.0),
                            read_mb_s: p.read_bps / (1024.0 * 1024.0),
                        })
                        .collect();
                    let t_unix = snap.ts.timestamp() as f64
                        + f64::from(snap.ts.timestamp_subsec_millis()) / 1000.0;

                    if let Some(delta) = etw_delta.as_ref() {
                        g.status.etw_active = true;
                        g.status.etw_events =
                            etw.as_ref().map(|probe| probe.events_total()).unwrap_or(0);
                        g.status.etw_error = None;
                        if delta.events > 0 || delta.write_bytes > 0 || delta.read_bytes > 0 {
                            g.rank.on_etw_bytes(
                                t_unix,
                                delta.write_bytes,
                                delta.read_bytes,
                                &delta.writers,
                                &delta.readers,
                            );
                        }
                    } else {
                        g.status.etw_active = false;
                        g.status.etw_error = if cfg_snap.etw_disk {
                            etw.as_ref()
                                .and_then(|probe| probe.error())
                                .or_else(|| etw_start_error.clone())
                        } else {
                            None
                        };
                        let writers: Vec<(String, f64)> = pdh_w
                            .iter()
                            .map(|p| (p.name.clone(), p.write_bps / (1024.0 * 1024.0)))
                            .collect();
                        let readers: Vec<(String, f64)> = pdh_r
                            .iter()
                            .map(|p| (p.name.clone(), p.read_bps / (1024.0 * 1024.0)))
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

                let outcomes = alerts.on_tick(
                    &cfg_snap,
                    &snap,
                    &alert_w,
                    &alert_r,
                    &wl_snap,
                    process_io_exact,
                );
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
                                "{kind} physical_w={:.1}MB/s physical_r={:.1}MB/s candidates={top_s}",
                                o.avg_write_bps / (1024.0 * 1024.0),
                                o.avg_read_bps / (1024.0 * 1024.0)
                            ),
                        );
                        continue;
                    }

                    let physical_w_mb = o.avg_write_bps / (1024.0 * 1024.0);
                    let physical_r_mb = o.avg_read_bps / (1024.0 * 1024.0);
                    let process_source = if o.culprit.is_some() {
                        "etw"
                    } else {
                        "pdh-suspect"
                    };
                    let lead = if let Some((name, pid)) = o.culprit.as_ref() {
                        let culprit_mb = o
                            .tops
                            .first()
                            .map(|p| {
                                (if o.kind == AlertKind::Write {
                                    p.write_bps
                                } else {
                                    p.read_bps
                                }) / (1024.0 * 1024.0)
                            })
                            .unwrap_or(0.0);
                        if *pid > 0 {
                            format!("ETW确认 {name}({pid})={culprit_mb:.1}MB/s（持续期均值）")
                        } else {
                            format!("ETW确认 {name}={culprit_mb:.1}MB/s（持续期均值）")
                        }
                    } else if top_s.is_empty() {
                        "未找到可信进程来源".into()
                    } else {
                        format!("疑似来源: {top_s}")
                    };
                    let msg = format!(
                        "{kind} source={process_source} {lead} physical_w={physical_w_mb:.1}MB/s physical_r={physical_r_mb:.1}MB/s iops={:.0} dur={}s",
                        o.avg_write_iops, o.duration_sec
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
                    let title = match (o.kind, o.culprit.is_some()) {
                        (AlertKind::Write, true) => "ETW确认单应用写盘",
                        (AlertKind::Read, true) => "ETW确认单应用读盘",
                        (AlertKind::Write, false) => "物理盘高频写入",
                        (AlertKind::Read, false) => "物理盘高频读取",
                    };
                    let body = format!(
                        "{lead} · 持续 {}s\n物理盘 {:.1}/{:.1} MB/s",
                        o.duration_sec, physical_w_mb, physical_r_mb
                    );
                    let exact_process = o.culprit.is_some();
                    let self_pid = std::process::id();
                    let offenders: Vec<_> = o
                        .tops
                        .iter()
                        .filter(|p| !wl_snap.contains(&p.name))
                        .collect();
                    let wl_btns: Vec<String> = if exact_process {
                        offenders.iter().take(1).map(|p| p.name.clone()).collect()
                    } else {
                        Vec::new()
                    };
                    let kill_btns: Vec<(String, u32)> = if exact_process {
                        offenders
                            .iter()
                            .filter(|p| p.pid > 0 && p.pid != self_pid)
                            .take(1)
                            .map(|p| (p.name.clone(), p.pid))
                            .collect()
                    } else {
                        Vec::new()
                    };
                    try_toast(title, &body, &wl_btns, &kill_btns);
                    info!(%kind, source = process_source, %lead, "disk alert");

                    if cfg_snap.persist_stats {
                        let rec = serde_json::json!({
                            "ts": chrono::Utc::now().to_rfc3339(),
                            "kind": kind,
                            "wbps": o.avg_write_bps,
                            "rbps": o.avg_read_bps,
                            "wiops": o.avg_write_iops,
                            "suppressed": o.suppressed,
                            "process_source": process_source,
                            "culprit": o.culprit.as_ref().map(|(n, _)| n.clone()),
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
            let period = g.cfg.codex_scan_period_sec as u64;
            let home = g.cfg.codex_home.clone();
            drop(g);

            if notify && last_codex.elapsed() >= Duration::from_secs(period.max(30)) {
                last_codex = Instant::now();
                let found = scan_codex_logs(&home);
                if !found.is_empty() && found != last_codex_names {
                    last_codex_names = found.clone();
                    let msg = format!("检测到 logs: {}（仅提示，不屏蔽）", found.join(", "));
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
