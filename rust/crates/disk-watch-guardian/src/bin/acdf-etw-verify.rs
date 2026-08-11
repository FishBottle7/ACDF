//! One-shot, read-only Kernel-File ETW verification for Codex log databases.
//!
//! Design decision: keep elevation and kernel tracing out of the daemon. This
//! tool correlates FileKey/FileObject values to logs_N.sqlite, -wal, and -shm,
//! then reports file-system write requests without changing any I/O result.

#[cfg(not(windows))]
fn main() {
    eprintln!("acdf-etw-verify is available only on Windows");
    std::process::exit(2);
}

#[cfg(windows)]
fn main() {
    if let Err(error) = windows_impl::run() {
        eprintln!("acdf-etw-verify: {error:#}");
        std::process::exit(1);
    }
}

#[cfg(windows)]
mod windows_impl {
    use anyhow::{anyhow, bail, Context, Result};
    use ferrisetw::parser::{Parser, Pointer};
    use ferrisetw::provider::Provider;
    use ferrisetw::schema_locator::SchemaLocator;
    use ferrisetw::trace::{TraceProperties, TraceTrait, UserTrace};
    use ferrisetw::EventRecord;
    use std::collections::{BTreeMap, HashMap, HashSet};
    use std::ffi::c_void;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::Duration;
    use sysinfo::{ProcessesToUpdate, System};
    use windows::Win32::Foundation::{CloseHandle, DuplicateHandle, DUPLICATE_SAME_ACCESS, HANDLE};
    use windows::Win32::Storage::FileSystem::{
        GetFileType, GetFinalPathNameByHandleW, FILE_NAME_NORMALIZED, FILE_TYPE_DISK,
    };
    use windows::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, PROCESS_DUP_HANDLE, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    const SESSION_NAME: &str = "ACDF-FileVerify";
    const KERNEL_FILE_PROVIDER: &str = "EDD08927-9CC4-4E65-B970-C2560FB5C289";
    const KEYWORD_FILENAME: u64 = 0x10;
    const KEYWORD_FILE_IO: u64 = 0x20;
    const KEYWORD_OPERATION_END: u64 = 0x40;
    const KEYWORD_CREATE: u64 = 0x80;
    const KEYWORD_WRITE: u64 = 0x200;
    const KEYWORD_ANALYTIC: u64 = 0x8000_0000_0000_0000;
    const ENABLE_KEYWORDS: u64 = KEYWORD_FILENAME
        | KEYWORD_FILE_IO
        | KEYWORD_OPERATION_END
        | KEYWORD_CREATE
        | KEYWORD_WRITE
        | KEYWORD_ANALYTIC;

    const EVENT_NAME_CREATE: u16 = 10;
    const EVENT_NAME_DELETE: u16 = 11;
    const EVENT_CREATE: u16 = 12;
    const EVENT_CLOSE: u16 = 14;
    const EVENT_WRITE: u16 = 16;
    const EVENT_FLUSH: u16 = 21;
    const EVENT_OPERATION_END: u16 = 24;

    const SYSTEM_EXTENDED_HANDLE_INFORMATION: u32 = 64;
    const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xC000_0004u32 as i32;
    const MAX_HANDLE_TABLE_BYTES: usize = 256 * 1024 * 1024;

    #[derive(Debug)]
    struct Args {
        seconds: u64,
        codex_home: PathBuf,
        pid: Option<u32>,
    }

    #[derive(Debug, Clone)]
    struct TargetMatcher {
        home: String,
        home_tail: String,
    }

    impl TargetMatcher {
        fn new(path: &Path) -> Result<Self> {
            let absolute = path
                .canonicalize()
                .or_else(|_| {
                    if path.is_absolute() {
                        Ok(path.to_path_buf())
                    } else {
                        std::env::current_dir().map(|cwd| cwd.join(path))
                    }
                })
                .with_context(|| format!("resolve Codex home {}", path.display()))?;
            let home = normalize_path(&absolute.to_string_lossy());
            let home_tail = drive_independent_tail(&home).to_string();
            Ok(Self { home, home_tail })
        }

