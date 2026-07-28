//! JSON line protocol on 127.0.0.1:17865 (loopback only).
//! No kill commands.

use crate::rank::RankSnapshot;
use serde::{Deserialize, Serialize};

pub const IPC_ADDR: &str = "127.0.0.1:17865";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Request {
    Ping,
    Status,
    Rank,
    RankReset,
    /// Restore logs so Codex can start (auto-guard / launcher).
    CodexUnlock,
    /// Hard-shield logs now (auto-guard after exit / launcher).
    CodexLock,
    SetCodexAutoGuard { enabled: bool },
    ReloadWhitelist,
    WhitelistList,
    WhitelistAdd { name: String },
    WhitelistRemove { name: String },
    ReloadConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Response {
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pong: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<StatusSnapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rank: Option<RankSnapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub whitelist: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl Response {
    pub fn ok_pong(version: impl Into<String>) -> Self {
        Self {
            ok: true,
            error: None,
            pong: Some(version.into()),
            status: None,
            rank: None,
            whitelist: None,
            message: None,
        }
    }
    pub fn ok_status(s: StatusSnapshot) -> Self {
        Self {
            ok: true,
            error: None,
            pong: None,
            status: Some(s),
            rank: None,
            whitelist: None,
            message: None,
        }
    }
    pub fn ok_rank(r: RankSnapshot) -> Self {
        Self {
            ok: true,
            error: None,
            pong: None,
            status: None,
            rank: Some(r),
            whitelist: None,
            message: None,
        }
    }
    pub fn ok_whitelist(names: Vec<String>) -> Self {
        Self {
            ok: true,
            error: None,
            pong: None,
            status: None,
            rank: None,
            whitelist: Some(names),
            message: None,
        }
    }
    pub fn ok_msg(message: impl Into<String>) -> Self {
        Self {
            ok: true,
            error: None,
            pong: None,
            status: None,
            rank: None,
            whitelist: None,
            message: Some(message.into()),
        }
    }
    pub fn err(msg: impl Into<String>) -> Self {
        Self {
            ok: false,
            error: Some(msg.into()),
            pong: None,
            status: None,
            rank: None,
            whitelist: None,
            message: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct StatusSnapshot {
    pub running: bool,
    pub uptime_sec: u64,
    pub write_bps: f64,
    pub read_bps: f64,
    pub write_iops: f64,
    pub last_alert: Option<String>,
    pub alert_write_today: u64,
    pub alert_read_today: u64,
    pub persist_stats: bool,
    pub codex_notify: bool,
    pub whitelist: Vec<String>,
    pub top_writers: Vec<TopProc>,
    #[serde(default)]
    pub top_readers: Vec<TopProc>,
    #[serde(default)]
    pub codex_auto_guard: bool,
    #[serde(default)]
    pub codex_running: bool,
    #[serde(default)]
    pub codex_shielded: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TopProc {
    pub name: String,
    pub pid: u32,
    pub write_mb_s: f64,
    pub read_mb_s: f64,
}
