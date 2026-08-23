//! ACDF Guardian: persistent SQLite trigger protection plus isolated telemetry.
//!
//! The SQLite trigger performs the drop. Frida only observes the log INSERT
//! builder and never replaces file APIs or changes SQLite return values.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod sqlite_trigger;

use anyhow::{bail, Context, Result};
use disk_watch_core::{data_dir, GuardianStatus};
use serde::{Deserialize, Serialize};
use sqlite_trigger::{ensure_trigger, fingerprint, latest_logs_database, EnsureOutcome};
use std::collections::{BTreeSet, HashMap};
use std::env;
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::thread;
use std::time::{Duration, Instant, SystemTime};
use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};

const STATUS_PREFIX: &str = "ACDF_GUARDIAN ";
const HOOK_PREFIX: &str = "ACDF_EVENT ";
const LOOP_WAIT: Duration = Duration::from_millis(250);
const EMIT_EVERY: Duration = Duration::from_secs(1);
const PERSIST_EVERY: Duration = Duration::from_secs(10 * 60);
const PROCESS_SCAN_ACTIVE: Duration = Duration::from_secs(1);
const PROCESS_SCAN_IDLE: Duration = Duration::from_secs(2);
const TRIGGER_DISCOVERY_EVERY: Duration = Duration::from_secs(2);
const TRIGGER_VERIFY_EVERY: Duration = Duration::from_secs(30);

