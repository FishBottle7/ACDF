//! Alert string parsing. The daemon emits a machine-readable one-liner; the GUI
//! turns it into a headline plus a detail line and never shows the raw token
//! soup except on hover.
//!
//! The wire line carries no prose: attribution arrives as `culprit=` (one
//! confirmed process) or `top=` (candidate list), both language-neutral, so the
//! same alert renders in whichever language the GUI is running in. Lines from
//! an older daemon still parse via the legacy `ETW确认` marker.

use disk_watch_core::tr;

/// Machine token that carries the confirmed process, e.g.
/// `culprit=msedge.exe(4321)=12.3MB/s`. Extends to the end of the line.
const CULPRIT_KEY: &str = "culprit=";
/// Machine token that carries the candidate list. Extends to the end of the line.
const TOP_KEY: &str = "top=";
/// Pre-`culprit=` daemons prefixed the confirmed process with this.
const LEGACY_CULPRIT_MARKER: &str = "ETW确认 ";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlertScope {
    App,
    Disk,
    Unknown,
}

pub fn alert_scope(raw: &str) -> AlertScope {
    for token in raw.split_ascii_whitespace() {
        match token {
            "scope=app" => return AlertScope::App,
            "scope=disk" => return AlertScope::Disk,
            _ => {}
        }
    }

    // Compatibility with alerts emitted before scope was added.
    if raw.contains(LEGACY_CULPRIT_MARKER)
        || raw
            .split_ascii_whitespace()
            .any(|token| token == "source=etw")
    {
        AlertScope::App
    } else if raw.contains("WRITE") || raw.contains("READ") {
        AlertScope::Disk
    } else {
        AlertScope::Unknown
    }
}

/// Scope-qualified headline. An app-scoped ETW alert must never be labelled as
/// a physical-disk threshold breach, and vice versa.
pub fn alert_title(raw: &str) -> &'static str {
    match (
        alert_scope(raw),
        raw.contains("WRITE"),
        raw.contains("READ"),
    ) {
        (AlertScope::App, true, _) => tr!("单应用高频写盘", "App writing hard"),
        (AlertScope::App, _, true) => tr!("单应用扫盘", "App scanning the disk"),
        (AlertScope::Disk, true, _) => tr!("物理盘高频写入", "Disk write burst"),
        (AlertScope::Disk, _, true) => tr!("物理盘高频读取", "Disk read burst"),
        _ => tr!("ACDF 告警", "ACDF alert"),
    }
}

/// Tone hint for the alert row's leading accent bar.
pub fn alert_is_write(raw: &str) -> bool {
    raw.contains("WRITE")
}

/// Stable daemon-issued identity for one uninterrupted alert episode. Duration
/// updates keep this token while changing the human-readable message.
pub fn alert_event_id(raw: &str) -> Option<&str> {
    raw.split_ascii_whitespace()
        .find_map(|token| token.strip_prefix("event="))
}

