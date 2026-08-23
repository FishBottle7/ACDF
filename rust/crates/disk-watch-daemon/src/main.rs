//! ACDF daemon (Anti Codex Disk Fxxk) — sampler + loopback IPC.
//! Security: no process kill; no log hard-shield.
#![cfg_attr(windows, windows_subsystem = "windows")]

use anyhow::{Context, Result};
use disk_watch_core::{
    codex_has_logs_reparse, codex_is_logs_ram_mode, codex_process_running, i18n, read_ipc_line, tr,
    AlertKind, AlertState, Config, EtwDiskDelta, EtwDiskProbe, EtwProcessBytes, ProcessIo,
    RankStore, Request, Response, Sampler, StatusSnapshot, TopProc, Whitelist, IPC_ADDR,
    MUTEX_NAME,
};
use std::fs::OpenOptions;
use std::io::{BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};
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

const IPC_MAX_INFLIGHT: usize = 32;
const LIVE_PROCESS_LIMIT: usize = 5;
const RANK_PROCESS_LIMIT: usize = 40;
const ETW_STALL_DISK_BPS: f64 = 1024.0 * 1024.0;
const ETW_STALL_TIMEOUT: Duration = Duration::from_secs(10);
const ETW_INITIAL_RETRY_INTERVAL: Duration = Duration::from_secs(30);
const ETW_MAX_RETRY_INTERVAL: Duration = Duration::from_secs(15 * 60);

fn install_panic_log() {
    let path = disk_watch_core::data_dir().join("panic.log");
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        append_log(&path, "panic", &info.to_string());
        previous(info);
    }));
}

fn panic_payload(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "unknown panic".to_string()
    }
}

fn start_etw_async() -> Receiver<Result<EtwDiskProbe, String>> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(EtwDiskProbe::start))
            .map_err(|payload| format!("ETW startup panic: {}", panic_payload(payload)))
            .and_then(|result| result);
        let _ = tx.send(result);
    });
    rx
}

fn create_sampler_with_retry(log_path: &std::path::Path) -> Result<Sampler> {
    let mut last_error = None;
    for attempt in 1..=10 {
        match Sampler::new() {
            Ok(sampler) => return Ok(sampler),
            Err(error) => {
                last_error = Some(error.to_string());
                append_log(
                    log_path,
                    "sampler",
                    &format!("initialization attempt {attempt}/10 failed: {error}"),
                );
                thread::sleep(Duration::from_secs(1));
            }
        }
    }
    anyhow::bail!(
        "sampler initialization failed after login retry: {}",
        last_error.unwrap_or_else(|| "unknown error".into())
    )
}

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

fn try_toast(title: &str, body: &str, whitelist: &[String]) {
    #[cfg(windows)]
    toast::show(title, body, whitelist);
    #[cfg(not(windows))]
    {
        let _ = (title, body, whitelist);
    }
}

fn alert_toast_body(
    lead: &str,
    duration_sec: u32,
    physical_w_mb: f64,
    physical_r_mb: f64,
    app_scoped: bool,
) -> String {
    if app_scoped {
        tr!(
            format!("{lead}\n持续 {duration_sec}s"),
            format!("{lead}\nsustained {duration_sec}s")
        )
    } else {
        tr!(
            format!(
                "{lead} · 持续 {duration_sec}s\n物理盘 {physical_w_mb:.1}/{physical_r_mb:.1} MB/s"
            ),
            format!(
                "{lead} · sustained {duration_sec}s\nphysical disk {physical_w_mb:.1}/{physical_r_mb:.1} MB/s"
            )
        )
    }
}

const RECENT_ALERT_LIMIT: usize = 12;

fn raw_alert_event_id(raw: &str) -> Option<&str> {
    raw.split_ascii_whitespace()
        .find_map(|token| token.strip_prefix("event="))
}

fn upsert_recent_alert(status: &mut StatusSnapshot, event_id: &str, message: String, is_new: bool) {
    if let Some(index) = status
        .recent_alerts
        .iter()
        .position(|raw| raw_alert_event_id(raw) == Some(event_id))
    {
        status.recent_alerts[index] = message.clone();
    } else if is_new {
        status.recent_alerts.insert(0, message.clone());
        status.recent_alerts.truncate(RECENT_ALERT_LIMIT);
    }
    status.last_alert = Some(message);
}

