use chrono::{DateTime, Utc};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum SamplerError {
    #[error("platform not supported")]
    Unsupported,
    #[error("counter: {0}")]
    Counter(String),
}

#[derive(Debug, Clone)]
pub struct DiskSnapshot {
    pub ts: DateTime<Utc>,
    pub write_bps: f64,
    pub write_iops: f64,
    pub read_bps: f64,
}

#[derive(Debug, Clone)]
pub struct ProcessIo {
    pub name: String,
    pub pid: u32,
    pub write_bps: f64,
    pub read_bps: f64,
}

#[derive(Debug, Clone)]
pub struct SampleBatch {
    pub disk: DiskSnapshot,
    pub top_writers: Vec<ProcessIo>,
    pub top_readers: Vec<ProcessIo>,
    /// False means at least one optional `\Process(*)` array was unavailable.
    /// The physical counters in `disk` remain valid in that case.
    pub process_counters_complete: bool,
}

pub struct Sampler {
    #[cfg(windows)]
    inner: windows_impl::PdhSampler,
}

impl Sampler {
    pub fn new() -> Result<Self, SamplerError> {
        #[cfg(windows)]
        {
            Ok(Self {
                inner: windows_impl::PdhSampler::new()?,
            })
        }
        #[cfg(not(windows))]
        {
            Err(SamplerError::Unsupported)
        }
    }

    /// One sample tick: collect PDH once, return disk + process rankings.
    pub fn tick(&mut self, top_n: usize) -> Result<SampleBatch, SamplerError> {
        #[cfg(windows)]
        {
            self.inner.tick(top_n)
        }
        #[cfg(not(windows))]
        {
            let _ = top_n;
            Err(SamplerError::Unsupported)
        }
    }

    pub fn snapshot(&mut self) -> Result<DiskSnapshot, SamplerError> {
        Ok(self.tick(5)?.disk)
    }

    pub fn top_writers(&mut self, n: usize) -> Result<Vec<ProcessIo>, SamplerError> {
        Ok(self.tick(n)?.top_writers)
    }

    pub fn top_readers(&mut self, n: usize) -> Result<Vec<ProcessIo>, SamplerError> {
        Ok(self.tick(n)?.top_readers)
    }
}

#[cfg(windows)]
mod windows_impl {
    use super::*;
    use std::collections::HashMap;
    use std::ptr;
    use std::time::{Duration, Instant};
    use windows::core::{HSTRING, PCWSTR};
    use windows::Win32::System::Performance::{
        PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhGetFormattedCounterArrayW,
        PdhGetFormattedCounterValue, PdhOpenQueryW, PdhRemoveCounter, PDH_FMT_COUNTERVALUE,
        PDH_FMT_COUNTERVALUE_ITEM_W, PDH_FMT_DOUBLE, PDH_HCOUNTER, PDH_HQUERY, PDH_MORE_DATA,
    };

    pub struct PdhSampler {
        query: PDH_HQUERY,
        disk_write: PDH_HCOUNTER,
        disk_w_iops: PDH_HCOUNTER,
        disk_read: PDH_HCOUNTER,
        proc_write: PDH_HCOUNTER,
        proc_read: PDH_HCOUNTER,
        primed: bool,
        last_collect: Instant,
        process_counter_error: Option<String>,
    }

