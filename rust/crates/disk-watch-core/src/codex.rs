//! Codex helpers: list logs_* candidates, process detect, logs-on-RAM markers.
//! Never mutates logs (no hard shield / backup).

use std::fs;
use std::path::{Path, PathBuf};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum CodexError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("{0}")]
    Msg(String),
}

/// Only tracing feedback logs. Never state_*.sqlite / history.
const LOG_PREFIX: &str = "logs_";

fn is_log_name(name: &str) -> bool {
    name.starts_with(LOG_PREFIX)
        && (name.ends_with(".sqlite")
            || name.ends_with(".sqlite-wal")
            || name.ends_with(".sqlite-shm"))
}

fn is_main_log_db(name: &str) -> bool {
    name.starts_with(LOG_PREFIX)
        && name.ends_with(".sqlite")
        && !name.contains("-wal")
        && !name.contains("-shm")
}

/// Real log files that can still grow.
pub fn list_candidates(codex_home: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir(codex_home) else {
        return out;
    };
    for e in rd.flatten() {
        let path = e.path();
        let Ok(ft) = e.file_type() else { continue };
        if !ft.is_file() {
            continue;
        }
        let name = e.file_name().to_string_lossy().to_string();
        if is_log_name(&name) {
            out.push(path);
        }
    }
    out
}

/// Marker from tools/codex-logs-ram.ps1.
pub fn is_logs_ram_mode(codex_home: &Path) -> bool {
    codex_home.join(".acdf-logs-on-ram").is_file()
}

/// True if any main logs_*.sqlite is a reparse point (symlink/junction to RAM store).
pub fn has_logs_reparse(codex_home: &Path) -> bool {
    let Ok(rd) = fs::read_dir(codex_home) else {
        return false;
    };
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        if !is_main_log_db(&name) {
            continue;
        }
        if e.file_type().map(|t| t.is_symlink()).unwrap_or(false) {
            return true;
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if let Ok(meta) = e.metadata() {
                const REPARSE: u32 = 0x400;
                if meta.file_attributes() & REPARSE != 0 {
                    return true;
                }
            }
        }
    }
    false
}

/// True if a Codex CLI process appears to be running.
pub fn process_running() -> bool {
    use sysinfo::{ProcessesToUpdate, System};
    let mut sys = System::new();
    sys.refresh_processes(ProcessesToUpdate::All, true);
    for (_pid, p) in sys.processes() {
        let name = p.name().to_string_lossy().to_lowercase();
        if name == "codex" || name == "codex.exe" {
            return true;
        }
        if name == "node" || name == "node.exe" {
            let cmd = p
                .cmd()
                .iter()
                .map(|s| s.to_string_lossy().to_lowercase())
                .collect::<Vec<_>>()
                .join(" ");
            if cmd.contains("@openai/codex")
                || cmd.contains("codex\\bin\\codex")
                || cmd.contains("codex/bin/codex")
                || cmd.contains("codex.js")
                || (cmd.contains("codex") && cmd.contains("node_modules"))
            {
                return true;
            }
        }
    }
    false
}