fn etw_process_rates(
    writers: &[EtwProcessBytes],
    readers: &[EtwProcessBytes],
    elapsed_sec: f64,
) -> Vec<ProcessIo> {
    let elapsed_sec = elapsed_sec.max(0.001);
    let mut merged = std::collections::HashMap::<u32, (String, u64, u64)>::new();
    for process in writers {
        if !process.name.is_empty() && process.bytes > 0 {
            let entry = merged
                .entry(process.pid)
                .or_insert_with(|| (process.name.clone(), 0, 0));
            if entry.0.starts_with("pid:") && !process.name.starts_with("pid:") {
                entry.0 = process.name.clone();
            }
            entry.1 = entry.1.saturating_add(process.bytes);
        }
    }
    for process in readers {
        if !process.name.is_empty() && process.bytes > 0 {
            let entry = merged
                .entry(process.pid)
                .or_insert_with(|| (process.name.clone(), 0, 0));
            if entry.0.starts_with("pid:") && !process.name.starts_with("pid:") {
                entry.0 = process.name.clone();
            }
            entry.2 = entry.2.saturating_add(process.bytes);
        }
    }
    merged
        .into_iter()
        .filter_map(|(pid, (name, write_bytes, read_bytes))| {
            (write_bytes > 0 || read_bytes > 0).then_some(ProcessIo {
                name,
                pid,
                write_bps: write_bytes as f64 / elapsed_sec,
                read_bps: read_bytes as f64 / elapsed_sec,
            })
        })
        .collect()
}

fn etw_rate_interval(elapsed: Duration) -> f64 {
    elapsed.as_secs_f64().max(0.2)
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
        tr!(
            "找不到 codex-logs-ram.ps1（请从 DiskWatch 源码树运行或复制 tools/）".to_string(),
            "codex-logs-ram.ps1 not found (run from the DiskWatch source tree, or copy tools/)"
                .to_string()
        )
    })?;
    let pwsh = which_pwsh().ok_or_else(|| no_trusted_powershell())?;
    let mut cmd = std::process::Command::new(&pwsh);
    cmd.arg("-NoProfile")
        .arg("-ExecutionPolicy")
        .arg("Bypass")
        .arg("-File")
        .arg(&script)
        .arg("-DismountRamDisk");
    cmd.env("PYTHONIOENCODING", "utf-8");
    cmd.env("NO_COLOR", "1");
    let out = cmd.output().map_err(|e| {
        tr!(
            format!("无法启动 pwsh: {e}"),
            format!("cannot start pwsh: {e}")
        )
    })?;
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
    let log_hint = tr!(
        format!("完整日志: {}", log_path.display()),
        format!("full log: {}", log_path.display())
    );

    if out.status.success() {
        let summary = full
            .lines()
            .rev()
            .find(|l| {
                let t = l.trim();
                !t.is_empty() && !t.starts_with('[')
            })
            .unwrap_or(tr!("已卸下内存盘", "RAM disk dismounted"));
        Ok(format!("{summary}\n{log_hint}"))
    } else {
        let code = out
            .status
            .code()
            .map(|c| c.to_string())
            .unwrap_or_else(|| "?".into());
        let body = if full.is_empty() {
            tr!("(无脚本输出)", "(no script output)").to_string()
        } else {
            full
        };
        Err(tr!(
            format!("卸盘失败 (exit {code})。\n{body}\n{log_hint}"),
            format!("Dismount failed (exit {code}).\n{body}\n{log_hint}")
        ))
    }
}