    impl PdhSampler {
        pub fn new() -> Result<Self, SamplerError> {
            let mut query = PDH_HQUERY::default();
            unsafe {
                let st = PdhOpenQueryW(PCWSTR::null(), 0, &mut query);
                if st != 0 {
                    return Err(SamplerError::Counter(format!("PdhOpenQuery {st}")));
                }
            }
            let mut counters = Vec::with_capacity(5);
            for path in [
                r"\PhysicalDisk(_Total)\Disk Write Bytes/sec",
                r"\PhysicalDisk(_Total)\Disk Writes/sec",
                r"\PhysicalDisk(_Total)\Disk Read Bytes/sec",
                r"\Process(*)\IO Write Bytes/sec",
                r"\Process(*)\IO Read Bytes/sec",
            ] {
                match add_counter(query, path) {
                    Ok(counter) => counters.push(counter),
                    Err(error) => {
                        unsafe {
                            for counter in counters {
                                let _ = PdhRemoveCounter(counter);
                            }
                            let _ = PdhCloseQuery(query);
                        }
                        return Err(error);
                    }
                }
            }
            let [disk_write, disk_w_iops, disk_read, proc_write, proc_read] = counters
                .try_into()
                .expect("the five PDH counters are registered above");

            let now = Instant::now();
            let mut s = Self {
                query,
                disk_write,
                disk_w_iops,
                disk_read,
                proc_write,
                proc_read,
                primed: false,
                last_collect: now.checked_sub(Duration::from_secs(10)).unwrap_or(now),
                process_counter_error: None,
            };
            // Prime rate counters
            s.collect_raw()?;
            std::thread::sleep(Duration::from_millis(300));
            s.collect_raw()?;
            s.primed = true;
            s.last_collect = Instant::now();
            Ok(s)
        }

        fn collect_raw(&mut self) -> Result<(), SamplerError> {
            unsafe {
                let st = PdhCollectQueryData(self.query);
                if st != 0 {
                    return Err(SamplerError::Counter(format!("PdhCollectQueryData {st}")));
                }
            }
            Ok(())
        }

