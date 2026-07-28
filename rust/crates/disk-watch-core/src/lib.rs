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
mod ipc;
mod sample;
mod whitelist;

pub use alert::{AlertKind, AlertState, TickOutcome};
pub use codex::{list_candidates as codex_list_candidates, restore_latest as codex_restore_latest, shield as codex_shield, CodexError};
pub use config::{Config, ConfigError};
pub use ipc::{Request, Response, StatusSnapshot, TopProc, IPC_ADDR};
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