        fn target_name(&self, path: &str) -> Option<String> {
            let normalized = normalize_path(path);
            let (parent, name) = normalized.rsplit_once('\\')?;
            if !is_codex_log_name(name) {
                return None;
            }
            let correct_parent = parent == self.home
                || (!self.home_tail.is_empty() && parent.ends_with(&self.home_tail));
            correct_parent.then(|| name.to_string())
        }
    }

    #[derive(Debug, Clone, Copy)]
    enum PendingKind {
        Write,
        Flush,
    }

    #[derive(Debug, Clone)]
    struct PendingOperation {
        file: String,
        kind: PendingKind,
    }

    #[derive(Debug, Clone, Default)]
    struct FileStats {
        write_events: u64,
        write_bytes: u64,
        write_completed_ok: u64,
        write_completed_failed: u64,
        flush_events: u64,
        flush_completed_ok: u64,
        flush_completed_failed: u64,
    }

    #[derive(Debug, Default)]
    struct Accumulator {
        target_file_keys: HashMap<u64, String>,
        target_file_objects: HashMap<u64, String>,
        pending: HashMap<u64, PendingOperation>,
        files: BTreeMap<String, FileStats>,
        all_events: u64,
        all_write_events: u64,
        all_write_bytes: u64,
        selected_pid_write_events: u64,
        selected_pid_write_bytes: u64,
        target_name_events: u64,
        target_create_events: u64,
        seeded_target_objects: u64,
        target_write_events: u64,
        target_write_bytes: u64,
        target_flush_events: u64,
        operation_end_matches: u64,
        completion_status_parse_failures: u64,
        pending_replacements: u64,
        non_target_or_unmapped_selected_pid_writes: u64,
        schema_errors: u64,
    }

    #[derive(Debug, Default)]
    struct SeedReport {
        table_entries: u64,
        selected_handles: u64,
        duplicated_handles: u64,
        target_handles: u64,
        process_open_failures: u64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct SystemHandleEntry {
        object: *mut c_void,
        unique_process_id: usize,
        handle_value: usize,
        granted_access: u32,
        creator_back_trace_index: u16,
        object_type_index: u16,
        handle_attributes: u32,
        reserved: u32,
    }

    #[link(name = "ntdll")]
    extern "system" {
        fn NtQuerySystemInformation(
            information_class: u32,
            information: *mut c_void,
            information_length: u32,
            return_length: *mut u32,
        ) -> i32;
    }

    struct OwnedHandle(HANDLE);

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }

    pub(super) fn run() -> Result<()> {
        let args = parse_args()?;
        let matcher = TargetMatcher::new(&args.codex_home)?;
        let selected_pids = selected_codex_pids(args.pid)?;
        let selected_pids = Arc::new(selected_pids);
        let acc = Arc::new(Mutex::new(Accumulator::default()));

        let callback_acc = Arc::clone(&acc);
        let callback_matcher = matcher.clone();
        let callback_pids = Arc::clone(&selected_pids);
        let callback = move |record: &EventRecord, locator: &SchemaLocator| {
            process_event(
                record,
                locator,
                &callback_matcher,
                &callback_pids,
                &callback_acc,
            );
        };

        let provider = Provider::by_guid(KERNEL_FILE_PROVIDER)
            .level(4)
            .any(ENABLE_KEYWORDS)
            .add_callback(callback)
            .build();
        let properties = TraceProperties {
            buffer_size: 64,
            min_buffer: 8,
            max_buffer: 64,
            ..TraceProperties::default()
        };

        let _ = ferrisetw::trace::stop_trace_by_name(SESSION_NAME);
        thread::sleep(Duration::from_millis(150));
        let (trace, trace_handle) = UserTrace::new()
            .named(SESSION_NAME.to_string())
            .set_trace_properties(properties)
            .enable(provider)
            .start()
            .map_err(|error| {
                anyhow!(
                    "start Microsoft-Windows-Kernel-File ETW session: {error:?}; run this executable as Administrator"
                )
            })?;

        let process_join = thread::Builder::new()
            .name("acdf-etw-file-consumer".into())
            .spawn(move || {
                UserTrace::process_from_handle(trace_handle)
                    .map_err(|error| format!("ProcessTrace failed: {error:?}"))
            })
            .context("spawn ETW consumer")?;

        let seed = seed_target_file_objects(&selected_pids, &matcher, &acc)
            .context("enumerate already-open Codex log handles")?;
        println!(
            "[acdf-etw] observing {} for {}s; Codex PIDs={:?}",
            args.codex_home.display(),
            args.seconds,
            selected_pids
        );
        println!(
            "[acdf-etw] handle seed: entries={} selected={} duplicated={} target={} open_failures={}",
            seed.table_entries,
            seed.selected_handles,
            seed.duplicated_handles,
            seed.target_handles,
            seed.process_open_failures
        );

        thread::sleep(Duration::from_secs(args.seconds));
        trace
            .stop()
            .map_err(|error| anyhow!("stop ETW session: {error:?}"))?;
        match process_join.join() {
            Ok(Ok(())) => {}
            Ok(Err(error)) => bail!(error),
            Err(_) => bail!("ETW consumer thread panicked"),
        }

        let guard = acc.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        print_report(&guard, &seed, args.seconds);
        Ok(())
    }