/// Shared by both script runners: the daemon can be a Highest scheduled task,
/// so a missing system PowerShell is never worked around via PATH.
fn no_trusted_powershell() -> String {
    tr!(
        "找不到受信任的 PowerShell（仅检查系统安装路径；不会使用 PATH）".to_string(),
        "No trusted PowerShell found (only system install paths are searched; PATH is never used)"
            .to_string()
    )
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
        tr!(
            "找不到 deploy-codex-protect.ps1（请从 DiskWatch 源码树运行或复制 tools/）".to_string(),
            "deploy-codex-protect.ps1 not found (run from the DiskWatch source tree, or copy tools/)"
                .to_string()
        )
    })?;
    let pwsh = which_pwsh().ok_or_else(|| no_trusted_powershell())?;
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
    let out = cmd.output().map_err(|e| {
        tr!(
            format!("无法启动 pwsh: {e}"),
            format!("cannot start pwsh: {e}")
        )
    })?;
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
    let log_hint = tr!(
        format!("完整日志: {}", log_path.display()),
        format!("full log: {}", log_path.display())
    );

    if out.status.success() {
        let summary = full
            .lines()
            .rev()
            .find(|l| {
                let t = l.trim();
                !t.is_empty() && !t.starts_with('[')
            })
            .unwrap_or(if undo {
                tr!("防护已撤销", "Protection reverted")
            } else {
                tr!("防护已部署", "Protection deployed")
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
            tr!(
                format!("...(前面省略)...\n{take}"),
                format!("...(earlier output omitted)...\n{take}")
            )
        } else if full.is_empty() {
            tr!("(无脚本输出)", "(no script output)").to_string()
        } else {
            full
        };
        Err(tr!(
            format!("部署失败 (exit {code})\n{log_hint}\n\n{body}"),
            format!("Deploy failed (exit {code})\n{log_hint}\n\n{body}")
        ))
    }
}

