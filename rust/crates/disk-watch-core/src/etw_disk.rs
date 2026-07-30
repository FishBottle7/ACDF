//! Experimental kernel DiskIO ETW consumer (opt-in via `etw_disk`).
//!
//! Byte counters from complete DiskIO events (opcode 10=Read, 11=Write).
//! Needs elevated rights on many systems. Default off — PDH remains primary.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const ETW_SESSION_NAME: &str = "ACDF-DiskIO";

#[derive(Debug, Clone, Default)]
pub struct EtwDiskDelta {
    pub write_bytes: u64,
    pub read_bytes: u64,
    pub events: u64,
    pub writers: Vec<(String, u64)>,
    pub readers: Vec<(String, u64)>,
}

struct Acc {
    write_bytes: u64,
    read_bytes: u64,
    events: u64,
    by_w: HashMap<String, u64>,
    by_r: HashMap<String, u64>,
    names: HashMap<u32, String>,
    last_name_refresh: Instant,
}

impl Default for Acc {
    fn default() -> Self {
        Self {
            write_bytes: 0,
            read_bytes: 0,
            events: 0,
            by_w: HashMap::new(),
            by_r: HashMap::new(),
            names: HashMap::new(),
            last_name_refresh: Instant::now() - Duration::from_secs(60),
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
        let mut writers: Vec<_> = g.by_w.drain().collect();
        let mut readers: Vec<_> = g.by_r.drain().collect();
        writers.sort_by(|a, b| b.1.cmp(&a.1));
        readers.sort_by(|a, b| b.1.cmp(&a.1));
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
    use ferrisetw::provider::kernel_providers;
    use ferrisetw::provider::Provider;
    use ferrisetw::schema_locator::SchemaLocator;
    use ferrisetw::trace::KernelTrace;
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
                let callback = move |record: &EventRecord, schema_locator: &SchemaLocator| {
                    // Classic DiskIo complete: 10=Read, 11=Write
                    let op = record.opcode();
                    if op != 10 && op != 11 {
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
                    let mut g = match acc_cb.lock() {
                        Ok(g) => g,
                        Err(e) => e.into_inner(),
                    };
                    if g.last_name_refresh.elapsed() > Duration::from_secs(5) {
                        refresh_pid_names(&mut g.names);
                        g.last_name_refresh = Instant::now();
                    }
                    let name = g
                        .names
                        .get(&pid)
                        .cloned()
                        .unwrap_or_else(|| format!("pid:{pid}"));
                    g.events = g.events.saturating_add(1);
                    events_cb.fetch_add(1, Ordering::Relaxed);
                    if op == 11 {
                        g.write_bytes = g.write_bytes.saturating_add(size);
                        *g.by_w.entry(name).or_insert(0) += size;
                    } else {
                        g.read_bytes = g.read_bytes.saturating_add(size);
                        *g.by_r.entry(name).or_insert(0) += size;
                    }
                };

                let provider = Provider::kernel(&kernel_providers::DISK_IO_PROVIDER)
                    .add_callback(callback)
                    .build();
                match KernelTrace::new()
                    .named(ETW_SESSION_NAME.to_string())
                    .enable(provider)
                    .start_and_process()
                {
                    Ok(trace) => {
                        let _ = tx.send(Ok(()));
                        while running_t.load(Ordering::Relaxed) {
                            thread::sleep(Duration::from_millis(200));
                        }
                        let _ = trace.stop();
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
                "ETW KernelTrace failed after cleanup/retry: {} (requires elevated daemon)",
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
