//! Experimental physical-disk ETW consumer (opt-in via `etw_disk`).
//!
//! Byte counters from Microsoft-Windows-Kernel-Disk events (ID 10=Read, 11=Write).
//! Needs elevated rights on many systems. Default off — PDH remains primary.

use std::collections::HashMap;
#[cfg(windows)]
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const ETW_SESSION_NAME: &str = "ACDF-DiskIO";
const KERNEL_DISK_PROVIDER: &str = "C7BDE69A-E1E0-4177-B6EF-283AD1525271";
const KERNEL_DISK_ANALYTIC_KEYWORD: u64 = 0x8000_0000_0000_0000;

#[derive(Debug, Clone, Default)]
pub struct EtwDiskDelta {
    pub write_bytes: u64,
    pub read_bytes: u64,
    pub events: u64,
    pub writers: Vec<EtwProcessBytes>,
    pub readers: Vec<EtwProcessBytes>,
}

#[derive(Debug, Clone)]
pub struct EtwProcessBytes {
    pub name: String,
    pub pid: u32,
    pub bytes: u64,
}

struct Acc {
    write_bytes: u64,
    read_bytes: u64,
    events: u64,
    by_w: HashMap<(u32, String), u64>,
    by_r: HashMap<(u32, String), u64>,
    names: HashMap<u32, String>,
    last_name_refresh: Instant,
}

impl Default for Acc {
    fn default() -> Self {
        let now = Instant::now();
        Self {
            write_bytes: 0,
            read_bytes: 0,
            events: 0,
            by_w: HashMap::new(),
            by_r: HashMap::new(),
            names: HashMap::new(),
            last_name_refresh: now.checked_sub(Duration::from_secs(60)).unwrap_or(now),
        }
    }
}

pub struct EtwDiskProbe {
    running: Arc<AtomicBool>,
    events_total: Arc<AtomicU64>,
    acc: Arc<Mutex<Acc>>,
    err: Arc<Mutex<Option<String>>>,
    join: Option<thread::JoinHandle<()>>,
}

impl EtwDiskProbe {
    pub fn start() -> Result<Self, String> {
        #[cfg(windows)]
        {
            start_windows()
        }
        #[cfg(not(windows))]
        {
            Err("ETW only on Windows".into())
        }
    }

    pub fn is_alive(&self) -> bool {
        self.running.load(Ordering::Relaxed)
            && self.err.lock().map(|e| e.is_none()).unwrap_or(false)
    }

    pub fn error(&self) -> Option<String> {
        self.err.lock().ok().and_then(|e| e.clone())
    }

    pub fn events_total(&self) -> u64 {
        self.events_total.load(Ordering::Relaxed)
    }

    /// Drain counters since last call (for rate / rank integration).
    pub fn take_delta(&self) -> EtwDiskDelta {
        let mut g = match self.acc.lock() {
            Ok(g) => g,
            Err(e) => e.into_inner(),
        };
        let mut writers: Vec<_> = g
            .by_w
            .drain()
            .map(|((pid, name), bytes)| EtwProcessBytes { name, pid, bytes })
            .collect();
        let mut readers: Vec<_> = g
            .by_r
            .drain()
            .map(|((pid, name), bytes)| EtwProcessBytes { name, pid, bytes })
            .collect();
        writers.sort_by(|a, b| b.bytes.cmp(&a.bytes));
        readers.sort_by(|a, b| b.bytes.cmp(&a.bytes));
        writers.truncate(20);
        readers.truncate(20);
        EtwDiskDelta {
            write_bytes: std::mem::take(&mut g.write_bytes),
            read_bytes: std::mem::take(&mut g.read_bytes),
            events: std::mem::take(&mut g.events),
            writers,
            readers,
        }
    }
}