fn which_pwsh() -> Option<PathBuf> {
    // The daemon may run as a Highest scheduled task.  Never resolve a
    // command from PATH in that context: a user-writable directory can carry
    // a same-named executable and turn an otherwise bounded action into code
    // execution.  Keep the portable fallback only for non-Windows developer
    // builds, where this daemon is not a privileged scheduled task.
    let mut candidates = vec![
        PathBuf::from(r"C:\Program Files\PowerShell\7\pwsh.exe"),
        PathBuf::from(r"C:\Program Files\PowerShell\7-preview\pwsh.exe"),
        PathBuf::from(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe"),
    ];
    for variable in ["ProgramFiles", "ProgramW6432"] {
        if let Some(root) = std::env::var_os(variable) {
            let root = PathBuf::from(root);
            candidates.push(root.join(r"PowerShell\7\pwsh.exe"));
            candidates.push(root.join(r"PowerShell\7-preview\pwsh.exe"));
        }
    }
    if let Some(windir) = std::env::var_os("WINDIR") {
        candidates.push(
            PathBuf::from(windir)
                .join("System32")
                .join("WindowsPowerShell")
                .join("v1.0")
                .join("powershell.exe"),
        );
    }
    #[cfg(not(windows))]
    candidates.push(PathBuf::from("pwsh"));
    candidates.into_iter().find(|path| {
        #[cfg(not(windows))]
        if path == std::path::Path::new("pwsh") {
            return true;
        }
        path.is_file()
    })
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

fn validate_runtime_paths(
    current: &Config,
    candidate: &Config,
) -> std::result::Result<(), &'static str> {
    if candidate.data_dir != current.data_dir {
        return Err("data_dir cannot be changed over IPC; edit config and restart");
    }
    if candidate.codex_home != current.codex_home {
        return Err("codex_home cannot be changed over IPC; edit config and restart");
    }
    Ok(())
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
            g.status.silent_mode = g.cfg.silent_mode;
            g.status.app_write_bytes_threshold = g.cfg.app_write_bytes_threshold;
            g.status.app_read_bytes_threshold = g.cfg.app_read_bytes_threshold;
            g.status.codex_logs_ram = codex_is_logs_ram_mode(&g.cfg.codex_home)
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
        Request::RankWindow { window_sec } => Response::ok_rank(g.rank.snapshot_recent(window_sec)),
        Request::RankReset => match g.rank.reset() {
            Ok(()) => Response::ok_msg("rank cleared"),
            Err(e) => Response::err(e.to_string()),
        },
        Request::GetConfig => Response::ok_config(g.cfg.clone()),
        Request::SaveConfig { mut config } | Request::SaveConfigV2 { mut config } => {
            // Keep runtime data_dir unless user explicitly changed it to non-empty
            if config.data_dir.as_os_str().is_empty() {
                config.data_dir = g.cfg.data_dir.clone();
            }
            // These paths are process-wide trust boundaries.  They are not
            // user-facing runtime settings, and allowing an unauthenticated
            // loopback client to redirect them would let a high-integrity
            // daemon write or modify arbitrary files.
            if let Err(error) = validate_runtime_paths(&g.cfg, &config) {
                return Response::err(error);
            }
            // Clamp sample period
            config.sample_interval_ms = config.sample_interval_ms.clamp(200, 10_000);
            let etw_changed = config.etw_disk != g.cfg.etw_disk;
            match config.save() {
                Ok(()) => {
                    g.cfg = config;
                    i18n::set_lang(g.cfg.language);
                    g.status.persist_stats = g.cfg.persist_stats;
                    g.status.codex_notify = g.cfg.codex_notify;
                    g.status.silent_mode = g.cfg.silent_mode;
                    g.status.codex_logs_ram = codex_is_logs_ram_mode(&g.cfg.codex_home)
                        || codex_has_logs_reparse(&g.cfg.codex_home);
                    g.status.etw_disk = g.cfg.etw_disk;
                    g.status.guardian.enabled = g.cfg.codex_hook_enabled;
                    // Machine-readable: this line goes into GUI toasts as-is only
                    // on failure, and both clients localise their own wording.
                    let extra = if etw_changed {
                        " · etw_disk changed (client may restart the daemon)"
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
            Ok(c) => match validate_runtime_paths(&g.cfg, &c) {
                Ok(()) => {
                    g.cfg = c;
                    i18n::set_lang(g.cfg.language);
                    g.status.guardian.enabled = g.cfg.codex_hook_enabled;
                    Response::ok_msg("config reloaded")
                }
                Err(error) => Response::err(error),
            },
            Err(e) => Response::err(e.to_string()),
        },
        Request::SetGuardian { enabled } => {
            g.cfg.codex_hook_enabled = enabled;
            g.status.guardian.enabled = enabled;
            match g.cfg.save() {
                Ok(()) if enabled => Response::ok_msg("ACDF guardian enabled"),
                Ok(()) => Response::ok_msg("ACDF guardian disabled"),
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
    let _guard = scopeguard_lite(|| {
        gate.fetch_sub(1, Ordering::AcqRel);
    });

    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));

    let Ok(reader_stream) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(reader_stream);
    let line = match read_ipc_line(&mut reader) {
        Ok(Some(line)) => line,
        Ok(None) => return,
        Err(error) if error.kind() == std::io::ErrorKind::InvalidData => {
            let mut stream = stream;
            let _ = writeln!(
                stream,
                "{}",
                serde_json::to_string(&Response::err("line too long")).unwrap_or_default()
            );
            return;
        }
        Err(_) => return,
    };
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
            if !try_reserve_ipc_slot(&gate) {
                // Refuse before spawning so the limit cannot be bypassed by a
                // burst of accepts racing the worker increments.
                continue;
            }
            let shared = Arc::clone(&shared);
            let worker_gate = Arc::clone(&gate);
            if thread::Builder::new()
                .name("acdf-ipc".into())
                .spawn(move || client_session(shared, stream, worker_gate))
                .is_err()
            {
                use std::sync::atomic::Ordering;
                gate.fetch_sub(1, Ordering::AcqRel);
            }
        }
    });
    Ok(())
}

fn try_reserve_ipc_slot(gate: &std::sync::atomic::AtomicUsize) -> bool {
    use std::sync::atomic::Ordering;
    let mut current = gate.load(Ordering::Acquire);
    loop {
        if current >= IPC_MAX_INFLIGHT {
            return false;
        }
        match gate.compare_exchange_weak(current, current + 1, Ordering::AcqRel, Ordering::Acquire)
        {
            Ok(_) => return true,
            Err(next) => current = next,
        }
    }
}

fn main() -> Result<()> {
    install_panic_log();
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
            i18n::set_lang(Config::load().unwrap_or_default().language);
            toast::show(
                tr!("高频写盘", "Disk write burst"),
                tr!(
                    "8.5MB/s 持续 5s\npwsh=7.9 | edge=0.3",
                    "8.5MB/s sustained 5s\npwsh=7.9 | edge=0.3"
                ),
                &["pwsh".into()],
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

    let (cfg, config_load_error) = match Config::load() {
        Ok(cfg) => (cfg, None),
        Err(error) => (Config::default(), Some(error.to_string())),
    };
    // Notifications this process raises must speak the language the user picked
    // in the GUI, so apply it before anything can toast.
    i18n::set_lang(cfg.language);
    cfg.ensure_dirs()?;
    let log_path = cfg.log_path();
    let stats_path = cfg.stats_path();
    if let Some(error) = config_load_error {
        append_log(
            &log_path,
            "config",
            &format!("load {} failed: {error}", Config::path().display()),
        );
    }
    append_log(
        &log_path,
        "main",
        &format!(
            "ACDF daemon started persist={} codex_notify={} etw_disk={} guardian={} full_disk_read_alert={} app_read_threshold_mib={:.1} ipc={}",
            cfg.persist_stats,
            cfg.codex_notify,
            cfg.etw_disk,
            cfg.codex_hook_enabled,
            cfg.full_disk_read_alert,
            cfg.app_read_bytes_threshold as f64 / (1024.0 * 1024.0),
            IPC_ADDR
        ),
    );
    let etw_enabled = cfg.etw_disk;

    // Experimental ETW DiskIO (opt-in). Start it asynchronously after IPC is
    // online so a slow/denied provider can never make the GUI look hung.
    let mut etw: Option<EtwDiskProbe> = None;
    let mut etw_start_error: Option<String> =
        etw_enabled.then(|| "ETW session starting".to_string());

    let rank = RankStore::load(&cfg.data_dir);
    let guardian_status = guardian::initial_status(cfg.codex_hook_enabled);
    let shared = Arc::new(Mutex::new(Shared {
        wl: Whitelist::load(&cfg.whitelist_path()),
        status: StatusSnapshot {
            running: true,
            persist_stats: cfg.persist_stats,
            codex_notify: cfg.codex_notify,
            silent_mode: cfg.silent_mode,
            etw_disk: cfg.etw_disk,
            etw_active: false,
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

    let mut etw_start_rx = etw_enabled.then(start_etw_async);
    let mut sampler = create_sampler_with_retry(&log_path).context("sampler")?;
    let mut alerts = AlertState::new();
    // Distinguishes event keys across daemon restarts while keeping updates for
    // one uninterrupted episode stable in the GUI.
    let alert_session_id = chrono::Utc::now().timestamp_millis();
    let mut last_wl = Instant::now();
    let mut last_codex = Instant::now();
    let mut last_codex_names: Vec<String> = Vec::new();
    let mut last_sample_tick = Instant::now();
    let mut etw_last_events = etw.as_ref().map(|probe| probe.events_total()).unwrap_or(0);
    let mut etw_last_progress = Instant::now();
    let now = Instant::now();
    let mut etw_last_restart = now.checked_sub(ETW_INITIAL_RETRY_INTERVAL).unwrap_or(now);
    let mut etw_retry_interval = ETW_INITIAL_RETRY_INTERVAL;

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
            Ok(sample) => {
                let snap = sample.disk;
                let pdh_w = sample.top_writers;
                let pdh_r = sample.top_readers;
                // ETW counters accumulate until drained. Capping this interval
                // after a slow/failed PDH tick inflates per-app rates and can
                // create false threshold crossings.
                let elapsed_sec = etw_rate_interval(last_sample_tick.elapsed());
                last_sample_tick = Instant::now();

                let startup_result = if let Some(rx) = etw_start_rx.as_ref() {
                    match rx.try_recv() {
                        Ok(result) => Some(result),
                        Err(TryRecvError::Empty) => None,
                        Err(TryRecvError::Disconnected) => {
                            Some(Err("ETW startup worker disconnected".into()))
                        }
                    }
                } else {
                    None
                };
                if let Some(result) = startup_result {
                    etw_start_rx = None;
                    match result {
                        Ok(probe) => {
                            info!("ETW disk probe started (experimental)");
                            append_log(&log_path, "etw", "DiskIO session started");
                            etw_last_events = probe.events_total();
                            etw_last_progress = Instant::now();
                            etw_start_error = None;
                            etw_retry_interval = ETW_INITIAL_RETRY_INTERVAL;
                            etw = Some(probe);
                        }
                        Err(error) => {
                            warn!("ETW disk probe start failed: {error}");
                            append_log(&log_path, "etw", &format!("start failed: {error}"));
                            etw_start_error = Some(error);
                            etw_last_restart = Instant::now();
                            etw_retry_interval =
                                (etw_retry_interval * 2).min(ETW_MAX_RETRY_INTERVAL);
                        }
                    }
                }

                let disk_busy = snap.write_bps + snap.read_bps >= ETW_STALL_DISK_BPS;
                let current_etw_events =
                    etw.as_ref().map(|probe| probe.events_total()).unwrap_or(0);
                if current_etw_events > etw_last_events {
                    etw_last_events = current_etw_events;
                    etw_last_progress = Instant::now();
                } else if !disk_busy {
                    etw_last_progress = Instant::now();
                }

                if !cfg_snap.etw_disk {
                    // Dropping the receiver lets a late startup worker drop its
                    // probe cleanly instead of resurrecting ETW after disable.
                    etw_start_rx = None;
                    if etw.is_some() {
                        append_log(&log_path, "etw", "DiskIO session stopped by configuration");
                        drop(etw.take());
                    }
                    etw_start_error = None;
                    etw_retry_interval = ETW_INITIAL_RETRY_INTERVAL;
                    let now = Instant::now();
                    etw_last_restart = now.checked_sub(ETW_INITIAL_RETRY_INTERVAL).unwrap_or(now);
                } else {
                    let etw_stalled = etw.as_ref().map(|probe| probe.is_alive()).unwrap_or(false)
                        && disk_busy
                        && etw_last_progress.elapsed() >= ETW_STALL_TIMEOUT;
                    let etw_dead = etw.as_ref().map(|probe| !probe.is_alive()).unwrap_or(false);
                    if etw_stalled || etw_dead {
                        let reason = if etw_stalled {
                            format!(
                                "no events for {}s while physical disk was active",
                                ETW_STALL_TIMEOUT.as_secs()
                            )
                        } else {
                            etw.as_ref()
                                .and_then(|probe| probe.error())
                                .unwrap_or_else(|| "event consumer stopped".into())
                        };
                        warn!("ETW disk probe unavailable: {reason}");
                        append_log(&log_path, "etw", &format!("unavailable: {reason}"));
                        drop(etw.take());
                        etw_start_error = Some(reason);
                        etw_last_restart = Instant::now();
                    }
                    if etw.is_none()
                        && etw_start_rx.is_none()
                        && etw_last_restart.elapsed() >= etw_retry_interval
                    {
                        append_log(&log_path, "etw", "starting asynchronous DiskIO session");
                        etw_start_error = Some("ETW session starting".into());
                        etw_start_rx = Some(start_etw_async());
                        etw_last_restart = Instant::now();
                    }
                }

                let etw_delta: Option<EtwDiskDelta> = etw
                    .as_ref()
                    .filter(|probe| probe.is_alive())
                    .map(|probe| probe.take_delta());
                let process_io_exact = etw_delta.is_some();
                let (alert_w, alert_r) = if let Some(delta) = etw_delta.as_ref() {
                    let process_io = etw_process_rates(&delta.writers, &delta.readers, elapsed_sec);
                    let mut writers = process_io
                        .iter()
                        .filter(|p| p.write_bps > 0.0)
                        .cloned()
                        .collect::<Vec<ProcessIo>>();
                    let mut readers = process_io
                        .iter()
                        .filter(|p| p.read_bps > 0.0)
                        .cloned()
                        .collect::<Vec<ProcessIo>>();
                    writers.sort_by(|a, b| b.write_bps.total_cmp(&a.write_bps));
                    readers.sort_by(|a, b| b.read_bps.total_cmp(&a.read_bps));
                    (writers, readers)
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
                        if o.is_new {
                            append_log(
                                &log_path,
                                "SUPPRESS",
                                &format!(
                                    "{kind} physical_w={:.1}MB/s physical_r={:.1}MB/s candidates={top_s}",
                                    o.avg_write_bps / (1024.0 * 1024.0),
                                    o.avg_read_bps / (1024.0 * 1024.0)
                                ),
                            );
                        }
                        continue;
                    }

                    let physical_w_mb = o.avg_write_bps / (1024.0 * 1024.0);
                    let physical_r_mb = o.avg_read_bps / (1024.0 * 1024.0);
                    let process_source = if o.culprit.is_some() {
                        "etw"
                    } else if process_io_exact {
                        "etw-observed"
                    } else {
                        "pdh-suspect"
                    };
                    let alert_scope = if o.culprit.is_some() { "app" } else { "disk" };
                    let culprit_pid = o.culprit.as_ref().map(|(_, pid)| *pid).unwrap_or(0);
                    let event_id = format!(
                        "{}-{}-{}-{}-{}",
                        alert_session_id,
                        kind,
                        alert_scope,
                        culprit_pid,
                        o.started_at.timestamp_millis()
                    );
                    // The attribution is a machine token so the GUI can render
                    // an alert in whatever language it is running in; the free
                    // form list goes last because its value contains spaces.
                    let culprit_token = o.culprit.as_ref().map(|(name, pid)| {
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
                            format!("{name}({pid})={culprit_mb:.1}MB/s")
                        } else {
                            format!("{name}={culprit_mb:.1}MB/s")
                        }
                    });
                    let attribution = match culprit_token.as_deref() {
                        Some(culprit) => format!(" culprit={culprit}"),
                        None if top_s.is_empty() => String::new(),
                        None => format!(" top={top_s}"),
                    };
                    let lead = if let Some(culprit) = culprit_token.as_deref() {
                        tr!(
                            format!("ETW确认 {culprit}（持续期均值）"),
                            format!("ETW-confirmed {culprit} (episode average)")
                        )
                    } else if top_s.is_empty() {
                        tr!(
                            "未找到可信进程来源".to_string(),
                            "No reliable process attribution".to_string()
                        )
                    } else if process_io_exact {
                        tr!(
                            format!("ETW观察来源: {top_s}"),
                            format!("ETW-observed sources: {top_s}")
                        )
                    } else {
                        tr!(
                            format!("疑似来源: {top_s}"),
                            format!("Suspected sources: {top_s}")
                        )
                    };
                    let msg = format!(
                        "{kind} scope={alert_scope} source={process_source} event={event_id} physical_w={physical_w_mb:.1}MB/s physical_r={physical_r_mb:.1}MB/s iops={:.0} dur={}s{attribution}",
                        o.avg_write_iops,
                        o.duration_sec
                    );
                    {
                        let mut g = shared.lock().unwrap();
                        upsert_recent_alert(&mut g.status, &event_id, msg.clone(), o.is_new);
                        if o.is_new {
                            match o.kind {
                                AlertKind::Write => g.status.alert_write_today += 1,
                                AlertKind::Read => g.status.alert_read_today += 1,
                            }
                        }
                    }
                    if !o.is_new {
                        continue;
                    }
                    append_log(&log_path, "ALERT", &msg);
                    let title = match (o.kind, o.culprit.is_some()) {
                        (AlertKind::Write, true) => tr!("单应用高频写盘", "App writing hard"),
                        (AlertKind::Read, true) => tr!("单应用扫盘", "App scanning the disk"),
                        (AlertKind::Write, false) => tr!("物理盘高频写入", "Disk write burst"),
                        (AlertKind::Read, false) => tr!("物理盘高频读取", "Disk read burst"),
                    };
                    let exact_process = o.culprit.is_some();
                    let body = alert_toast_body(
                        &lead,
                        o.duration_sec,
                        physical_w_mb,
                        physical_r_mb,
                        exact_process,
                    );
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
                    if !cfg_snap.silent_mode {
                        try_toast(title, &body, &wl_btns);
                    }
                    info!(%kind, source = process_source, %lead, "disk alert");

                    if cfg_snap.persist_stats {
                        let rec = serde_json::json!({
                            "ts": chrono::Utc::now().to_rfc3339(),
                            "kind": kind,
                            "scope": alert_scope,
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
            let notify = g.cfg.codex_notify && !g.cfg.silent_mode;
            let period = g.cfg.codex_scan_period_sec as u64;
            let home = g.cfg.codex_home.clone();
            drop(g);

            if notify && last_codex.elapsed() >= Duration::from_secs(period.max(30)) {
                last_codex = Instant::now();
                let found = scan_codex_logs(&home);
                if !found.is_empty() && found != last_codex_names {
                    last_codex_names = found.clone();
                    let names = found.join(", ");
                    let msg = tr!(
                        format!("检测到 logs: {names}（仅提示，不屏蔽）"),
                        format!("Found logs: {names} (notification only, nothing is blocked)")
                    );
                    append_log(&log_path, "codex", &msg);
                    try_toast(tr!("codex 写盘文件", "Codex log files on disk"), &msg, &[]);
                }
                if found.is_empty() {
                    last_codex_names.clear();
                }
            }
        }

        thread::sleep(sample_interval);
    }
}

#[cfg(test)]
mod ipc_tests {
    use super::*;
    use std::io::Cursor;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn ipc_line_reader_accepts_a_bounded_request() {
        let mut input = Cursor::new(b"{\"cmd\":\"Ping\"}\n".to_vec());
        let line = read_ipc_line(&mut input).unwrap().unwrap();
        assert!(line.ends_with('\n'));
    }

    #[test]
    fn ipc_line_reader_rejects_oversized_input_without_newline() {
        let mut input = Cursor::new(vec![b'x'; disk_watch_core::IPC_MAX_LINE + 1]);
        let error = read_ipc_line(&mut input).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
    }

    #[test]
    fn ipc_slot_reservation_never_exceeds_limit() {
        let gate = AtomicUsize::new(IPC_MAX_INFLIGHT - 1);
        assert!(try_reserve_ipc_slot(&gate));
        assert!(!try_reserve_ipc_slot(&gate));
        assert_eq!(gate.load(Ordering::Acquire), IPC_MAX_INFLIGHT);
    }

    #[test]
    fn app_alert_toast_omits_aggregate_disk_rates() {
        let body = alert_toast_body(
            "ETW确认 indexer(43)=42.0MB/s（持续期均值）",
            3,
            1.0,
            50.0,
            true,
        );
        assert!(body.contains("indexer(43)=42.0MB/s"));
        assert!(!body.contains("物理盘"));
        assert!(!body.contains("50.0"));
    }

    #[test]
    fn alert_toast_body_follows_the_selected_language() {
        let english = disk_watch_core::i18n::with_lang(disk_watch_core::Lang::En, || {
            alert_toast_body("ETW-confirmed indexer(43)=42.0MB/s", 3, 1.0, 50.0, false)
        });
        assert!(english.contains("sustained 3s"));
        assert!(english.contains("physical disk 1.0/50.0 MB/s"));

        let chinese = disk_watch_core::i18n::with_lang(disk_watch_core::Lang::Zh, || {
            alert_toast_body("ETW确认 indexer(43)=42.0MB/s", 3, 1.0, 50.0, false)
        });
        assert!(chinese.contains("持续 3s"));
        assert!(chinese.contains("物理盘 1.0/50.0 MB/s"));
    }

    #[test]
    fn recent_alert_update_replaces_duration_without_duplicating_row() {
        let mut status = StatusSnapshot::default();
        upsert_recent_alert(
            &mut status,
            "session-WRITE-app-42-1000",
            "WRITE event=session-WRITE-app-42-1000 dur=3s".into(),
            true,
        );
        upsert_recent_alert(
            &mut status,
            "session-WRITE-app-42-1000",
            "WRITE event=session-WRITE-app-42-1000 dur=8s".into(),
            false,
        );
        assert_eq!(status.recent_alerts.len(), 1);
        assert!(status.recent_alerts[0].contains("dur=8s"));
        assert_eq!(
            status.last_alert.as_deref(),
            Some(status.recent_alerts[0].as_str())
        );
    }

    #[test]
    fn runtime_config_paths_cannot_be_redirected() {
        let current = Config::default();
        let mut candidate = current.clone();
        candidate.data_dir = PathBuf::from(r"X:\ACDF-test-data");
        assert!(validate_runtime_paths(&current, &candidate).is_err());

        candidate = current.clone();
        candidate.codex_home = PathBuf::from(r"X:\ACDF-test-home");
        assert!(validate_runtime_paths(&current, &candidate).is_err());
    }

    #[test]
    fn etw_process_rates_merges_read_and_write_for_ratio_checks() {
        let writers = vec![EtwProcessBytes {
            name: "indexer".into(),
            pid: 43,
            bytes: 4 * 1024 * 1024,
        }];
        let readers = vec![EtwProcessBytes {
            name: "indexer".into(),
            pid: 43,
            bytes: 20 * 1024 * 1024,
        }];

        let rates = etw_process_rates(&writers, &readers, 2.0);
        assert_eq!(rates.len(), 1);
        assert_eq!(rates[0].pid, 43);
        assert_eq!(rates[0].write_bps, 2.0 * 1024.0 * 1024.0);
        assert_eq!(rates[0].read_bps, 10.0 * 1024.0 * 1024.0);
    }

    #[test]
    fn etw_rate_interval_keeps_real_delay_instead_of_inflating_rates() {
        assert_eq!(etw_rate_interval(Duration::from_secs(5)), 5.0);
        assert_eq!(etw_rate_interval(Duration::from_millis(10)), 0.2);
    }
}