#[derive(Default)]
struct Args {
    parent_pid: u32,
    frida: Option<PathBuf>,
    script: Option<PathBuf>,
    codex_home: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct Counters {
    create_hit: u64,
    drop_write: u64,
    drop_bytes: u64,
    real_write: u64,
    flush_drop: u64,
    tracked: u64,
    observed_entries: u64,
    observed_bytes: u64,
    log_handle_discoveries: u64,
    tracked_log_handles: u64,
    log_write_calls: u64,
    log_write_bytes: u64,
    log_flush_calls: u64,
    log_mapped_views: u64,
}

impl Counters {
    fn add_assign(&mut self, rhs: Self) {
        self.create_hit = self.create_hit.saturating_add(rhs.create_hit);
        self.drop_write = self.drop_write.saturating_add(rhs.drop_write);
        self.drop_bytes = self.drop_bytes.saturating_add(rhs.drop_bytes);
        self.real_write = self.real_write.saturating_add(rhs.real_write);
        self.flush_drop = self.flush_drop.saturating_add(rhs.flush_drop);
        self.observed_entries = self.observed_entries.saturating_add(rhs.observed_entries);
        self.observed_bytes = self.observed_bytes.saturating_add(rhs.observed_bytes);
        self.log_handle_discoveries = self
            .log_handle_discoveries
            .saturating_add(rhs.log_handle_discoveries);
        self.log_write_calls = self.log_write_calls.saturating_add(rhs.log_write_calls);
        self.log_write_bytes = self.log_write_bytes.saturating_add(rhs.log_write_bytes);
        self.log_flush_calls = self.log_flush_calls.saturating_add(rhs.log_flush_calls);
        self.log_mapped_views = self.log_mapped_views.saturating_add(rhs.log_mapped_views);
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
struct LifetimeStats {
    schema: u32,
    updated: String,
    attach_sessions: u64,
    matched_handles: u64,
    dropped_write_calls: u64,
    dropped_bytes: u64,
    suppressed_flush_calls: u64,
    observed_log_entries: u64,
    observed_log_bytes: u64,
    observed_log_handle_discoveries: u64,
    observed_log_write_calls: u64,
    observed_log_write_bytes: u64,
    observed_log_flush_calls: u64,
    observed_log_mapped_views: u64,
    trigger_installs: u64,
    checkpoint_writes: u64,
}

#[derive(Debug, Deserialize)]
struct HookEvent {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    pid: u32,
    #[serde(default, rename = "createHit")]
    create_hit: u64,
    #[serde(default, rename = "dropWrite")]
    drop_write: u64,
    #[serde(default, rename = "dropBytes")]
    drop_bytes: u64,
    #[serde(default, rename = "realWrite")]
    real_write: u64,
    #[serde(default, rename = "flushDrop")]
    flush_drop: u64,
    #[serde(default)]
    tracked: u64,
    #[serde(default, rename = "observedEntries")]
    observed_entries: u64,
    #[serde(default, rename = "observedBytes")]
    observed_bytes: u64,
    #[serde(default, rename = "logHandleDiscoveries")]
    log_handle_discoveries: u64,
    #[serde(default, rename = "trackedLogHandles")]
    tracked_log_handles: u64,
    #[serde(default, rename = "logWriteCalls")]
    log_write_calls: u64,
    #[serde(default, rename = "logWriteBytes")]
    log_write_bytes: u64,
    #[serde(default, rename = "logFlushCalls")]
    log_flush_calls: u64,
    #[serde(default, rename = "logMappedViews")]
    log_mapped_views: u64,
    #[serde(default)]
    error: Option<String>,
}

impl HookEvent {
    fn counters(&self) -> Counters {
        Counters {
            create_hit: self.create_hit,
            drop_write: self.drop_write,
            drop_bytes: self.drop_bytes,
            real_write: self.real_write,
            flush_drop: self.flush_drop,
            tracked: self.tracked,
            observed_entries: self.observed_entries,
            observed_bytes: self.observed_bytes,
            log_handle_discoveries: self.log_handle_discoveries,
            tracked_log_handles: self.tracked_log_handles,
            log_write_calls: self.log_write_calls,
            log_write_bytes: self.log_write_bytes,
            log_flush_calls: self.log_flush_calls,
            log_mapped_views: self.log_mapped_views,
        }
    }
}

#[derive(Debug, Clone)]
struct ProtectedDatabase {
    path: PathBuf,
    fingerprint: sqlite_trigger::DatabaseFingerprint,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DirectoryStamp {
    created: Option<SystemTime>,
    modified: Option<SystemTime>,
}

struct FridaSession {
    child: Child,
    _stdin: ChildStdin,
    ready: bool,
    counters: Counters,
}

struct OutputLine {
    pid: u32,
    stderr: bool,
    text: String,
}

#[cfg(windows)]
struct FridaJob {
    handle: std::os::windows::io::OwnedHandle,
}

#[cfg(windows)]
impl FridaJob {
    fn new() -> Result<Self> {
        use std::os::windows::io::{AsRawHandle, FromRawHandle};
        use windows::Win32::System::JobObjects::{
            CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };

        let handle = unsafe { CreateJobObjectW(None, None) }.context("create Frida job object")?;
        let handle = unsafe { std::os::windows::io::OwnedHandle::from_raw_handle(handle.0) };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        unsafe {
            SetInformationJobObject(
                windows::Win32::Foundation::HANDLE(handle.as_raw_handle()),
                JobObjectExtendedLimitInformation,
                std::ptr::addr_of!(limits).cast(),
                std::mem::size_of_val(&limits) as u32,
            )
        }
        .context("enable kill-on-close for Frida job object")?;
        Ok(Self { handle })
    }

    fn assign(&self, child: &Child) -> Result<()> {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::JobObjects::AssignProcessToJobObject;

        unsafe {
            AssignProcessToJobObject(
                HANDLE(self.handle.as_raw_handle()),
                HANDLE(child.as_raw_handle()),
            )
        }
        .context("assign Frida to kill-on-close job object")
    }
}

#[cfg(not(windows))]
struct FridaJob;

#[cfg(not(windows))]
impl FridaJob {
    fn new() -> Result<Self> {
        Ok(Self)
    }

    fn assign(&self, _child: &Child) -> Result<()> {
        Ok(())
    }
}

fn main() {
    if let Err(error) = run() {
        let status = GuardianStatus {
            enabled: true,
            running: false,
            worker_pid: std::process::id(),
            last_error: Some(format!("{error:#}")),
            updated_unix_ms: chrono::Utc::now().timestamp_millis(),
            ..Default::default()
        };
        emit_status(&status);
        std::process::exit(1);
    }
}

fn run() -> Result<()> {
    let args = parse_args()?;
    let codex_home = args.codex_home.unwrap_or_else(default_codex_home);
    let mut observer_error = None;
    let frida = match args.frida.map(Ok).unwrap_or_else(find_frida) {
        Ok(path) if path.is_file() => Some(path),
        Ok(path) => {
            observer_error = Some(format!("frida executable not found: {}", path.display()));
            None
        }
        Err(error) => {
            observer_error = Some(format!("observer unavailable: {error:#}"));
            None
        }
    };
    let script = match args.script.map(Ok).unwrap_or_else(find_hook_script) {
        Ok(path) if path.is_file() => Some(path),
        Ok(path) => {
            observer_error = Some(format!("hook script not found: {}", path.display()));
            None
        }
        Err(error) => {
            observer_error = Some(format!("observer unavailable: {error:#}"));
            None
        }
    };
    let frida_job = if frida.is_some() && script.is_some() {
        match FridaJob::new() {
            Ok(job) => Some(job),
            Err(error) => {
                observer_error = Some(format!("observer job unavailable: {error:#}"));
                None
            }
        }
    } else {
        None
    };

    let stats_path = data_dir().join("guardian-stats.json");
    let base = load_lifetime(&stats_path);
    let mut completed = Counters::default();
    let mut run_attach_sessions = 0u64;
    let mut run_trigger_installs = 0u64;
    let mut checkpoint_writes = base.checkpoint_writes;
    let mut last_persisted = base.clone();
    let mut sessions: HashMap<u32, FridaSession> = HashMap::new();
    let mut retry_after: HashMap<u32, Instant> = HashMap::new();
    let mut protected_database: Option<ProtectedDatabase> = None;
    let mut trigger_error: Option<String> = None;
    let mut stats_error: Option<String> = None;
    let (line_tx, line_rx) = mpsc::channel::<OutputLine>();
    let stop = Arc::new(AtomicBool::new(false));
    if args.parent_pid != 0 {
        watch_stdin(Arc::clone(&stop));
    }

    let mut system = System::new();
    let mut codex_pids = BTreeSet::new();
    let now = Instant::now();
    let mut last_emit = now.checked_sub(EMIT_EVERY).unwrap_or(now);
    let mut last_persist = Instant::now();
    let mut last_process_scan = now.checked_sub(PROCESS_SCAN_IDLE).unwrap_or(now);
    let mut last_trigger_discovery = now.checked_sub(TRIGGER_DISCOVERY_EVERY).unwrap_or(now);
    let mut last_trigger_verify = Instant::now();
    let mut codex_directory_stamp = None;

    loop {
        let process_scan_every = if codex_pids.is_empty() {
            PROCESS_SCAN_IDLE
        } else {
            PROCESS_SCAN_ACTIVE
        };
        if last_process_scan.elapsed() >= process_scan_every {
            // Names and PIDs are enough here. The default sysinfo refresh also
            // collects CPU, memory, disk usage and executable paths for every
            // process, none of which guardian uses.
            system.refresh_processes_specifics(
                ProcessesToUpdate::All,
                true,
                ProcessRefreshKind::nothing(),
            );
            codex_pids = native_codex_pids(&system);
            last_process_scan = Instant::now();
        }
        if stop.load(Ordering::Relaxed) || !parent_is_alive(&system, args.parent_pid) {
            break;
        }

        if last_trigger_discovery.elapsed() >= TRIGGER_DISCOVERY_EVERY {
            match refresh_trigger_on_directory_change(
                &codex_home,
                &mut codex_directory_stamp,
                &mut protected_database,
            ) {
                Ok(Some(installed)) => {
                    if installed {
                        run_trigger_installs = run_trigger_installs.saturating_add(1);
                    }
                    trigger_error = None;
                }
                Ok(None) => {}
                Err(error) => {
                    protected_database = None;
                    trigger_error = Some(format!("trigger protection unavailable: {error:#}"));
                }
            }
            last_trigger_discovery = Instant::now();
        }

        if last_trigger_verify.elapsed() >= TRIGGER_VERIFY_EVERY {
            match refresh_trigger(&codex_home, &mut protected_database) {
                Ok(installed) => {
                    if installed {
                        run_trigger_installs = run_trigger_installs.saturating_add(1);
                    }
                    trigger_error = None;
                }
                Err(error) => {
                    protected_database = None;
                    trigger_error = Some(format!("trigger protection unavailable: {error:#}"));
                }
            }
            last_trigger_verify = Instant::now();
        }

        drain_output(
            &line_rx,
            &mut sessions,
            &mut run_attach_sessions,
            &mut observer_error,
        );

        let ended: Vec<u32> = sessions
            .iter_mut()
            .filter_map(|(&pid, session)| match session.child.try_wait() {
                Ok(Some(status)) => {
                    if !status.success() {
                        observer_error = Some(format!("Frida PID {pid} exited: {status}"));
                    }
                    Some(pid)
                }
                Ok(None) => None,
                Err(error) => {
                    observer_error = Some(format!("Frida PID {pid} status failed: {error}"));
                    Some(pid)
                }
            })
            .collect();
        for pid in ended {
            if let Some(session) = sessions.remove(&pid) {
                completed.add_assign(session.counters);
            }
            retry_after.insert(pid, Instant::now() + Duration::from_secs(2));
        }

        if protected_database.is_none() {
            stop_sessions(&mut sessions, &mut completed);
        } else if let (Some(frida), Some(script), Some(job)) =
            (frida.as_ref(), script.as_ref(), frida_job.as_ref())
        {
            for &pid in &codex_pids {
                if sessions.contains_key(&pid)
                    || retry_after
                        .get(&pid)
                        .map(|at| *at > Instant::now())
                        .unwrap_or(false)
                {
                    continue;
                }
                match spawn_frida(pid, frida, script, job, line_tx.clone()) {
                    Ok(session) => {
                        sessions.insert(pid, session);
                        retry_after.remove(&pid);
                    }
                    Err(error) => {
                        observer_error = Some(format!("attach PID {pid}: {error:#}"));
                        retry_after.insert(pid, Instant::now() + Duration::from_secs(5));
                    }
                }
            }
        }
        retry_after.retain(|pid, _| codex_pids.contains(pid));

        let last_error = trigger_error
            .clone()
            .or_else(|| observer_error.clone())
            .or_else(|| stats_error.clone());

        if last_emit.elapsed() >= EMIT_EVERY {
            let status = make_status(
                &base,
                completed,
                run_attach_sessions,
                run_trigger_installs,
                checkpoint_writes,
                &codex_pids,
                &sessions,
                protected_database.as_ref(),
                last_error.clone(),
            );
            emit_status(&status);
            last_emit = Instant::now();
        }

        if last_persist.elapsed() >= PERSIST_EVERY {
            let status = make_status(
                &base,
                completed,
                run_attach_sessions,
                run_trigger_installs,
                checkpoint_writes,
                &codex_pids,
                &sessions,
                protected_database.as_ref(),
                last_error.clone(),
            );
            let mut lifetime = lifetime_from_status(&status);
            if lifetime_work_numbers(&lifetime) != lifetime_work_numbers(&last_persisted) {
                lifetime.checkpoint_writes = checkpoint_writes.saturating_add(1);
                match persist_lifetime(&stats_path, &lifetime) {
                    Ok(()) => {
                        checkpoint_writes = lifetime.checkpoint_writes;
                        last_persisted = lifetime;
                        stats_error = None;
                    }
                    Err(error) => {
                        stats_error = Some(format!("persist guardian stats: {error:#}"));
                    }
                }
            }
            last_persist = Instant::now();
        }

        thread::sleep(LOOP_WAIT);
    }

    stop_sessions(&mut sessions, &mut completed);
    let final_status = make_status(
        &base,
        completed,
        run_attach_sessions,
        run_trigger_installs,
        checkpoint_writes,
        &BTreeSet::new(),
        &sessions,
        protected_database.as_ref(),
        trigger_error.or(observer_error).or(stats_error),
    );
    let mut lifetime = lifetime_from_status(&final_status);
    if lifetime_work_numbers(&lifetime) != lifetime_work_numbers(&last_persisted) {
        lifetime.checkpoint_writes = checkpoint_writes.saturating_add(1);
        persist_lifetime(&stats_path, &lifetime)?;
    }
    Ok(())
}

fn parse_args() -> Result<Args> {
    let mut parsed = Args::default();
    let mut args = env::args_os().skip(1);
    while let Some(arg) = args.next() {
        match arg.to_string_lossy().as_ref() {
            "--parent-pid" => {
                parsed.parent_pid = args
                    .next()
                    .context("--parent-pid requires a value")?
                    .to_string_lossy()
                    .parse()
                    .context("invalid --parent-pid")?;
            }
            "--frida" => {
                parsed.frida = Some(args.next().context("--frida requires a path")?.into())
            }
            "--script" => {
                parsed.script = Some(args.next().context("--script requires a path")?.into())
            }
            "--codex-home" => {
                parsed.codex_home =
                    Some(args.next().context("--codex-home requires a path")?.into())
            }
            other => bail!("unknown argument: {other}"),
        }
    }
    Ok(parsed)
}

fn default_codex_home() -> PathBuf {
    env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("USERPROFILE").map(|home| PathBuf::from(home).join(".codex")))
        .unwrap_or_else(|| PathBuf::from(r".\.codex"))
}

fn refresh_trigger(codex_home: &Path, protected: &mut Option<ProtectedDatabase>) -> Result<bool> {
    let Some(path) = latest_logs_database(codex_home) else {
        *protected = None;
        return Ok(false);
    };
    let current_fingerprint =
        fingerprint(&path).with_context(|| format!("fingerprint {}", path.display()))?;
    if protected
        .as_ref()
        .is_some_and(|known| known.path == path && known.fingerprint == current_fingerprint)
    {
        return Ok(false);
    }

    let outcome = ensure_trigger(&path)?;
    if outcome == EnsureOutcome::MissingTable {
        *protected = None;
        return Ok(false);
    }
    let installed = outcome == EnsureOutcome::Installed;
    *protected = Some(ProtectedDatabase {
        fingerprint: fingerprint(&path)
            .with_context(|| format!("fingerprint protected {}", path.display()))?,
        path,
    });
    Ok(installed)
}

fn directory_stamp(path: &Path) -> std::io::Result<DirectoryStamp> {
    let metadata = fs::metadata(path)?;
    Ok(DirectoryStamp {
        created: metadata.created().ok(),
        modified: metadata.modified().ok(),
    })
}

fn refresh_trigger_on_directory_change(
    codex_home: &Path,
    previous_stamp: &mut Option<DirectoryStamp>,
    protected: &mut Option<ProtectedDatabase>,
) -> Result<Option<bool>> {
    let current_stamp = directory_stamp(codex_home)
        .with_context(|| format!("inspect Codex home {}", codex_home.display()))?;
    if previous_stamp.as_ref() == Some(&current_stamp) {
        return Ok(None);
    }
    *previous_stamp = Some(current_stamp);
    refresh_trigger(codex_home, protected).map(Some)
}

fn stop_sessions(sessions: &mut HashMap<u32, FridaSession>, completed: &mut Counters) {
    for (_, mut session) in sessions.drain() {
        let _ = session.child.kill();
        let _ = session.child.wait();
        completed.add_assign(session.counters);
    }
}

fn find_frida() -> Result<PathBuf> {
    if let Some(p) = env::var_os("ACDF_FRIDA") {
        let p = PathBuf::from(p);
        if p.is_file() {
            return Ok(p);
        }
    }
    if let Some(path) = env::var_os("PATH") {
        for dir in env::split_paths(&path) {
            let p = dir.join("frida.exe");
            if p.is_file() {
                return Ok(p);
            }
        }
    }
    let mut candidates = Vec::new();
    if let Some(appdata) = env::var_os("APPDATA") {
        for version in ["314", "313", "312", "311", "310"] {
            candidates.push(
                PathBuf::from(&appdata)
                    .join("Python")
                    .join(format!("Python{version}"))
                    .join("Scripts")
                    .join("frida.exe"),
            );
        }
    }
    if let Some(local) = env::var_os("LOCALAPPDATA") {
        for version in ["314", "313", "312", "311", "310"] {
            candidates.push(
                PathBuf::from(&local)
                    .join("Programs")
                    .join("Python")
                    .join(format!("Python{version}"))
                    .join("Scripts")
                    .join("frida.exe"),
            );
        }
    }
    candidates
        .into_iter()
        .find(|p| p.is_file())
        .context("frida-tools not found; install with: py -m pip install --user frida-tools")
}

fn find_hook_script() -> Result<PathBuf> {
    if let Some(p) = env::var_os("ACDF_HOOK_SCRIPT") {
        let p = PathBuf::from(p);
        if p.is_file() {
            return Ok(p);
        }
    }
    let mut candidates = Vec::new();
    if let Ok(exe) = env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("tools/exp-write-hook/observe_log_inserts.js"));
            candidates.push(dir.join("exp-write-hook/observe_log_inserts.js"));
            candidates.push(dir.join("../../../tools/exp-write-hook/observe_log_inserts.js"));
        }
    }
    candidates.push(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../../tools/exp-write-hook/observe_log_inserts.js"),
    );
    candidates
        .into_iter()
        .find(|p| p.is_file())
        .context("tools/exp-write-hook/observe_log_inserts.js not found")
}

