use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::io::Write;
use std::path::PathBuf;
use thiserror::Error;

use crate::data_dir;
use crate::i18n::Lang;

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("json: {0}")]
    Json(#[from] serde_json::Error),
}

/// Full config. JSON accepts snake_case and selected PascalCase aliases from PS Install.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Interface language for the GUI and for the notifications the daemon
    /// raises. Every process applies it at startup and on each config change.
    pub language: Lang,
    /// Whether physical-disk aggregate writes can raise alerts. Per-app ETW
    /// write alerts are independent and remain enabled when this is false.
    pub full_disk_write_alert: bool,
    /// Whether physical-disk aggregate reads can raise alerts. Per-app ETW
    /// read alerts are independent and remain enabled when this is false.
    pub full_disk_read_alert: bool,
    pub write_bytes_threshold: u64,
    pub write_iops_threshold: f64,
    pub write_sustain_sec: u32,
    pub read_bytes_threshold: u64,
    pub read_write_ratio: f64,
    pub read_sustain_sec: u32,
    /// Per-app write alert threshold (B/s). A single process holding above this
    /// for write_sustain_sec triggers an app-scoped alert. Default 1 MB/s.
    pub app_write_bytes_threshold: u64,
    /// Per-app read alert threshold (B/s). Default 20 MB/s.
    pub app_read_bytes_threshold: u64,
    /// Per-app read/write ratio gate (mirrors full-disk read_write_ratio semantics).
    pub app_read_write_ratio: f64,
    /// Preferred sample period in milliseconds (PDH poll). Default 500.
    pub sample_interval_ms: u32,
    /// Legacy seconds; if set in JSON without sample_interval_ms, converted to ms.
    #[serde(default)]
    pub sample_interval_sec: u32,
    pub cooldown_sec: u32,
    pub persist_stats: bool,
    /// Daemon may *notify* about codex log files (never mutates them).
    pub codex_notify: bool,
    /// Keep collecting metrics and history, but suppress all user notifications.
    pub silent_mode: bool,
    /// logs_* on RAM/store + PATH codex shim (deploy-codex-protect).
    pub codex_logs_ram: bool,
    /// Install the safe logs INSERT trigger and run the read-only observer.
    pub codex_hook_enabled: bool,
    /// Kernel DiskIO ETW for byte-accurate rank (needs admin; default off).
    pub etw_disk: bool,
    /// Start the native GUI hidden in the notification area at user logon.
    pub start_gui_at_login: bool,
    pub codex_home: PathBuf,
    pub codex_scan_period_sec: u32,
    pub whitelist_reload_sec: u32,
    pub data_dir: PathBuf,
}

impl Default for Config {
    fn default() -> Self {
        let dd = data_dir();
        Self {
            language: Lang::default(),
            full_disk_write_alert: false,
            full_disk_read_alert: false,
            write_bytes_threshold: 5 * 1024 * 1024,
            write_iops_threshold: 200.0,
            write_sustain_sec: 3,
            read_bytes_threshold: 50 * 1024 * 1024,
            read_write_ratio: 5.0,
            // wall-clock seconds of continuous high read before alert
            read_sustain_sec: 3,
            app_write_bytes_threshold: 1024 * 1024,
            app_read_bytes_threshold: 20 * 1024 * 1024,
            app_read_write_ratio: 5.0,
            sample_interval_ms: 500,
            sample_interval_sec: 0,
            cooldown_sec: 60,
            persist_stats: false,
            codex_notify: false,
            silent_mode: false,
            codex_logs_ram: false,
            codex_hook_enabled: false,
            etw_disk: false,
            start_gui_at_login: true,
            codex_home: directories::UserDirs::new()
                .map(|u| u.home_dir().join(".codex"))
                .unwrap_or_else(|| PathBuf::from(r".\.codex")),
            codex_scan_period_sec: 60,
            whitelist_reload_sec: 30,
            data_dir: dd,
        }
    }
}

impl Config {
    pub fn path() -> PathBuf {
        data_dir().join("config.json")
    }

