//! JSON line protocol on 127.0.0.1:17865 (loopback only).
//! No kill commands.

use crate::config::Config;
use crate::rank::RankSnapshot;
use serde::{Deserialize, Serialize};
use std::io::{self, BufRead, Read};

pub const IPC_ADDR: &str = "127.0.0.1:17865";
pub const IPC_PROTOCOL_VERSION: u32 = 3;
/// Maximum size of one JSON-line request or response, including the newline.
pub const IPC_MAX_LINE: usize = 64 * 1024;

/// Read one bounded JSON line from an IPC stream.
pub fn read_ipc_line<R: BufRead>(reader: &mut R) -> io::Result<Option<String>> {
    let mut limited = Read::take(reader, (IPC_MAX_LINE + 1) as u64);
    let mut line = String::new();
    let n = limited.read_line(&mut line)?;
    if n == 0 {
        return Ok(None);
    }
    if n > IPC_MAX_LINE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "IPC line too long",
        ));
    }
    Ok(Some(line))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Request {
    Ping,
    Status,
    Rank,
    RankWindow {
        window_sec: u64,
    },
    RankReset,
    /// GUI one-click: run tools/deploy-codex-protect.ps1 (logs RAM + PATH shim).
    DeployCodexProtect {
        undo: bool,
    },
    /// GUI: bare dismount of the RAM volume (no symlink/startup changes).
    DismountRamDisk,
    GetConfig,
    /// Persist settings; daemon hot-reloads most fields (ETW needs process restart).
    SaveConfig {
        config: Config,
    },
    /// Protocol-v2 config save. New clients use this so an old daemon cannot
    /// accept the request while silently dropping fields it does not know.
    SaveConfigV2 {
        config: Config,
    },
    ReloadWhitelist,
    WhitelistList,
    WhitelistAdd {
        name: String,
    },
    WhitelistRemove {
        name: String,
    },
    ReloadConfig,
    /// Persist the desired guardian state; daemon starts/stops the worker asynchronously.
    SetGuardian {
        enabled: bool,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Response {
    pub ok: bool,
    #[serde(default)]
    pub protocol_version: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pong: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<StatusSnapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rank: Option<RankSnapshot>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config: Option<Config>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub whitelist: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

impl Response {
    fn base() -> Self {
        Self {
            ok: true,
            protocol_version: IPC_PROTOCOL_VERSION,
            error: None,
            pong: None,
            status: None,
            rank: None,
            config: None,
            whitelist: None,
            message: None,
        }
    }
    pub fn ok_pong(version: impl Into<String>) -> Self {
        Self {
            pong: Some(version.into()),
            ..Self::base()
        }
    }
    pub fn ok_status(s: StatusSnapshot) -> Self {
        Self {
            status: Some(s),
            ..Self::base()
        }
    }
    pub fn ok_rank(r: RankSnapshot) -> Self {
        Self {
            rank: Some(r),
            ..Self::base()
        }
    }
    pub fn ok_config(c: Config) -> Self {
        Self {
            config: Some(c),
            ..Self::base()
        }
    }
    pub fn ok_whitelist(names: Vec<String>) -> Self {
        Self {
            whitelist: Some(names),
            ..Self::base()
        }
    }
    pub fn ok_msg(message: impl Into<String>) -> Self {
        Self {
            message: Some(message.into()),
            ..Self::base()
        }
    }
    pub fn err(msg: impl Into<String>) -> Self {
        Self {
            ok: false,
            protocol_version: IPC_PROTOCOL_VERSION,
            error: Some(msg.into()),
            pong: None,
            status: None,
            rank: None,
            config: None,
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
    /// Newest-first alert messages. An existing message is replaced in place
    /// while its underlying above-threshold episode remains active.
    #[serde(default)]
    pub recent_alerts: Vec<String>,
    pub alert_write_today: u64,
    pub alert_read_today: u64,
    pub persist_stats: bool,
    pub codex_notify: bool,
    /// Notifications are suppressed while metrics and history continue.
    #[serde(default)]
    pub silent_mode: bool,
    /// Per-app write alert threshold (B/s), surfaced for GUI display.
    #[serde(default)]
    pub app_write_bytes_threshold: u64,
    /// Per-app read alert threshold (B/s).
    #[serde(default)]
    pub app_read_bytes_threshold: u64,
    pub whitelist: Vec<String>,
    pub top_writers: Vec<TopProc>,
    #[serde(default)]
    pub top_readers: Vec<TopProc>,
    #[serde(default)]
    pub codex_logs_ram: bool,
    /// "OSFMount" | "ImDisk" | "" if none installed
    #[serde(default)]
    pub ram_tool: String,
    /// True if preferred RAM volume (e.g. R:) is mounted
    #[serde(default)]
    pub ram_drive_ready: bool,
    #[serde(default)]
    pub codex_running: bool,
    /// ETW disk probe enabled in config.
    #[serde(default)]
    pub etw_disk: bool,
    /// ETW session actually running.
    #[serde(default)]
    pub etw_active: bool,
    #[serde(default)]
    pub etw_events: u64,
    #[serde(default)]
    pub etw_error: Option<String>,
    #[serde(default)]
    pub guardian: GuardianStatus,
}

/// Daemon-owned view of the isolated `acdf-guardian.exe` worker.
/// `observed_log_*` aggregates logical INSERT rows/bytes across all attached
/// Codex processes while the verified SQLite drop trigger was active; it is
/// not an SSD NAND erase count.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
#[serde(default)]
pub struct GuardianStatus {
    pub enabled: bool,
    pub running: bool,
    pub worker_pid: u32,
    pub codex_pids: Vec<u32>,
    pub attached_pids: Vec<u32>,
    pub attaching_pids: Vec<u32>,
    pub tracked_handles: u64,
    pub matched_handles: u64,
    pub dropped_write_calls: u64,
    pub dropped_bytes: u64,
    pub suppressed_flush_calls: u64,
    pub attach_sessions: u64,
    pub observed_log_entries: u64,
    pub observed_log_bytes: u64,
    pub observed_log_handle_discoveries: u64,
    pub tracked_log_handles: u64,
    pub observed_log_write_calls: u64,
    pub observed_log_write_bytes: u64,
    pub observed_log_flush_calls: u64,
    pub observed_log_mapped_views: u64,
    pub trigger_installs: u64,
    pub checkpoint_writes: u64,
    pub trigger_active: bool,
    pub protected_database: Option<String>,
    pub observer_ready: bool,
    pub last_error: Option<String>,
    pub updated_unix_ms: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TopProc {
    pub name: String,
    pub pid: u32,
    pub write_mb_s: f64,
    pub read_mb_s: f64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn bounded_line_reader_accepts_normal_input() {
        let mut input = Cursor::new(b"{\"cmd\":\"ping\"}\n".to_vec());
        let line = read_ipc_line(&mut input).unwrap().unwrap();
        assert!(line.ends_with('\n'));
    }

    #[test]
    fn bounded_line_reader_rejects_oversized_input() {
        let mut input = Cursor::new(vec![b'x'; IPC_MAX_LINE + 1]);
        let error = read_ipc_line(&mut input).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }
}