    fn parse_args() -> Result<Args> {
        let mut parsed = Args {
            seconds: 30,
            codex_home: disk_watch_core::Config::load()
                .map(|config| config.codex_home)
                .unwrap_or_else(|_| disk_watch_core::Config::default().codex_home),
            pid: None,
        };
        let mut args = std::env::args().skip(1);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--seconds" => {
                    let raw = args.next().context("--seconds requires a value")?;
                    parsed.seconds = raw.parse().context("invalid --seconds value")?;
                    if !(1..=3600).contains(&parsed.seconds) {
                        bail!("--seconds must be between 1 and 3600");
                    }
                }
                "--codex-home" => {
                    parsed.codex_home = args.next().context("--codex-home requires a path")?.into();
                }
                "--pid" => {
                    parsed.pid = Some(
                        args.next()
                            .context("--pid requires a value")?
                            .parse()
                            .context("invalid --pid value")?,
                    );
                }
                "--help" | "-h" => {
                    println!(
                        "Usage: acdf-etw-verify.exe [--seconds 30] [--codex-home PATH] [--pid CODEX_PID]"
                    );
                    std::process::exit(0);
                }
                other => bail!("unknown argument: {other}"),
            }
        }
        Ok(parsed)
    }

    fn selected_codex_pids(requested: Option<u32>) -> Result<HashSet<u32>> {
        let mut system = System::new();
        system.refresh_processes(ProcessesToUpdate::All, true);
        let codex: HashSet<u32> = system
            .processes()
            .iter()
            .filter_map(|(pid, process)| {
                let name = process.name().to_string_lossy();
                (name.eq_ignore_ascii_case("codex") || name.eq_ignore_ascii_case("codex.exe"))
                    .then(|| pid.as_u32())
            })
            .collect();
        if let Some(pid) = requested {
            if !codex.contains(&pid) {
                bail!("PID {pid} is not a running codex.exe process");
            }
            return Ok(HashSet::from([pid]));
        }
        if codex.is_empty() {
            bail!("no running codex.exe process found");
        }
        Ok(codex)
    }

    fn process_event(
        record: &EventRecord,
        locator: &SchemaLocator,
        matcher: &TargetMatcher,
        selected_pids: &HashSet<u32>,
        acc: &Mutex<Accumulator>,
    ) {
        let event_id = record.event_id();
        if !matches!(
            event_id,
            EVENT_NAME_CREATE
                | EVENT_NAME_DELETE
                | EVENT_CREATE
                | EVENT_CLOSE
                | EVENT_WRITE
                | EVENT_FLUSH
                | EVENT_OPERATION_END
        ) {
            return;
        }
        let Ok(schema) = locator.event_schema(record) else {
            let mut state = acc.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            state.schema_errors = state.schema_errors.saturating_add(1);
            return;
        };
        let parser = Parser::create(record, &schema);
        let mut state = acc.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        state.all_events = state.all_events.saturating_add(1);

        match event_id {
            EVENT_NAME_CREATE => {
                if let (Some(file_key), Some(file)) = (
                    parse_pointer(&parser, &["FileKey"]),
                    parse_target_path(&parser, matcher),
                ) {
                    state.target_file_keys.insert(file_key, file);
                    state.target_name_events = state.target_name_events.saturating_add(1);
                }
            }
            EVENT_NAME_DELETE => {
                if let Some(file_key) = parse_pointer(&parser, &["FileKey"]) {
                    state.target_file_keys.remove(&file_key);
                }
            }
            EVENT_CREATE => {
                if let Some(file) = parse_target_path(&parser, matcher) {
                    if let Some(file_object) = parse_pointer(&parser, &["FileObject"]) {
                        state.target_file_objects.insert(file_object, file);
                    }
                    state.target_create_events = state.target_create_events.saturating_add(1);
                }
            }
            EVENT_CLOSE => {
                if let Some(file_object) = parse_pointer(&parser, &["FileObject"]) {
                    state.target_file_objects.remove(&file_object);
                }
            }
            EVENT_WRITE => record_write(record, &parser, matcher, selected_pids, &mut state),
            EVENT_FLUSH => record_flush(&parser, matcher, &mut state),
            EVENT_OPERATION_END => record_completion(&parser, &mut state),
            _ => {}
        }
    }

    fn record_write(
        record: &EventRecord,
        parser: &Parser<'_, '_>,
        matcher: &TargetMatcher,
        selected_pids: &HashSet<u32>,
        state: &mut Accumulator,
    ) {
        let bytes = parse_u64(parser, &["IOSize", "TransferSize", "Size"]).unwrap_or(0);
        state.all_write_events = state.all_write_events.saturating_add(1);
        state.all_write_bytes = state.all_write_bytes.saturating_add(bytes);
        if selected_pids.contains(&record.process_id()) {
            state.selected_pid_write_events = state.selected_pid_write_events.saturating_add(1);
            state.selected_pid_write_bytes = state.selected_pid_write_bytes.saturating_add(bytes);
        }

        let Some(file) = resolve_target(parser, matcher, state) else {
            if selected_pids.contains(&record.process_id()) {
                state.non_target_or_unmapped_selected_pid_writes = state
                    .non_target_or_unmapped_selected_pid_writes
                    .saturating_add(1);
            }
            return;
        };
        state.target_write_events = state.target_write_events.saturating_add(1);
        state.target_write_bytes = state.target_write_bytes.saturating_add(bytes);
        let file_stats = state.files.entry(file.clone()).or_default();
        file_stats.write_events = file_stats.write_events.saturating_add(1);
        file_stats.write_bytes = file_stats.write_bytes.saturating_add(bytes);
        remember_pending(parser, file, PendingKind::Write, state);
    }

    fn record_flush(parser: &Parser<'_, '_>, matcher: &TargetMatcher, state: &mut Accumulator) {
        let Some(file) = resolve_target(parser, matcher, state) else {
            return;
        };
        state.target_flush_events = state.target_flush_events.saturating_add(1);
        let file_stats = state.files.entry(file.clone()).or_default();
        file_stats.flush_events = file_stats.flush_events.saturating_add(1);
        remember_pending(parser, file, PendingKind::Flush, state);
    }

    fn remember_pending(
        parser: &Parser<'_, '_>,
        file: String,
        kind: PendingKind,
        state: &mut Accumulator,
    ) {
        let Some(irp) = parse_pointer(parser, &["Irp", "IrpPtr"]) else {
            return;
        };
        if state
            .pending
            .insert(irp, PendingOperation { file, kind })
            .is_some()
        {
            state.pending_replacements = state.pending_replacements.saturating_add(1);
        }
    }

    fn record_completion(parser: &Parser<'_, '_>, state: &mut Accumulator) {
        let Some(irp) = parse_pointer(parser, &["Irp", "IrpPtr"]) else {
            return;
        };
        let Some(pending) = state.pending.remove(&irp) else {
            return;
        };
        state.operation_end_matches = state.operation_end_matches.saturating_add(1);
        let Some(status) = parse_status(parser) else {
            state.completion_status_parse_failures =
                state.completion_status_parse_failures.saturating_add(1);
            return;
        };
        let success = status >= 0;
        let file = state.files.entry(pending.file).or_default();
        match (pending.kind, success) {
            (PendingKind::Write, true) => {
                file.write_completed_ok = file.write_completed_ok.saturating_add(1)
            }
            (PendingKind::Write, false) => {
                file.write_completed_failed = file.write_completed_failed.saturating_add(1)
            }
            (PendingKind::Flush, true) => {
                file.flush_completed_ok = file.flush_completed_ok.saturating_add(1)
            }
            (PendingKind::Flush, false) => {
                file.flush_completed_failed = file.flush_completed_failed.saturating_add(1)
            }
        }
    }

    fn resolve_target(
        parser: &Parser<'_, '_>,
        matcher: &TargetMatcher,
        state: &mut Accumulator,
    ) -> Option<String> {
        if let Some(file) = parse_target_path(parser, matcher) {
            if let Some(file_object) = parse_pointer(parser, &["FileObject"]) {
                state.target_file_objects.insert(file_object, file.clone());
            }
            if let Some(file_key) = parse_pointer(parser, &["FileKey"]) {
                state.target_file_keys.insert(file_key, file.clone());
            }
            return Some(file);
        }
        if let Some(file_object) = parse_pointer(parser, &["FileObject"]) {
            if let Some(file) = state.target_file_objects.get(&file_object) {
                return Some(file.clone());
            }
        }
        parse_pointer(parser, &["FileKey"])
            .and_then(|key| state.target_file_keys.get(&key).cloned())
    }

    fn parse_target_path(parser: &Parser<'_, '_>, matcher: &TargetMatcher) -> Option<String> {
        ["FileName", "OpenPath", "FilePath", "Path"]
            .iter()
            .find_map(|name| parser.try_parse::<String>(name).ok())
            .and_then(|path| matcher.target_name(&path))
    }

    fn parse_pointer(parser: &Parser<'_, '_>, names: &[&str]) -> Option<u64> {
        names.iter().find_map(|name| {
            parser
                .try_parse::<Pointer>(name)
                .ok()
                .map(|value| *value as u64)
                .filter(|value| *value != 0)
        })
    }

    fn parse_u64(parser: &Parser<'_, '_>, names: &[&str]) -> Option<u64> {
        names.iter().find_map(|name| {
            parser
                .try_parse::<u32>(name)
                .ok()
                .map(u64::from)
                .or_else(|| parser.try_parse::<u64>(name).ok())
        })
    }

    fn parse_status(parser: &Parser<'_, '_>) -> Option<i32> {
        ["NtStatus", "Status"].iter().find_map(|name| {
            parser
                .try_parse::<i32>(name)
                .ok()
                .or_else(|| parser.try_parse::<u32>(name).ok().map(|value| value as i32))
        })
    }

    fn seed_target_file_objects(
        selected_pids: &HashSet<u32>,
        matcher: &TargetMatcher,
        acc: &Mutex<Accumulator>,
    ) -> Result<SeedReport> {
        let entries = query_system_handles()?;
        let mut report = SeedReport {
            table_entries: entries.len() as u64,
            ..Default::default()
        };
        let mut processes = HashMap::<u32, Option<OwnedHandle>>::new();
        let current_process = unsafe { GetCurrentProcess() };

        for entry in entries {
            let pid = entry.unique_process_id as u32;
            if !selected_pids.contains(&pid) {
                continue;
            }
            report.selected_handles = report.selected_handles.saturating_add(1);
            let process = processes.entry(pid).or_insert_with(|| {
                unsafe {
                    OpenProcess(
                        PROCESS_DUP_HANDLE | PROCESS_QUERY_LIMITED_INFORMATION,
                        false,
                        pid,
                    )
                }
                .ok()
                .map(OwnedHandle)
            });
            let Some(process) = process.as_ref() else {
                continue;
            };

            let source_handle = HANDLE(entry.handle_value as *mut c_void);
            let mut duplicate = HANDLE::default();
            if unsafe {
                DuplicateHandle(
                    process.0,
                    source_handle,
                    current_process,
                    &mut duplicate,
                    0,
                    false,
                    DUPLICATE_SAME_ACCESS,
                )
            }
            .is_err()
            {
                continue;
            }
            report.duplicated_handles = report.duplicated_handles.saturating_add(1);
            let duplicate = OwnedHandle(duplicate);
            let Some(path) = final_disk_path(duplicate.0) else {
                continue;
            };
            let Some(file) = matcher.target_name(&path) else {
                continue;
            };
            report.target_handles = report.target_handles.saturating_add(1);
            let object = entry.object as usize as u64;
            if object != 0 {
                let mut state = acc.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                if state.target_file_objects.insert(object, file).is_none() {
                    state.seeded_target_objects = state.seeded_target_objects.saturating_add(1);
                }
            }
        }
        report.process_open_failures =
            processes.values().filter(|handle| handle.is_none()).count() as u64;
        Ok(report)
    }

    fn query_system_handles() -> Result<Vec<SystemHandleEntry>> {
        let mut size = 4 * 1024 * 1024usize;
        loop {
            let mut buffer = vec![0u8; size];
            let mut needed = 0u32;
            let status = unsafe {
                NtQuerySystemInformation(
                    SYSTEM_EXTENDED_HANDLE_INFORMATION,
                    buffer.as_mut_ptr().cast(),
                    buffer.len() as u32,
                    &mut needed,
                )
            };
            if status == STATUS_INFO_LENGTH_MISMATCH {
                size = size.saturating_mul(2).max(needed as usize + 64 * 1024);
                if size > MAX_HANDLE_TABLE_BYTES {
                    bail!("system handle table exceeds {MAX_HANDLE_TABLE_BYTES} bytes");
                }
                continue;
            }
            if status < 0 {
                bail!(
                    "NtQuerySystemInformation failed with NTSTATUS 0x{:08x}",
                    status as u32
                );
            }

            let header_size = std::mem::size_of::<usize>() * 2;
            if buffer.len() < header_size {
                bail!("system handle table header is truncated");
            }
            let reported = unsafe { std::ptr::read_unaligned(buffer.as_ptr().cast::<usize>()) };
            let entry_size = std::mem::size_of::<SystemHandleEntry>();
            let available = (buffer.len() - header_size) / entry_size;
            let count = reported.min(available);
            let mut entries = Vec::with_capacity(count);
            for index in 0..count {
                let offset = header_size + index * entry_size;
                let entry = unsafe {
                    std::ptr::read_unaligned(
                        buffer.as_ptr().add(offset).cast::<SystemHandleEntry>(),
                    )
                };
                entries.push(entry);
            }
            return Ok(entries);
        }
    }

    fn final_disk_path(handle: HANDLE) -> Option<String> {
        if unsafe { GetFileType(handle) } != FILE_TYPE_DISK {
            return None;
        }
        let mut buffer = vec![0u16; 32_768];
        let length = unsafe { GetFinalPathNameByHandleW(handle, &mut buffer, FILE_NAME_NORMALIZED) }
            as usize;
        if length == 0 || length >= buffer.len() {
            return None;
        }
        Some(String::from_utf16_lossy(&buffer[..length]))
    }

    fn print_report(state: &Accumulator, seed: &SeedReport, seconds: u64) {
        let write_completed_ok: u64 = state
            .files
            .values()
            .map(|file| file.write_completed_ok)
            .sum();
        let write_completed_failed: u64 = state
            .files
            .values()
            .map(|file| file.write_completed_failed)
            .sum();
        let flush_completed_ok: u64 = state
            .files
            .values()
            .map(|file| file.flush_completed_ok)
            .sum();
        let flush_completed_failed: u64 = state
            .files
            .values()
            .map(|file| file.flush_completed_failed)
            .sum();
        println!(
            "[acdf-etw] STATS seconds={} providerEvents={} allWrites={} allWriteBytes={} codexWrites={} codexWriteBytes={} targetWrites={} targetWriteBytes={} targetFlushes={} writeOK={} writeFailed={} flushOK={} flushFailed={} pending={} seededObjects={} nameEvents={} createEvents={} schemaErrors={}",
            seconds,
            state.all_events,
            state.all_write_events,
            state.all_write_bytes,
            state.selected_pid_write_events,
            state.selected_pid_write_bytes,
            state.target_write_events,
            state.target_write_bytes,
            state.target_flush_events,
            write_completed_ok,
            write_completed_failed,
            flush_completed_ok,
            flush_completed_failed,
            state.pending.len(),
            state.seeded_target_objects,
            state.target_name_events,
            state.target_create_events,
            state.schema_errors,
        );
        for (file, stats) in &state.files {
            println!(
                "[acdf-etw] FILE {} writes={} bytes={} writeOK={} writeFailed={} flushes={} flushOK={} flushFailed={}",
                file,
                stats.write_events,
                stats.write_bytes,
                stats.write_completed_ok,
                stats.write_completed_failed,
                stats.flush_events,
                stats.flush_completed_ok,
                stats.flush_completed_failed,
            );
        }
        println!(
            "[acdf-etw] COVERAGE targetHandles={} targetObjects={} nonTargetOrUnmappedCodexWrites={} completionMatches={} completionParseFailures={} pendingReplacements={}",
            seed.target_handles,
            state.target_file_objects.len(),
            state.non_target_or_unmapped_selected_pid_writes,
            state.operation_end_matches,
            state.completion_status_parse_failures,
            state.pending_replacements,
        );
        if state.all_write_events == 0 {
            println!("[acdf-etw] VERDICT inconclusive: provider produced no Write events");
        } else if seed.target_handles == 0
            && state.target_name_events == 0
            && state.target_create_events == 0
        {
            println!(
                "[acdf-etw] VERDICT inconclusive: no target FileObject/FileKey mapping was observed"
            );
        } else if state.target_write_events == 0 {
            println!(
                "[acdf-etw] VERDICT no Kernel-File Write event targeted Codex logs during this window"
            );
        } else {
            println!(
                "[acdf-etw] VERDICT Kernel-File observed {} target Write events ({} requested bytes)",
                state.target_write_events, state.target_write_bytes
            );
        }
        println!(
            "[acdf-etw] NOTE counts are file-system I/O requests, not SSD NAND writes or erase cycles"
        );
    }

    fn normalize_path(path: &str) -> String {
        path.replace('/', "\\")
            .trim_end_matches('\\')
            .trim_start_matches(r"\\?\")
            .to_lowercase()
    }

    fn drive_independent_tail(path: &str) -> &str {
        let bytes = path.as_bytes();
        if bytes.len() >= 3 && bytes[1] == b':' && bytes[2] == b'\\' {
            &path[2..]
        } else {
            path
        }
    }

    fn is_codex_log_name(name: &str) -> bool {
        let Some(rest) = name.strip_prefix("logs_") else {
            return false;
        };
        let version = rest
            .strip_suffix(".sqlite")
            .or_else(|| rest.strip_suffix(".sqlite-wal"))
            .or_else(|| rest.strip_suffix(".sqlite-shm"));
        version.is_some_and(|value| {
            !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
        })
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn accepts_only_numeric_codex_log_names() {
            assert!(is_codex_log_name("logs_2.sqlite"));
            assert!(is_codex_log_name("logs_15.sqlite-wal"));
            assert!(is_codex_log_name("logs_15.sqlite-shm"));
            assert!(!is_codex_log_name("logs_bad.sqlite"));
            assert!(!is_codex_log_name("state_5.sqlite"));
        }

        #[test]
        fn matcher_accepts_dos_and_device_paths_in_same_home() {
            let matcher = TargetMatcher {
                home: r"c:\users\fishbottle\.codex".into(),
                home_tail: r"\users\fishbottle\.codex".into(),
            };
            assert_eq!(
                matcher.target_name(r"\\?\C:\Users\FishBottle\.codex\logs_2.sqlite-wal"),
                Some("logs_2.sqlite-wal".into())
            );
            assert_eq!(
                matcher
                    .target_name(r"\Device\HarddiskVolume4\Users\FishBottle\.codex\logs_2.sqlite"),
                Some("logs_2.sqlite".into())
            );
            assert_eq!(matcher.target_name(r"D:\other\.codex\logs_2.sqlite"), None);
        }
    }
}