impl Drop for EtwDiskProbe {
    fn drop(&mut self) {
        self.running.store(false, Ordering::SeqCst);
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

#[cfg(windows)]
fn start_windows() -> Result<EtwDiskProbe, String> {
    use ferrisetw::parser::Parser;
    use ferrisetw::provider::Provider;
    use ferrisetw::schema_locator::SchemaLocator;
    use ferrisetw::trace::{TraceProperties, TraceTrait, UserTrace};
    use ferrisetw::EventRecord;

    let running = Arc::new(AtomicBool::new(true));
    let events_total = Arc::new(AtomicU64::new(0));
    let acc = Arc::new(Mutex::new(Acc::default()));
    let err = Arc::new(Mutex::new(None));

    let running_t = Arc::clone(&running);
    let events_t = Arc::clone(&events_total);
    let acc_t = Arc::clone(&acc);
    let err_t = Arc::clone(&err);

    let (tx, rx) = std::sync::mpsc::channel::<Result<(), String>>();

    let join = thread::Builder::new()
        .name("acdf-etw-disk".into())
        .spawn(move || {
            // A forced daemon restart cannot run Drop. Reuse one ACDF-owned name so
            // a new elevated instance can clean only its own stale kernel session.
            let _ = ferrisetw::trace::stop_trace_by_name(ETW_SESSION_NAME);
            thread::sleep(Duration::from_millis(150));

            let mut last_error = None;
            for attempt in 0..2 {
                let acc_cb = Arc::clone(&acc_t);
                let events_cb = Arc::clone(&events_t);
                let running_cb = Arc::clone(&running_t);
                let err_cb = Arc::clone(&err_t);
                let callback = move |record: &EventRecord, schema_locator: &SchemaLocator| {
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        let event_id = record.event_id();
                        if event_id != 10 && event_id != 11 {
                            return;
                        }
                        let Ok(schema) = schema_locator.event_schema(record) else {
                            return;
                        };
                        let parser = Parser::create(record, &schema);
                        let size = parse_transfer_size(&parser);
                        if size == 0 {
                            return;
                        }
                        let pid = record.process_id();

                        let refresh_due = {
                            let g = match acc_cb.lock() {
                                Ok(g) => g,
                                Err(e) => e.into_inner(),
                            };
                            g.last_name_refresh.elapsed() > Duration::from_secs(5)
                        };
                        if refresh_due {
                            let mut names = HashMap::new();
                            refresh_pid_names(&mut names);
                            let mut g = match acc_cb.lock() {
                                Ok(g) => g,
                                Err(e) => e.into_inner(),
                            };
                            if g.last_name_refresh.elapsed() > Duration::from_secs(5) {
                                g.names = names;
                                g.last_name_refresh = Instant::now();
                            }
                        }

                        let known_name = {
                            let g = match acc_cb.lock() {
                                Ok(g) => g,
                                Err(e) => e.into_inner(),
                            };
                            g.names.get(&pid).cloned()
                        };
                        let name = match known_name {
                            Some(name) => name,
                            None => {
                                let resolved = process_name_by_pid(pid)
                                    .unwrap_or_else(|| format!("pid:{pid}"));
                                if !resolved.starts_with("pid:") {
                                    let mut g = match acc_cb.lock() {
                                        Ok(g) => g,
                                        Err(e) => e.into_inner(),
                                    };
                                    g.names.insert(pid, resolved.clone());
                                }
                                resolved
                            }
                        };

                        let mut g = match acc_cb.lock() {
                            Ok(g) => g,
                            Err(e) => e.into_inner(),
                        };
                        g.events = g.events.saturating_add(1);
                        events_cb.fetch_add(1, Ordering::Relaxed);
                        let key = (pid, name);
                        if event_id == 11 {
                            g.write_bytes = g.write_bytes.saturating_add(size);
                            let total = g.by_w.entry(key).or_insert(0);
                            *total = total.saturating_add(size);
                        } else {
                            g.read_bytes = g.read_bytes.saturating_add(size);
                            let total = g.by_r.entry(key).or_insert(0);
                            *total = total.saturating_add(size);
                        }
                    }));
                    if let Err(payload) = result {
                        let message = if let Some(message) = payload.downcast_ref::<&str>() {
                            (*message).to_string()
                        } else if let Some(message) = payload.downcast_ref::<String>() {
                            message.clone()
                        } else {
                            "unknown panic".to_string()
                        };
                        if let Ok(mut slot) = err_cb.lock() {
                            *slot = Some(format!("ETW callback panic: {message}"));
                        }
                        running_cb.store(false, Ordering::SeqCst);
                    }
                };

                let provider = Provider::by_guid(KERNEL_DISK_PROVIDER)
                    .level(4)
                    .any(KERNEL_DISK_ANALYTIC_KEYWORD)
                    .add_callback(callback)
                    .build();
                let trace_properties = TraceProperties {
                    buffer_size: 16,
                    min_buffer: 2,
                    max_buffer: 16,
                    ..TraceProperties::default()
                };
                match UserTrace::new()
                    .named(ETW_SESSION_NAME.to_string())
                    .set_trace_properties(trace_properties)
                    .enable(provider)
                    .start()
                {
                    Ok((trace, trace_handle)) => {
                        let (process_tx, process_rx) = std::sync::mpsc::channel();
                        let process_join = match thread::Builder::new()
                            .name("acdf-etw-process".into())
                            .spawn(move || {
                                let result = UserTrace::process_from_handle(trace_handle)
                                    .map_err(|e| format!("{e:?}"));
                                let _ = process_tx.send(result);
                            }) {
                            Ok(join) => join,
                            Err(e) => {
                                let _ = trace.stop();
                                last_error = Some(format!("spawn ProcessTrace: {e}"));
                                continue;
                            }
                        };
                        let _ = tx.send(Ok(()));
                        let process_error = loop {
                            if !running_t.load(Ordering::Relaxed) {
                                break None;
                            }
                            match process_rx.recv_timeout(Duration::from_millis(200)) {
                                Ok(Ok(())) => {
                                    break Some("ETW ProcessTrace stopped unexpectedly".to_string())
                                }
                                Ok(Err(e)) => break Some(format!("ETW ProcessTrace failed: {e}")),
                                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                                    break Some("ETW ProcessTrace worker disconnected".to_string())
                                }
                                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                            }
                        };
                        let _ = trace.stop();
                        let _ = process_join.join();
                        if let Some(msg) = process_error {
                            if let Ok(mut slot) = err_t.lock() {
                                *slot = Some(msg);
                            }
                            running_t.store(false, Ordering::SeqCst);
                        }
                        return;
                    }
                    Err(e) => {
                        last_error = Some(format!("{e:?}"));
                        if attempt == 0 {
                            let _ = ferrisetw::trace::stop_trace_by_name(ETW_SESSION_NAME);
                            thread::sleep(Duration::from_millis(500));
                        }
                    }
                }
            }