fn parent_is_alive(system: &System, parent_pid: u32) -> bool {
    parent_pid == 0 || system.process(Pid::from_u32(parent_pid)).is_some()
}

fn native_codex_pids(system: &System) -> BTreeSet<u32> {
    system
        .processes()
        .iter()
        .filter_map(|(pid, process)| {
            let name = process.name().to_string_lossy();
            if name.eq_ignore_ascii_case("codex") || name.eq_ignore_ascii_case("codex.exe") {
                Some(pid.as_u32())
            } else {
                None
            }
        })
        .collect()
}

fn spawn_frida(
    pid: u32,
    frida: &Path,
    script: &Path,
    job: &FridaJob,
    tx: mpsc::Sender<OutputLine>,
) -> Result<FridaSession> {
    let mut command = Command::new(frida);
    command
        .arg("-p")
        .arg(pid.to_string())
        .arg("-l")
        .arg(script)
        .arg("--no-auto-reload")
        .arg("--exit-on-error")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    let mut child = command.spawn().context("start frida")?;
    if let Err(error) = job.assign(&child) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(error);
    }
    let stdin = child.stdin.take().context("capture frida stdin")?;
    let stdout = child.stdout.take().context("capture frida stdout")?;
    let stderr = child.stderr.take().context("capture frida stderr")?;
    read_pipe(pid, false, stdout, tx.clone());
    read_pipe(pid, true, stderr, tx);
    Ok(FridaSession {
        child,
        _stdin: stdin,
        ready: false,
        counters: Counters::default(),
    })
}

