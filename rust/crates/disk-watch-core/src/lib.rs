//! ACDF core — Anti Codex Disk Fxxk
//! Sampling, alerts, whitelist, codex notify helpers.
//!
//! Security invariants:
//! - No process kill API
//! - No hard shield / log mutation from this crate

mod alert;
mod codex;
mod config;
mod etw_disk;
pub mod i18n;
mod ipc;
mod rank;
mod sample;
mod whitelist;

pub use alert::{AlertKind, AlertState, TickOutcome};
pub use codex::{
    has_logs_reparse as codex_has_logs_reparse, is_logs_ram_mode as codex_is_logs_ram_mode,
    list_candidates as codex_list_candidates, process_running as codex_process_running, CodexError,
};
pub use config::{Config, ConfigError};
pub use etw_disk::{EtwDiskDelta, EtwDiskProbe, EtwProcessBytes};
pub use i18n::Lang;
pub use ipc::{
    read_ipc_line, GuardianStatus, Request, Response, StatusSnapshot, TopProc, IPC_ADDR,
    IPC_MAX_LINE,
};
pub use rank::{RankEntry, RankSnapshot, RankStore};
pub use sample::{DiskSnapshot, ProcessIo, SampleBatch, Sampler, SamplerError};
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