        /// Collect at most once per ~800ms so rate counters stay valid without multi-sleep.
        pub fn tick(&mut self, top_n: usize) -> Result<SampleBatch, SamplerError> {
            // Caller (daemon) owns the sleep interval; only enforce a small minimum
            // so PDH rate counters stay valid after prime.
            let elapsed = self.last_collect.elapsed();
            if elapsed < Duration::from_millis(200) {
                std::thread::sleep(Duration::from_millis(200) - elapsed);
            }
            self.collect_raw()?;
            self.last_collect = Instant::now();

            let write_bps = formatted_value_soft(self.disk_write);
            let write_iops = formatted_value_soft(self.disk_w_iops);
            let read_bps = formatted_value_soft(self.disk_read);

            let (writes, write_error) =
                soften_process_array(formatted_array_retry(self.proc_write));
            let (reads, read_error) = soften_process_array(formatted_array_retry(self.proc_read));
            let process_error = [
                write_error.map(|e| format!("write: {e}")),
                read_error.map(|e| format!("read: {e}")),
            ]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join("; ");
            if process_error.is_empty() {
                if self.process_counter_error.take().is_some() {
                    tracing::info!("PDH process counters recovered");
                }
            } else if self.process_counter_error.as_deref() != Some(process_error.as_str()) {
                tracing::warn!("PDH process counters unavailable for this tick: {process_error}");
                self.process_counter_error = Some(process_error);
            }
            let process_counters_complete = self.process_counter_error.is_none();

            let mut w_map: HashMap<String, f64> = HashMap::new();
            let mut r_map: HashMap<String, f64> = HashMap::new();
            for (name, val) in writes {
                if skip_proc(&name) || val <= 0.0 {
                    continue;
                }
                let base = base_name(&name);
                *w_map.entry(base).or_insert(0.0) += val;
            }
            for (name, val) in reads {
                if skip_proc(&name) || val <= 0.0 {
                    continue;
                }
                let base = base_name(&name);
                *r_map.entry(base).or_insert(0.0) += val;
            }

            // Merge names for dual IO
            let mut all: HashMap<String, (f64, f64)> = HashMap::new();
            for (n, w) in &w_map {
                all.entry(n.clone()).or_default().0 += *w;
            }
            for (n, r) in &r_map {
                all.entry(n.clone()).or_default().1 += *r;
            }

            let pids_by_name = process_pids_by_name();

            let mut writers: Vec<ProcessIo> = all
                .iter()
                .filter(|(_, (w, _))| *w > 0.0)
                .map(|(name, (w, r))| ProcessIo {
                    pid: best_pid_for(&pids_by_name, name, true),
                    name: name.clone(),
                    write_bps: *w,
                    read_bps: *r,
                })
                .collect();
            writers.sort_by(|a, b| {
                b.write_bps
                    .partial_cmp(&a.write_bps)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            writers.truncate(top_n);

            let mut readers: Vec<ProcessIo> = all
                .iter()
                .filter(|(_, (_, r))| *r > 0.0)
                .map(|(name, (w, r))| ProcessIo {
                    pid: best_pid_for(&pids_by_name, name, false),
                    name: name.clone(),
                    write_bps: *w,
                    read_bps: *r,
                })
                .collect();
            readers.sort_by(|a, b| {
                b.read_bps
                    .partial_cmp(&a.read_bps)
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
            readers.truncate(top_n);

            Ok(SampleBatch {
                disk: DiskSnapshot {
                    ts: Utc::now(),
                    write_bps,
                    write_iops,
                    read_bps,
                },
                top_writers: writers,
                top_readers: readers,
                process_counters_complete,
            })
        }
    }

    impl Drop for PdhSampler {
        fn drop(&mut self) {
            unsafe {
                let _ = PdhRemoveCounter(self.disk_write);
                let _ = PdhRemoveCounter(self.disk_w_iops);
                let _ = PdhRemoveCounter(self.disk_read);
                let _ = PdhRemoveCounter(self.proc_write);
                let _ = PdhRemoveCounter(self.proc_read);
                let _ = PdhCloseQuery(self.query);
            }
        }
    }

    fn add_counter(query: PDH_HQUERY, path: &str) -> Result<PDH_HCOUNTER, SamplerError> {
        let mut counter = PDH_HCOUNTER::default();
        let path_h = HSTRING::from(path);
        unsafe {
            let st = PdhAddEnglishCounterW(query, &path_h, 0, &mut counter);
            if st != 0 {
                return Err(SamplerError::Counter(format!("add {path}: {st}")));
            }
        }
        Ok(counter)
    }

    fn formatted_value_soft(counter: PDH_HCOUNTER) -> f64 {
        unsafe {
            let mut val = PDH_FMT_COUNTERVALUE::default();
            let st = PdhGetFormattedCounterValue(counter, PDH_FMT_DOUBLE, None, &mut val);
            if st != 0 || val.CStatus != 0 {
                return 0.0;
            }
            let v = val.Anonymous.doubleValue;
            if v.is_finite() && v >= 0.0 {
                v
            } else {
                0.0
            }
        }
    }

    fn formatted_array(counter: PDH_HCOUNTER) -> Result<Vec<(String, f64)>, SamplerError> {
        unsafe {
            let mut buf_size: u32 = 0;
            let mut item_count: u32 = 0;
            let st = PdhGetFormattedCounterArrayW(
                counter,
                PDH_FMT_DOUBLE,
                &mut buf_size,
                &mut item_count,
                None,
            );
            if st != PDH_MORE_DATA && st != 0 {
                return Err(SamplerError::Counter(format!("array size {st}")));
            }
            if buf_size == 0 {
                return Ok(vec![]);
            }
            // Align buffer for PDH_FMT_COUNTERVALUE_ITEM_W
            let align = std::mem::align_of::<PDH_FMT_COUNTERVALUE_ITEM_W>();
            let layout = std::alloc::Layout::from_size_align(buf_size as usize, align)
                .map_err(|e| SamplerError::Counter(format!("layout {e}")))?;
            let ptr = std::alloc::alloc_zeroed(layout) as *mut PDH_FMT_COUNTERVALUE_ITEM_W;
            if ptr.is_null() {
                return Err(SamplerError::Counter("oom".into()));
            }
            let st2 = PdhGetFormattedCounterArrayW(
                counter,
                PDH_FMT_DOUBLE,
                &mut buf_size,
                &mut item_count,
                Some(ptr),
            );
            let mut out = Vec::new();
            if st2 == 0 {
                for i in 0..item_count as usize {
                    let item = &*ptr.add(i);
                    if item.FmtValue.CStatus != 0 {
                        continue;
                    }
                    let name = item.szName.to_string().unwrap_or_default();
                    let val = item.FmtValue.Anonymous.doubleValue;
                    out.push((name, val));
                }
            }
            std::alloc::dealloc(ptr as *mut u8, layout);
            if st2 != 0 {
                return Err(SamplerError::Counter(format!("array data {st2}")));
            }
            let _ = ptr::null::<u8>(); // keep ptr used pattern simple
            Ok(out)
        }
    }

    fn formatted_array_retry(counter: PDH_HCOUNTER) -> Result<Vec<(String, f64)>, SamplerError> {
        formatted_array(counter).or_else(|first| {
            formatted_array(counter).map_err(|second| {
                SamplerError::Counter(format!("{second}; immediate retry after {first}"))
            })
        })
    }

    fn soften_process_array<T>(result: Result<Vec<T>, SamplerError>) -> (Vec<T>, Option<String>) {
        match result {
            Ok(values) => (values, None),
            Err(error) => (Vec::new(), Some(error.to_string())),
        }
    }

    fn skip_proc(name: &str) -> bool {
        name.eq_ignore_ascii_case("_Total") || name.eq_ignore_ascii_case("Idle")
    }

    fn base_name(name: &str) -> String {
        name.split('#').next().unwrap_or(name).to_string()
    }

    /// All PIDs per process base name (lowercase, no .exe).
    fn process_pids_by_name() -> HashMap<String, Vec<u32>> {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W,
            TH32CS_SNAPPROCESS,
        };
        let mut map: HashMap<String, Vec<u32>> = HashMap::new();
        unsafe {
            let snap = match CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) {
                Ok(h) => h,
                Err(_) => return map,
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
                        .to_lowercase();
                    map.entry(base).or_default().push(pe.th32ProcessID);
                    if Process32NextW(snap, &mut pe).is_err() {
                        break;
                    }
                }
            }
            let _ = CloseHandle(snap);
        }
        map
    }