fn read_pipe<R: Read + Send + 'static>(
    pid: u32,
    stderr: bool,
    pipe: R,
    tx: mpsc::Sender<OutputLine>,
) {
    thread::spawn(move || {
        for line in BufReader::new(pipe).lines().map_while(Result::ok) {
            if tx
                .send(OutputLine {
                    pid,
                    stderr,
                    text: line,
                })
                .is_err()
            {
                break;
            }
        }
    });
}

fn parse_hook_event(line: &str) -> Option<HookEvent> {
    let start = line.find(HOOK_PREFIX)? + HOOK_PREFIX.len();
    serde_json::from_str(line[start..].trim()).ok()
}

fn drain_output(
    rx: &mpsc::Receiver<OutputLine>,
    sessions: &mut HashMap<u32, FridaSession>,
    run_attach_sessions: &mut u64,
    last_error: &mut Option<String>,
) {
    while let Ok(line) = rx.try_recv() {
        if let Some(event) = parse_hook_event(&line.text) {
            let pid = if event.pid == 0 { line.pid } else { event.pid };
            let Some(session) = sessions.get_mut(&pid) else {
                continue;
            };
            match event.kind.as_str() {
                "ready" | "stats" => {
                    if !session.ready {
                        session.ready = true;
                        *run_attach_sessions = run_attach_sessions.saturating_add(1);
                    }
                    session.counters = event.counters();
                    *last_error = None;
                }
                "error" => {
                    *last_error = event.error.or_else(|| Some(line.text));
                }
                _ => {}
            }
        } else if line.stderr
            && (line.text.contains("Failed")
                || line.text.contains("Error")
                || line.text.contains("unable"))
        {
            *last_error = Some(format!("Frida PID {}: {}", line.pid, line.text.trim()));
        }
    }
}