    pub fn load() -> Result<Self, ConfigError> {
        let p = Self::path();
        if !p.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(&p)?;
        let v = parse_json(&raw)?;
        Ok(Self::from_json_value(&v))
    }

    pub fn from_json_value(v: &Value) -> Self {
        let mut c = Self::default();

        // booleans
        if let Some(b) = bool_key(v, &["full_disk_write_alert", "FullDiskWriteAlert"]) {
            c.full_disk_write_alert = b;
        }
        if let Some(b) = bool_key(v, &["full_disk_read_alert", "FullDiskReadAlert"]) {
            c.full_disk_read_alert = b;
        }
        if let Some(b) = bool_key(v, &["persist_stats", "PersistStats"]) {
            c.persist_stats = b;
        }
        // codex_notify: prefer explicit; legacy Install wrote CodexShield for notify intent.
        if let Some(b) = bool_key(v, &["codex_notify"]) {
            c.codex_notify = b;
        } else if let Some(b) = bool_key(v, &["CodexShield"]) {
            c.codex_notify = b;
        }
        if let Some(b) = bool_key(v, &["silent_mode", "SilentMode", "silent"]) {
            c.silent_mode = b;
        }
        if let Some(b) = bool_key(v, &["codex_logs_ram", "CodexLogsRam"]) {
            c.codex_logs_ram = b;
        }
        if let Some(b) = bool_key(v, &["codex_hook_enabled", "CodexHookEnabled"]) {
            c.codex_hook_enabled = b;
        }
        if let Some(b) = bool_key(v, &["etw_disk", "EtwDisk", "experimental_etw"]) {
            c.etw_disk = b;
        }
        if let Some(b) = bool_key(
            v,
            &["start_gui_at_login", "StartGuiAtLogin", "tray_autostart"],
        ) {
            c.start_gui_at_login = b;
        }

        if let Some(n) = u64_key(v, &["write_bytes_threshold", "WriteBytesThreshold"]) {
            c.write_bytes_threshold = n;
        }
        if let Some(n) = f64_key(v, &["write_iops_threshold", "WriteIopsThreshold"]) {
            c.write_iops_threshold = n;
        }
        if let Some(n) = u64_key(v, &["write_sustain_sec", "WriteSustainSec"]) {
            c.write_sustain_sec = saturating_u32(n);
        }
        if let Some(n) = u64_key(v, &["read_bytes_threshold", "ReadBytesThreshold"]) {
            c.read_bytes_threshold = n;
        }
        if let Some(n) = f64_key(v, &["read_write_ratio", "ReadWriteRatio"]) {
            c.read_write_ratio = n;
        }
        if let Some(n) = u64_key(v, &["read_sustain_sec", "ReadSustainSec"]) {
            c.read_sustain_sec = saturating_u32(n);
        }
        if let Some(n) = u64_key(v, &["app_write_bytes_threshold", "AppWriteBytesThreshold"]) {
            c.app_write_bytes_threshold = n;
        }
        if let Some(n) = u64_key(v, &["app_read_bytes_threshold", "AppReadBytesThreshold"]) {
            c.app_read_bytes_threshold = n;
        }
        if let Some(n) = f64_key(v, &["app_read_write_ratio", "AppReadWriteRatio"]) {
            c.app_read_write_ratio = n;
        }
        if let Some(n) = u64_key(v, &["sample_interval_ms", "SampleIntervalMs"]) {
            c.sample_interval_ms = n.clamp(200, 10_000) as u32;
        } else if let Some(n) = u64_key(v, &["sample_interval_sec", "SampleInterval"]) {
            // legacy: seconds → ms
            c.sample_interval_sec = saturating_u32(n);
            c.sample_interval_ms = n.max(1).saturating_mul(1000).min(10_000) as u32;
        }
        if let Some(n) = u64_key(v, &["cooldown_sec", "CooldownSec"]) {
            c.cooldown_sec = saturating_u32(n);
        }
        if let Some(n) = u64_key(v, &["codex_scan_period_sec", "CodexScanPeriod"]) {
            c.codex_scan_period_sec = saturating_u32(n);
        }
        if let Some(n) = u64_key(v, &["whitelist_reload_sec"]) {
            c.whitelist_reload_sec = saturating_u32(n);
        }
        if let Some(s) = str_key(v, &["language", "Language", "lang", "Lang", "ui_language"]) {
            if let Some(l) = Lang::from_tag(&s) {
                c.language = l;
            }
        }
        if let Some(s) = str_key(v, &["codex_home", "CodexHome"]) {
            c.codex_home = PathBuf::from(s);
        }
        if let Some(s) = str_key(v, &["data_dir", "DataDir"]) {
            c.data_dir = PathBuf::from(s);
        }
        c
    }

