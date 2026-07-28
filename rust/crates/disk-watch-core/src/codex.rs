//! Codex log shield — **never** call from daemon auto path.
//! Only GUI/CLI with explicit user confirm should invoke `shield`.
//!
//! Hard shield (anti-write): backup logs_*, delete wal/shm, replace main
//! logs_*.sqlite with an **empty directory**. SQLite cannot open a directory,
//! so Codex stops writing that log DB (and typically cannot start until restore).
//!
//! Tradeoff is intentional: real write-block ⇒ Codex offline.
//! Use「还原」when you need Codex again. Never touches state_*.sqlite.

use std::fs;
use std::path::{Path, PathBuf};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum CodexError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("cancelled")]
    Cancelled,
    #[error("{0}")]
    Msg(String),
}

/// Only tracing feedback logs. Never state_*.sqlite / history (codex needs them to boot).
const LOG_PREFIX: &str = "logs_";
/// Soft-shield marker from older builds (empty sqlite + mark) — still recognized for restore.
const SHIELD_MARK: &str = ".acdf-shielded";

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

fn mark_path(sqlite_path: &Path) -> PathBuf {
    let mut s = sqlite_path.as_os_str().to_owned();
    s.push(SHIELD_MARK);
    PathBuf::from(s)
}

/// Real log files that can still grow (not already dir-trapped).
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

/// Active shields: directory traps (hard) and legacy soft markers.
pub fn list_shielded(codex_home: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir(codex_home) else {
        return out;
    };
    for e in rd.flatten() {
        let path = e.path();
        let name = e.file_name().to_string_lossy().to_string();
        let Ok(ft) = e.file_type() else { continue };
        if !is_main_log_db(&name) {
            continue;
        }
        if ft.is_dir() {
            out.push(path);
        } else if ft.is_file() && mark_path(&path).is_file() {
            out.push(path);
        }
    }
    out
}

pub fn is_shielded(codex_home: &Path) -> bool {
    !list_shielded(codex_home).is_empty()
}

/// Marker from tools/codex-logs-ram.ps1 — hard shield must not clobber RAM/store symlinks.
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

/// Hard-shield is unsafe while logs live on RAM/store links.
pub fn should_skip_hard_shield(codex_home: &Path) -> bool {
    is_logs_ram_mode(codex_home) || has_logs_reparse(codex_home)
}

/// Hard shield: backup then directory placeholder on main logs_*.sqlite.
/// Blocks all further writes to that log path. Codex will not start until restore.
pub fn shield(
    codex_home: &Path,
    backup_root: &Path,
    files: &[PathBuf],
) -> Result<Vec<String>, CodexError> {
    if files.is_empty() {
        return Ok(vec![]);
    }
    let home = codex_home
        .canonicalize()
        .unwrap_or_else(|_| codex_home.to_path_buf());
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S").to_string();
    let bk = backup_root.join(&stamp);
    fs::create_dir_all(&bk)?;
    let mut done = Vec::new();
    for f in files {
        let name = f
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "unknown".into());
        if name.starts_with("state_") || !name.starts_with(LOG_PREFIX) {
            continue;
        }
        let canon = f.canonicalize().unwrap_or_else(|_| f.to_path_buf());
        if !canon.starts_with(&home) {
            continue;
        }
        if !f.is_file() {
            continue;
        }
        let dest = bk.join(&name);
        fs::copy(f, &dest)?;
        let mut perms = fs::metadata(f)?.permissions();
        #[cfg(windows)]
        {
            perms.set_readonly(false);
        }
        let _ = fs::set_permissions(f, perms);
        fs::remove_file(f)?;
        let mark = mark_path(f);
        if mark.is_file() {
            let _ = fs::remove_file(&mark);
        }
        if is_main_log_db(&name) {
            fs::create_dir(f)?;
            done.push(format!(
                "{name} -> 目录占位防写 (备份 {})",
                dest.display()
            ));
        } else {
            done.push(format!("{name} 已备份并删除 ({})", dest.display()));
        }
    }
    Ok(done)
}

/// Restore latest backup over hard/soft placeholders.
pub fn restore_latest(codex_home: &Path, backup_root: &Path) -> Result<String, CodexError> {
    if !backup_root.is_dir() {
        return Err(CodexError::Msg("no backup dir".into()));
    }
    let mut dirs: Vec<_> = fs::read_dir(backup_root)?
        .flatten()
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
        .map(|e| e.path())
        .collect();
    dirs.sort();
    let latest = dirs
        .pop()
        .ok_or_else(|| CodexError::Msg("no backups".into()))?;
    for e in fs::read_dir(&latest)?.flatten() {
        let src = e.path();
        if !src.is_file() {
            continue;
        }
        let name = e.file_name();
        let name_s = name.to_string_lossy();
        if !name_s.starts_with(LOG_PREFIX) {
            continue;
        }
        let dst = codex_home.join(&name);
        if dst.exists() {
            if dst.is_dir() {
                fs::remove_dir_all(&dst)?;
            } else {
                fs::remove_file(&dst)?;
            }
        }
        let mark = mark_path(&dst);
        if mark.is_file() {
            let _ = fs::remove_file(&mark);
        }
        fs::copy(&src, &dst)?;
    }
    if let Ok(rd) = fs::read_dir(codex_home) {
        for e in rd.flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if n.ends_with(SHIELD_MARK) {
                let _ = fs::remove_file(e.path());
            }
        }
    }
    Ok(format!("restored from {}", latest.display()))
}

/// True if a Codex CLI process appears to be running (node …/@openai/codex… or codex.exe).
pub fn process_running() -> bool {
    use sysinfo::{ProcessesToUpdate, System};
    let mut sys = System::new();
    sys.refresh_processes(ProcessesToUpdate::All, true);
    for (_pid, p) in sys.processes() {
        let name = p.name().to_string_lossy().to_lowercase();
        if name == "codex" || name == "codex.exe" {
            return true;
        }
        // npm/cli: node.exe with codex.js / @openai/codex on cmdline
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

/// Shield every current log candidate under codex_home (used by auto-guard / CLI).
pub fn shield_all(codex_home: &Path, backup_root: &Path) -> Result<Vec<String>, CodexError> {
    let files = list_candidates(codex_home);
    shield(codex_home, backup_root, &files)
}