fn total_counters(completed: Counters, sessions: &HashMap<u32, FridaSession>) -> Counters {
    let mut total = completed;
    for session in sessions.values() {
        total.add_assign(session.counters);
        total.tracked = total.tracked.saturating_add(session.counters.tracked);
        total.tracked_log_handles = total
            .tracked_log_handles
            .saturating_add(session.counters.tracked_log_handles);
    }
    total
}

fn make_status(
    base: &LifetimeStats,
    completed: Counters,
    run_attach_sessions: u64,
    run_trigger_installs: u64,
    checkpoint_writes: u64,
    codex_pids: &BTreeSet<u32>,
    sessions: &HashMap<u32, FridaSession>,
    protected: Option<&ProtectedDatabase>,
    last_error: Option<String>,
) -> GuardianStatus {
    let total = total_counters(completed, sessions);
    let mut attached_pids: Vec<u32> = sessions
        .iter()
        .filter_map(|(&pid, s)| s.ready.then_some(pid))
        .collect();
    let mut attaching_pids: Vec<u32> = sessions
        .iter()
        .filter_map(|(&pid, s)| (!s.ready).then_some(pid))
        .collect();
    attached_pids.sort_unstable();
    attaching_pids.sort_unstable();
    GuardianStatus {
        enabled: true,
        running: true,
        worker_pid: std::process::id(),
        codex_pids: codex_pids.iter().copied().collect(),
        attached_pids,
        attaching_pids,
        tracked_handles: total.tracked,
        matched_handles: base.matched_handles.saturating_add(total.create_hit),
        dropped_write_calls: base.dropped_write_calls.saturating_add(total.drop_write),
        dropped_bytes: base.dropped_bytes.saturating_add(total.drop_bytes),
        suppressed_flush_calls: base.suppressed_flush_calls.saturating_add(total.flush_drop),
        attach_sessions: base.attach_sessions.saturating_add(run_attach_sessions),
        observed_log_entries: base
            .observed_log_entries
            .saturating_add(total.observed_entries),
        observed_log_bytes: base.observed_log_bytes.saturating_add(total.observed_bytes),
        observed_log_handle_discoveries: base
            .observed_log_handle_discoveries
            .saturating_add(total.log_handle_discoveries),
        tracked_log_handles: total.tracked_log_handles,
        observed_log_write_calls: base
            .observed_log_write_calls
            .saturating_add(total.log_write_calls),
        observed_log_write_bytes: base
            .observed_log_write_bytes
            .saturating_add(total.log_write_bytes),
        observed_log_flush_calls: base
            .observed_log_flush_calls
            .saturating_add(total.log_flush_calls),
        observed_log_mapped_views: base
            .observed_log_mapped_views
            .saturating_add(total.log_mapped_views),
        trigger_installs: base.trigger_installs.saturating_add(run_trigger_installs),
        checkpoint_writes,
        trigger_active: protected.is_some(),
        protected_database: protected.map(|db| db.path.to_string_lossy().into_owned()),
        observer_ready: sessions.values().any(|session| session.ready),
        last_error,
        updated_unix_ms: chrono::Utc::now().timestamp_millis(),
    }
}