pub fn human_alert(raw: &str) -> (String, String) {
    let kind = if raw.contains("WRITE") {
        tr!("写盘", "Write")
    } else if raw.contains("READ") {
        tr!("扫盘", "Read")
    } else {
        tr!("告警", "Alert")
    };
    let dur = int_after(raw, "dur=");
    let (culprit_name, culprit_pid, culprit_rate) = parse_culprit(raw);
    let culprit = culprit_name.map(|name| {
        let mut label = match culprit_pid {
            Some(pid) => format!("{name}({pid})"),
            None => name,
        };
        if let Some(rate) = culprit_rate {
            label.push_str(&format!("={rate:.1} MB/s"));
        }
        label
    });
    let w = num_after(raw, "w=");
    let r = num_after(raw, "r=");
    let iops = num_after(raw, "iops=");

    let mut head = if let Some(ref c) = culprit {
        format!("{kind} · {c}")
    } else {
        let mut parts = vec![kind.to_string()];
        if let Some(x) = w {
            parts.push(tr!(
                format!("全盘写 {x:.1} MB/s"),
                format!("disk write {x:.1} MB/s")
            ));
        }
        if let Some(x) = r {
            parts.push(tr!(
                format!("全盘读 {x:.1} MB/s"),
                format!("disk read {x:.1} MB/s")
            ));
        }
        if let Some(x) = iops {
            if x > 0.0 {
                parts.push(format!("IOPS {x:.0}"));
            }
        }
        parts.join(" · ")
    };
    if let Some(d) = dur {
        head = tr!(
            format!("{head} · 持续 {d}s"),
            format!("{head} · sustained {d}s")
        );
    }
    let detail = if let Some(c) = &culprit {
        // An ETW app alert is intentionally app-scoped. Physical totals remain
        // in the diagnostic log, but mixing them into the UI makes the alert
        // look like an aggregate-disk threshold fired.
        c.clone()
    } else {
        value_to_end(raw, TOP_KEY)
            .map(|list| {
                list.split(',')
                    .map(str::trim)
                    .filter(|x| !x.is_empty())
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "—".into())
    };
    (head, detail)
}

/// Value of a trailing `key=` token: everything after it, since these carry
/// spaces and are always emitted last.
fn value_to_end<'a>(raw: &'a str, key: &str) -> Option<&'a str> {
    let start = raw.find(key)? + key.len();
    Some(raw[start..].trim())
}

pub fn num_after(s: &str, k: &str) -> Option<f64> {
    let i = s.find(k)?;
    s[i + k.len()..]
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect::<String>()
        .parse()
        .ok()
}