            let msg = format!(
                "ETW Kernel-Disk provider failed after cleanup/retry: {} (requires elevated daemon)",
                last_error.unwrap_or_else(|| "unknown error".into())
            );
            if let Ok(mut slot) = err_t.lock() {
                *slot = Some(msg.clone());
            }
            let _ = tx.send(Err(msg));
        })
        .map_err(|e| format!("spawn etw: {e}"))?;

    match rx.recv_timeout(Duration::from_secs(8)) {
        Ok(Ok(())) => Ok(EtwDiskProbe {
            running,
            events_total,
            acc,
            err,
            join: Some(join),
        }),
        Ok(Err(e)) => {
            running.store(false, Ordering::SeqCst);
            let _ = join.join();
            Err(e)
        }
        Err(_) => {
            running.store(false, Ordering::SeqCst);
            let _ = join.join();
            Err("ETW start timed out (need Admin?)".into())
        }
    }
}

#[cfg(windows)]
fn parse_transfer_size(parser: &ferrisetw::parser::Parser<'_, '_>) -> u64 {
    if let Ok(v) = parser.try_parse::<u32>("TransferSize") {
        return u64::from(v);
    }
    if let Ok(v) = parser.try_parse::<u64>("TransferSize") {
        return v;
    }
    if let Ok(v) = parser.try_parse::<u32>("Size") {
        return u64::from(v);
    }
    0
}

#[cfg(windows)]
fn refresh_pid_names(map: &mut HashMap<u32, String>) {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
        TH32CS_SNAPPROCESS,
    };
    map.clear();
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return;
        };
        let mut pe = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        if Process32FirstW(snap, &mut pe).is_ok() {
            loop {
                let raw = pe.szExeFile;
                let len = raw.iter().position(|&c| c == 0).unwrap_or(raw.len());
                let name = String::from_utf16_lossy(&raw[..len]);
                let base = name
                    .trim_end_matches(".exe")
                    .trim_end_matches(".EXE")
                    .to_string();
                map.insert(pe.th32ProcessID, base);
                if Process32NextW(snap, &mut pe).is_err() {
                    break;
                }
            }
        }
        let _ = CloseHandle(snap);
    }
}

/// Resolve a process name for ETW events that arrived after the periodic
/// ToolHelp snapshot (or before the next refresh). The event can outlive the
/// process, so callers still retain the `pid:<id>` fallback when this fails.
#[cfg(windows)]
fn process_name_by_pid(pid: u32) -> Option<String> {
    use windows::core::PWSTR;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Threading::{
        OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
        PROCESS_QUERY_LIMITED_INFORMATION,
    };

    let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()? };
    let mut buffer = vec![0u16; 32_768];
    let mut length = buffer.len() as u32;
    let result = unsafe {
        QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut length,
        )
    };
    let _ = unsafe { CloseHandle(handle) };
    result.ok()?;

    let path = String::from_utf16_lossy(&buffer[..length as usize]);
    Path::new(&path)
        .file_stem()
        .map(|name| name.to_string_lossy().into_owned())
        .filter(|name| !name.is_empty())
}

#[cfg(all(test, windows))]
mod tests {
    use super::process_name_by_pid;

    #[test]
    fn resolves_current_process_name() {
        let expected = std::env::current_exe()
            .expect("current executable path should be available")
            .file_stem()
            .expect("test executable should have a file name")
            .to_string_lossy()
            .into_owned();

        assert_eq!(process_name_by_pid(std::process::id()), Some(expected));
    }
}
