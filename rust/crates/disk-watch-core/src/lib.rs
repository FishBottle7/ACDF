//! ACDF core — Anti Codex Disk Fxxk
//! Sampling, alerts, whitelist, codex shield (confirm-only).
//!
//! Security invariants:
//! - No process kill API
//! - Codex shield never runs without explicit Confirm
//! - No custom URL protocol side effects here

mod alert;
mod codex;
mod config;
mod etw_disk;
mod ipc;
mod rank;
mod sample;
mod whitelist;

pub use alert::{AlertKind, AlertState, TickOutcome};
pub use codex::{
    has_logs_reparse as codex_has_logs_reparse, is_logs_ram_mode as codex_is_logs_ram_mode,
    is_shielded as codex_is_shielded, list_candidates as codex_list_candidates,
    list_shielded as codex_list_shielded, process_running as codex_process_running,
    restore_latest as codex_restore_latest, shield as codex_shield,
    shield_all as codex_shield_all, should_skip_hard_shield as codex_should_skip_hard_shield,
    CodexError,
};
pub use config::{Config, ConfigError};
pub use ipc::{Request, Response, StatusSnapshot, TopProc, IPC_ADDR};
pub use etw_disk::{EtwDiskDelta, EtwDiskProbe};
pub use rank::{RankEntry, RankSnapshot, RankStore};
pub use sample::{DiskSnapshot, ProcessIo, Sampler, SamplerError};
pub use whitelist::Whitelist;

use std::path::PathBuf;

/// Short product name
pub const APP_NAME: &str = "ACDF";
/// Full product name
pub const APP_FULL_NAME: &str = "Anti Codex Disk Fxxk";

/// Data directory: %LOCALAPPDATA%\ACDF
pub fn data_dir() -> PathBuf {
    directories::BaseDirs::new()
        .map(|b| b.data_local_dir().join("ACDF"))
        .unwrap_or_else(|| PathBuf::from(r".\ACDF-data"))
}

pub const MUTEX_NAME: &str = "Global\\ACDF.Monitor";
/// Loopback TCP JSON-line IPC (local only). No kill commands.
pub const IPC_PORT: u16 = 17865;