    pub fn save(&self) -> Result<(), ConfigError> {
        let p = Self::path();
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent)?;
        }
        let temp = p.with_extension(format!("json.{}.tmp", std::process::id()));
        let mut file = fs::File::create(&temp)?;
        file.write_all(serde_json::to_string_pretty(self)?.as_bytes())?;
        file.sync_all()?;
        drop(file);
        if let Err(error) = replace_file(&temp, &p) {
            let _ = fs::remove_file(&temp);
            return Err(error.into());
        }
        Ok(())
    }

    pub fn log_path(&self) -> PathBuf {
        self.data_dir.join("acdf.log")
    }
    pub fn stats_path(&self) -> PathBuf {
        self.data_dir.join("stats.jsonl")
    }
    pub fn whitelist_path(&self) -> PathBuf {
        self.data_dir.join("whitelist.json")
    }
    pub fn ensure_dirs(&self) -> std::io::Result<()> {
        fs::create_dir_all(&self.data_dir)
    }

    /// Effective poll period (ms), never below 200.
    pub fn sample_period_ms(&self) -> u64 {
        let ms = if self.sample_interval_ms > 0 {
            self.sample_interval_ms
        } else if self.sample_interval_sec > 0 {
            self.sample_interval_sec.saturating_mul(1000)
        } else {
            500
        };
        u64::from(ms).clamp(200, 10_000)
    }
}

