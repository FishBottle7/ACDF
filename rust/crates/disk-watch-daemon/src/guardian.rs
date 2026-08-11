use super::{append_log, Shared};
use disk_watch_core::{data_dir, GuardianStatus};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const STATUS_PREFIX: &str = "ACDF_GUARDIAN ";

enum WorkerLine {
    Stdout(String),
    Stderr(String),
}

struct ManagedWorker {
    child: Child,
    stdin: ChildStdin,
    lines: Receiver<WorkerLine>,
}

pub(super) fn initial_status(enabled: bool) -> GuardianStatus {
    let mut status = GuardianStatus {
        enabled,
        ..Default::default()
    };
    let path = data_dir().join("guardian-stats.json");
    let Ok(raw) = std::fs::read_to_string(path) else {
        return status;
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return status;
    };
    status.attach_sessions = value_u64(&value, "attach_sessions");
    status.matched_handles = value_u64(&value, "matched_handles");
    status.dropped_write_calls = value_u64(&value, "dropped_write_calls");
    status.dropped_bytes = value_u64(&value, "dropped_bytes");
    status.suppressed_flush_calls = value_u64(&value, "suppressed_flush_calls");
    status.observed_log_entries = value_u64(&value, "observed_log_entries");
    status.observed_log_bytes = value_u64(&value, "observed_log_bytes");
    status.observed_log_handle_discoveries = value_u64(&value, "observed_log_handle_discoveries");
    status.observed_log_write_calls = value_u64(&value, "observed_log_write_calls");
    status.observed_log_write_bytes = value_u64(&value, "observed_log_write_bytes");
    status.observed_log_flush_calls = value_u64(&value, "observed_log_flush_calls");
    status.observed_log_mapped_views = value_u64(&value, "observed_log_mapped_views");
    status.trigger_installs = value_u64(&value, "trigger_installs");
    status.checkpoint_writes = value_u64(&value, "checkpoint_writes");
    status.updated_unix_ms = value
        .get("updated")
        .and_then(|v| v.as_str())
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|t| t.timestamp_millis())
        .unwrap_or(0);
    status
}

fn value_u64(value: &serde_json::Value, name: &str) -> u64 {
    value.get(name).and_then(|v| v.as_u64()).unwrap_or(0)
}

pub(super) fn spawn_manager(shared: Arc<Mutex<Shared>>, log_path: PathBuf) {
    thread::spawn(move || manager_loop(shared, log_path));
}

fn manager_loop(shared: Arc<Mutex<Shared>>, log_path: PathBuf) {
    let mut worker: Option<ManagedWorker> = None;
    let mut retry_at = Instant::now();
    let mut backoff = Duration::from_secs(2);
    let mut last_start_error: Option<String> = None;

    loop {
        let enabled = {
            let g = match shared.lock() {
                Ok(g) => g,
                Err(e) => e.into_inner(),
            };
            g.cfg.codex_hook_enabled
        };
        {
            let mut g = match shared.lock() {
                Ok(g) => g,
                Err(e) => e.into_inner(),
            };
            g.status.guardian.enabled = enabled;
        }

        if !enabled {
            if let Some(active) = worker.take() {
                stop_worker(active);
                append_log(&log_path, "guardian", "stopped by configuration");
            }
            mark_stopped(&shared, false, None);
            thread::sleep(Duration::from_millis(250));
            continue;
        }

        if worker.is_none() && Instant::now() >= retry_at {
            match start_worker() {
                Ok(started) => {
                    let pid = started.child.id();
                    append_log(&log_path, "guardian", &format!("started pid={pid}"));
                    {
                        let mut g = match shared.lock() {
                            Ok(g) => g,
                            Err(e) => e.into_inner(),
                        };
                        g.status.guardian.enabled = true;
                        g.status.guardian.running = true;
                        g.status.guardian.worker_pid = pid;
                        g.status.guardian.last_error = None;
                    }
                    worker = Some(started);
                    last_start_error = None;
                }
                Err(error) => {
                    let message = format!("guardian start failed: {error}");
                    if last_start_error.as_deref() != Some(&message) {
                        append_log(&log_path, "guardian", &message);
                        last_start_error = Some(message.clone());
                    }
                    mark_stopped(&shared, true, Some(message));
                    retry_at = Instant::now() + backoff;
                    backoff = (backoff * 2).min(Duration::from_secs(30));
                }
            }
        }

        let mut exited = None;
        if let Some(active) = worker.as_mut() {
            while let Ok(line) = active.lines.try_recv() {
                match line {
                    WorkerLine::Stdout(line) => {
                        if let Some(mut status) = parse_status_line(&line) {
                            status.enabled = true;
                            status.running = true;
                            if let Ok(mut g) = shared.lock() {
                                g.status.guardian = status;
                            }
                            backoff = Duration::from_secs(2);
                        }
                    }
                    WorkerLine::Stderr(line) if !line.trim().is_empty() => {
                        if let Ok(mut g) = shared.lock() {
                            g.status.guardian.last_error = Some(line.trim().to_string());
                        }
                    }
                    WorkerLine::Stderr(_) => {}
                }
            }
            match active.child.try_wait() {
                Ok(Some(status)) => exited = Some(format!("guardian exited: {status}")),
                Ok(None) => {}
                Err(error) => exited = Some(format!("guardian status failed: {error}")),
            }
        }
        if let Some(message) = exited {
            if let Some(mut ended) = worker.take() {
                let _ = ended.child.wait();
            }
            append_log(&log_path, "guardian", &message);
            mark_stopped(&shared, true, Some(message));
            retry_at = Instant::now() + backoff;
            backoff = (backoff * 2).min(Duration::from_secs(30));
        }

        thread::sleep(Duration::from_millis(100));
    }
}

