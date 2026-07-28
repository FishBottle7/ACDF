//! Codex log shield — **never** call from daemon auto path.
//! Only GUI/CLI with explicit user confirm should invoke `shield`.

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

/// List shield candidates (files only, not already directories).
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
        // logs_2.sqlite, logs_2.sqlite-wal, logs_2.sqlite-shm
        if name.starts_with(LOG_PREFIX)
            && (name.ends_with(".sqlite")
                || name.ends_with(".sqlite-wal")
                || name.ends_with(".sqlite-shm"))
        {
            out.push(path);
        }
    }
    out
}

/// Backup log DBs then replace main .sqlite with empty directory (blocks SQLite open).
/// Never touches state_*.sqlite. Does **not** kill processes.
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
        // safety: never shield state or non-logs
        if name.starts_with("state_") || !name.starts_with(LOG_PREFIX) {
            continue;
        }
        // must live under codex_home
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
        // Only main .sqlite becomes a directory trap; wal/shm just deleted after backup
        if name.ends_with(".sqlite") && !name.contains("-wal") && !name.contains("-shm") {
            fs::create_dir(f)?;
            done.push(format!("{name} -> dir placeholder ({})", dest.display()));
        } else {
            done.push(format!("{name} removed after backup ({})", dest.display()));
        }
    }
    Ok(done)
}

/// Restore latest backup folder over placeholders.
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
        // only restore log DBs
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
        fs::copy(&src, &dst)?;
    }
    Ok(format!("restored from {}", latest.display()))
}