#[cfg(windows)]
fn replace_file(source: &std::path::Path, destination: &std::path::Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::{
        MoveFileExW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    };
    let source: Vec<u16> = source.as_os_str().encode_wide().chain(Some(0)).collect();
    let destination: Vec<u16> = destination
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    unsafe {
        MoveFileExW(
            PCWSTR(source.as_ptr()),
            PCWSTR(destination.as_ptr()),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    }
    .map_err(|error| std::io::Error::other(error.to_string()))
}

#[cfg(not(windows))]
fn replace_file(source: &std::path::Path, destination: &std::path::Path) -> std::io::Result<()> {
    fs::rename(source, destination)
}

fn parse_json(raw: &str) -> Result<Value, serde_json::Error> {
    serde_json::from_str(raw.strip_prefix('\u{feff}').unwrap_or(raw))
}

fn bool_key(v: &Value, keys: &[&str]) -> Option<bool> {
    keys.iter()
        .find_map(|k| v.get(*k).and_then(|x| x.as_bool()))
}
fn u64_key(v: &Value, keys: &[&str]) -> Option<u64> {
    keys.iter().find_map(|k| {
        v.get(*k).and_then(|x| {
            x.as_u64()
                .or_else(|| x.as_i64().and_then(|i| u64::try_from(i).ok()))
                .or_else(|| {
                    x.as_f64().and_then(|f| {
                        if f.is_finite() && f >= 0.0 && f <= u64::MAX as f64 {
                            Some(f as u64)
                        } else {
                            None
                        }
                    })
                })
        })
    })
}
fn f64_key(v: &Value, keys: &[&str]) -> Option<f64> {
    keys.iter().find_map(|k| {
        v.get(*k)
            .and_then(|x| x.as_f64().or_else(|| x.as_u64().map(|u| u as f64)))
            .filter(|value| value.is_finite() && *value >= 0.0)
    })
}

fn saturating_u32(value: u64) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}
fn str_key(v: &Value, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|k| v.get(*k).and_then(|x| x.as_str().map(|s| s.to_string())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_notify_prefers_explicit() {
        let v: Value = serde_json::json!({
            "CodexShield": false,
            "codex_notify": true
        });
        let c = Config::from_json_value(&v);
        assert!(c.codex_notify);
    }

    #[test]
    fn loads_thresholds() {
        let v: Value = serde_json::json!({
            "full_disk_write_alert": true,
            "write_bytes_threshold": 1048576,
            "cooldown_sec": 30,
            "sample_interval_sec": 2,
            "codex_hook_enabled": true
        });
        let c = Config::from_json_value(&v);
        assert!(c.full_disk_write_alert);
        assert_eq!(c.write_bytes_threshold, 1048576);
        assert_eq!(c.cooldown_sec, 30);
        assert_eq!(c.sample_period_ms(), 2000);
        assert!(c.codex_hook_enabled);
    }

    #[test]
    fn loads_powershell_utf8_bom() {
        let value = parse_json("\u{feff}{\"etw_disk\":true}").unwrap();
        let config = Config::from_json_value(&value);

        assert!(config.etw_disk);
    }

    #[test]
    fn full_disk_write_alert_defaults_off() {
        assert!(!Config::default().full_disk_write_alert);
        assert!(!Config::from_json_value(&serde_json::json!({})).full_disk_write_alert);
    }

    #[test]
    fn full_disk_read_alert_defaults_off_and_accepts_alias() {
        assert!(!Config::default().full_disk_read_alert);
        assert!(!Config::from_json_value(&serde_json::json!({})).full_disk_read_alert);
        assert!(
            Config::from_json_value(&serde_json::json!({
                "FullDiskReadAlert": true
            }))
            .full_disk_read_alert
        );
    }

    #[test]
    fn gui_autostart_defaults_on_and_accepts_legacy_alias() {
        assert!(Config::default().start_gui_at_login);
        assert!(
            !Config::from_json_value(&serde_json::json!({
                "tray_autostart": false
            }))
            .start_gui_at_login
        );
    }

    #[test]
    fn silent_mode_defaults_off_and_accepts_aliases() {
        assert!(!Config::default().silent_mode);
        assert!(
            Config::from_json_value(&serde_json::json!({
                "SilentMode": true
            }))
            .silent_mode
        );
    }

    #[test]
    fn language_defaults_to_chinese_and_accepts_tags() {
        assert_eq!(Config::default().language, Lang::Zh);
        assert_eq!(
            Config::from_json_value(&serde_json::json!({})).language,
            Lang::Zh
        );
        assert_eq!(
            Config::from_json_value(&serde_json::json!({ "language": "en" })).language,
            Lang::En
        );
        assert_eq!(
            Config::from_json_value(&serde_json::json!({ "Language": "en-US" })).language,
            Lang::En
        );
        // An unknown tag must not silently blank the preference.
        assert_eq!(
            Config::from_json_value(&serde_json::json!({ "language": "klingon" })).language,
            Lang::Zh
        );
    }

    #[test]
    fn negative_unsigned_values_are_ignored() {
        let c = Config::from_json_value(&serde_json::json!({
            "write_bytes_threshold": -1,
            "read_bytes_threshold": -4.5
        }));
        assert_eq!(
            c.write_bytes_threshold,
            Config::default().write_bytes_threshold
        );
        assert_eq!(
            c.read_bytes_threshold,
            Config::default().read_bytes_threshold
        );
    }

    #[test]
    fn oversized_duration_does_not_wrap_to_zero() {
        let c = Config::from_json_value(&serde_json::json!({
            "cooldown_sec": u64::MAX,
            "sample_interval_sec": u64::MAX
        }));
        assert_eq!(c.cooldown_sec, u32::MAX);
        assert_eq!(c.sample_interval_sec, u32::MAX);
        assert_eq!(c.sample_interval_ms, 10_000);
    }
}