fn emit_status(status: &GuardianStatus) {
    if let Ok(json) = serde_json::to_string(status) {
        println!("{STATUS_PREFIX}{json}");
        let _ = std::io::stdout().flush();
    }
}

fn load_lifetime(path: &Path) -> LifetimeStats {
    fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_else(|| LifetimeStats {
            schema: 3,
            ..Default::default()
        })
}

fn lifetime_from_status(status: &GuardianStatus) -> LifetimeStats {
    LifetimeStats {
        schema: 3,
        updated: chrono::Utc::now().to_rfc3339(),
        attach_sessions: status.attach_sessions,
        matched_handles: status.matched_handles,
        dropped_write_calls: status.dropped_write_calls,
        dropped_bytes: status.dropped_bytes,
        suppressed_flush_calls: status.suppressed_flush_calls,
        observed_log_entries: status.observed_log_entries,
        observed_log_bytes: status.observed_log_bytes,
        observed_log_handle_discoveries: status.observed_log_handle_discoveries,
        observed_log_write_calls: status.observed_log_write_calls,
        observed_log_write_bytes: status.observed_log_write_bytes,
        observed_log_flush_calls: status.observed_log_flush_calls,
        observed_log_mapped_views: status.observed_log_mapped_views,
        trigger_installs: status.trigger_installs,
        checkpoint_writes: status.checkpoint_writes,
    }
}