    /// Pick PID with highest cumulative IO (write or read) among instances of `name`.
    fn best_pid_for(map: &HashMap<String, Vec<u32>>, name: &str, prefer_write: bool) -> u32 {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::{
            GetProcessIoCounters, OpenProcess, IO_COUNTERS, PROCESS_QUERY_LIMITED_INFORMATION,
        };

        let key = name.to_lowercase();
        let Some(pids) = map.get(&key) else {
            return 0;
        };
        if pids.len() == 1 {
            return pids[0];
        }
        let mut best_pid = 0u32;
        let mut best_io = 0u64;
        for &pid in pids {
            unsafe {
                let Ok(h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
                    continue;
                };
                let mut io = IO_COUNTERS::default();
                let ok = GetProcessIoCounters(h, &mut io).is_ok();
                let _ = CloseHandle(h);
                if !ok {
                    continue;
                }
                let v = if prefer_write {
                    io.WriteTransferCount
                } else {
                    io.ReadTransferCount
                };
                if v >= best_io {
                    best_io = v;
                    best_pid = pid;
                }
            }
        }
        if best_pid == 0 {
            *pids.iter().max().unwrap_or(&0)
        } else {
            best_pid
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn one_failed_process_array_does_not_discard_the_other() {
            let (writes, write_error) = soften_process_array::<(String, f64)>(Err(
                SamplerError::Counter("array data 3221228474".into()),
            ));
            let (reads, read_error) =
                soften_process_array::<(String, f64)>(Ok(vec![("scanner".into(), 42.0)]));

            assert!(writes.is_empty());
            assert!(write_error.is_some());
            assert_eq!(reads, vec![("scanner".into(), 42.0)]);
            assert!(read_error.is_none());
        }
    }
}