fn find_guardian() -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("acdf-guardian.exe"));
        }
    }
    let manifest = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    candidates.push(manifest.join("../../target/release/acdf-guardian.exe"));
    candidates.push(manifest.join("../../target/debug/acdf-guardian.exe"));
    candidates.into_iter().find(|p| p.is_file())
}

fn start_worker() -> std::io::Result<ManagedWorker> {
    let path = find_guardian().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::NotFound, "acdf-guardian.exe not found")
    })?;
    let mut command = Command::new(path);
    command
        .arg("--parent-pid")
        .arg(std::process::id().to_string())
        .arg("--codex-home")
        .arg(
            disk_watch_core::Config::load()
                .map(|cfg| cfg.codex_home)
                .unwrap_or_else(|_| disk_watch_core::Config::default().codex_home),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = command.spawn()?;
    let stdin = child.stdin.take().ok_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::BrokenPipe, "guardian stdin unavailable")
    })?;
    let stdout = child.stdout.take().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::BrokenPipe,
            "guardian stdout unavailable",
        )
    })?;
    let stderr = child.stderr.take().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::BrokenPipe,
            "guardian stderr unavailable",
        )
    })?;
    let (tx, lines) = mpsc::channel();
    read_lines(stdout, false, tx.clone());
    read_lines(stderr, true, tx);
    Ok(ManagedWorker {
        child,
        stdin,
        lines,
    })
}

fn read_lines<R: Read + Send + 'static>(reader: R, stderr: bool, tx: mpsc::Sender<WorkerLine>) {
    thread::spawn(move || {
        for line in BufReader::new(reader).lines().map_while(Result::ok) {
            let message = if stderr {
                WorkerLine::Stderr(line)
            } else {
                WorkerLine::Stdout(line)
            };
            if tx.send(message).is_err() {
                break;
            }
        }
    });
}

fn parse_status_line(line: &str) -> Option<GuardianStatus> {
    let start = line.find(STATUS_PREFIX)? + STATUS_PREFIX.len();
    serde_json::from_str(line[start..].trim()).ok()
}

fn stop_worker(mut worker: ManagedWorker) {
    let _ = writeln!(worker.stdin, "stop");
    let _ = worker.stdin.flush();
    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if worker.child.try_wait().ok().flatten().is_some() {
            return;
        }
        thread::sleep(Duration::from_millis(50));
    }
    let _ = worker.child.kill();
    let _ = worker.child.wait();
}

fn mark_stopped(shared: &Arc<Mutex<Shared>>, enabled: bool, error: Option<String>) {
    let mut g = match shared.lock() {
        Ok(g) => g,
        Err(e) => e.into_inner(),
    };
    let status = &mut g.status.guardian;
    status.enabled = enabled;
    status.running = false;
    status.worker_pid = 0;
    status.codex_pids.clear();
    status.attached_pids.clear();
    status.attaching_pids.clear();
    status.tracked_handles = 0;
    status.trigger_active = false;
    status.protected_database = None;
    status.observer_ready = false;
    status.last_error = error;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_guardian_status_prefix() {
        let status = parse_status_line(
            "ACDF_GUARDIAN {\"enabled\":true,\"running\":true,\"worker_pid\":9,\"attached_pids\":[42]}",
        )
        .unwrap();
        assert_eq!(status.worker_pid, 9);
        assert_eq!(status.attached_pids, vec![42]);
    }
}