pub fn int_after(s: &str, k: &str) -> Option<u32> {
    let i = s.find(k)?;
    s[i + k.len()..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect::<String>()
        .parse()
        .ok()
}

/// Extract (name, pid, rate MB/s) from the per-app alert raw string:
///   "WRITE scope=app source=etw ... culprit=procName(pid)=X.XMB/s"
/// Returns None fields when not a per-app alert.
pub fn parse_culprit(raw: &str) -> (Option<String>, Option<u32>, Option<f64>) {
    if alert_scope(raw) != AlertScope::App {
        return (None, None, None);
    }
    let seg = match value_to_end(raw, CULPRIT_KEY) {
        Some(seg) => seg,
        // Legacy line: the confirmed process followed a Chinese marker and ran
        // until the aggregate totals started.
        None => {
            let start = raw
                .find(LEGACY_CULPRIT_MARKER)
                .map(|i| i + LEGACY_CULPRIT_MARKER.len())
                .unwrap_or_else(|| raw.find(' ').map(|i| i + 1).unwrap_or(0));
            let tail = &raw[start..];
            let end = tail
                .find(" physical_w=")
                .or_else(|| tail.find(" 全盘"))
                .or_else(|| tail.find(" dur="))
                .unwrap_or(tail.len());
            tail[..end].trim()
        }
    };
    if seg.is_empty() {
        return (None, None, None);
    }
    // seg = "procName(pid)=X.X MB/s" or "procName=X.X MB/s" (no pid available)
    let rate = seg.find('=').and_then(|eq| {
        let tail = &seg[eq + 1..];
        tail.chars()
            .take_while(|c| c.is_ascii_digit() || *c == '.' || *c == '-')
            .collect::<String>()
            .parse::<f64>()
            .ok()
    });
    let (name, pid) = if let Some(p) = seg.find('(') {
        let n = seg[..p].to_string();
        let pid_s = &seg[p + 1..];
        let pid = pid_s
            .chars()
            .take_while(|c| c.is_ascii_digit())
            .collect::<String>()
            .parse::<u32>()
            .ok();
        (Some(n), pid)
    } else if let Some(eq) = seg.find('=') {
        (Some(seg[..eq].to_string()), None)
    } else {
        (Some(seg.to_string()), None)
    };
    (name, pid, rate)
}

#[cfg(test)]
mod tests {
    use super::{alert_event_id, alert_title, human_alert, parse_culprit};
    use disk_watch_core::i18n::{self, Lang};

    /// One current-format app alert, as the daemon emits it.
    const APP_WRITE: &str = "WRITE scope=app source=etw event=s-1 physical_w=14.0MB/s physical_r=0.1MB/s iops=250 dur=3s culprit=msedge.exe(4321)=12.3MB/s";

    #[test]
    fn app_write_alert_uses_app_title_and_clean_process_name() {
        assert_eq!(
            parse_culprit(APP_WRITE),
            (Some("msedge.exe".into()), Some(4321), Some(12.3))
        );
        let (head, detail) = i18n::with_lang(Lang::Zh, || {
            assert_eq!(alert_title(APP_WRITE), "单应用高频写盘");
            human_alert(APP_WRITE)
        });
        assert!(head.contains("msedge.exe(4321)"));
        assert!(detail.contains("msedge.exe(4321)"));
        assert!(!detail.contains("全盘"));
        assert!(!head.contains("source="));
        assert!(!detail.contains("source="));
    }

    #[test]
    fn app_write_alert_renders_in_english() {
        let (head, detail) = i18n::with_lang(Lang::En, || {
            assert_eq!(alert_title(APP_WRITE), "App writing hard");
            human_alert(APP_WRITE)
        });
        assert_eq!(head, "Write · msedge.exe(4321)=12.3 MB/s · sustained 3s");
        assert_eq!(detail, "msedge.exe(4321)=12.3 MB/s");
    }

    #[test]
    fn disk_alert_lists_candidate_processes_as_detail() {
        let raw = "READ scope=disk source=pdh-suspect event=s-2 physical_w=1.0MB/s physical_r=90.0MB/s iops=40 dur=5s top=rg.exe(12)=60.0MB/s, node.exe(34)=25.0MB/s";
        assert_eq!(parse_culprit(raw), (None, None, None));
        let (head, detail) = i18n::with_lang(Lang::En, || human_alert(raw));
        assert!(head.starts_with("Read · disk write 1.0 MB/s · disk read 90.0 MB/s"));
        assert_eq!(detail, "rg.exe(12)=60.0MB/s\nnode.exe(34)=25.0MB/s");
    }

    #[test]
    fn legacy_chinese_marker_still_parses() {
        let raw = "WRITE scope=app source=etw ETW确认 msedge.exe(4321)=12.3MB/s（持续期均值） physical_w=14.0MB/s physical_r=0.1MB/s iops=250 dur=3s";
        assert_eq!(
            parse_culprit(raw),
            (Some("msedge.exe".into()), Some(4321), Some(12.3))
        );
    }

    #[test]
    fn aggregate_write_alert_uses_disk_title_and_has_no_culprit() {
        let raw = "WRITE scope=disk source=etw-observed event=s-3 physical_w=14.0MB/s physical_r=0.1MB/s iops=250 dur=3s top=msedge.exe(4321)=12.3MB/s";

        i18n::with_lang(Lang::Zh, || {
            assert_eq!(alert_title(raw), "物理盘高频写入");
        });
        assert_eq!(parse_culprit(raw), (None, None, None));
    }

    #[test]
    fn old_etw_observed_write_alert_is_still_disk_scoped() {
        let raw = "WRITE source=etw-observed ETW观察来源: msedge.exe(4321)=12.3MB/s physical_w=14.0MB/s physical_r=0.1MB/s iops=250 dur=3s";

        i18n::with_lang(Lang::Zh, || {
            assert_eq!(alert_title(raw), "物理盘高频写入");
        });
        assert_eq!(parse_culprit(raw), (None, None, None));
    }

    #[test]
    fn event_id_is_ignored_by_human_alert_but_available_for_updates() {
        let raw = "WRITE scope=app source=etw event=session-1 dur=8s culprit=edge(42)=8.0MB/s";
        assert_eq!(alert_event_id(raw), Some("session-1"));
        let (head, detail) = i18n::with_lang(Lang::Zh, || human_alert(raw));
        assert!(!head.contains("event="));
        assert!(!detail.contains("event="));
        assert!(head.contains("持续 8s"));
    }
}