fn lifetime_work_numbers(stats: &LifetimeStats) -> [u64; 14] {
    [
        stats.attach_sessions,
        stats.matched_handles,
        stats.dropped_write_calls,
        stats.dropped_bytes,
        stats.suppressed_flush_calls,
        stats.observed_log_entries,
        stats.observed_log_bytes,
        stats.observed_log_handle_discoveries,
        stats.observed_log_write_calls,
        stats.observed_log_write_bytes,
        stats.observed_log_flush_calls,
        stats.observed_log_mapped_views,
        stats.trigger_installs,
        u64::from(stats.schema),
    ]
}

fn persist_lifetime(path: &Path, stats: &LifetimeStats) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, serde_json::to_vec_pretty(stats)?)
        .with_context(|| format!("write {}", path.display()))
}

fn watch_stdin(stop: Arc<AtomicBool>) {
    thread::spawn(move || {
        let mut line = String::new();
        let _ = std::io::stdin().read_line(&mut line);
        stop.store(true, Ordering::Relaxed);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_prefixed_hook_event() {
        let event = parse_hook_event(
            "[acdf-observe] ACDF_EVENT {\"type\":\"stats\",\"pid\":42,\"observedEntries\":7,\"observedBytes\":99}",
        )
        .unwrap();
        assert_eq!(event.pid, 42);
        assert_eq!(event.observed_entries, 7);
        assert_eq!(event.observed_bytes, 99);
    }

    #[test]
    fn total_keeps_persisted_base_separate() {
        let base = LifetimeStats {
            schema: 2,
            dropped_write_calls: 10,
            dropped_bytes: 100,
            ..Default::default()
        };
        let status = make_status(
            &base,
            Counters {
                drop_write: 2,
                drop_bytes: 20,
                ..Default::default()
            },
            1,
            0,
            0,
            &BTreeSet::new(),
            &HashMap::new(),
            None,
            None,
        );
        assert_eq!(status.dropped_write_calls, 12);
        assert_eq!(status.dropped_bytes, 120);
    }

    #[test]
    fn unchanged_codex_directory_skips_database_refresh() {
        let root = std::env::temp_dir().join(format!(
            "acdf-guardian-cache-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or_default()
        ));
        fs::create_dir_all(&root).unwrap();
        let mut stamp = None;
        let mut protected = None;

        assert_eq!(
            refresh_trigger_on_directory_change(&root, &mut stamp, &mut protected).unwrap(),
            Some(false)
        );
        assert_eq!(
            refresh_trigger_on_directory_change(&root, &mut stamp, &mut protected).unwrap(),
            None
        );

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn resident_scans_do_not_regress_to_subsecond_full_refreshes() {
        assert!(PROCESS_SCAN_ACTIVE >= Duration::from_secs(1));
        assert!(PROCESS_SCAN_IDLE >= PROCESS_SCAN_ACTIVE);
        assert!(TRIGGER_DISCOVERY_EVERY >= Duration::from_secs(2));
        assert!(TRIGGER_VERIFY_EVERY >= Duration::from_secs(30));
    }
}
