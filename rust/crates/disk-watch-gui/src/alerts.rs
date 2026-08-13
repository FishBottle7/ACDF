//! Alert string parsing. The daemon emits a machine-readable one-liner; the GUI
//! turns it into a headline plus a detail line and never shows the raw token
//! soup except on hover.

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
    if raw.contains("ETW确认 ")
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
        (AlertScope::App, true, _) => "单应用高频写盘",
        (AlertScope::App, _, true) => "单应用扫盘",
        (AlertScope::Disk, true, _) => "物理盘高频写入",
        (AlertScope::Disk, _, true) => "物理盘高频读取",
        _ => "ACDF 告警",
    }
}

/// Tone hint for the alert row's leading accent bar.
pub fn alert_is_write(raw: &str) -> bool {
    raw.contains("WRITE")
}

pub fn human_alert(raw: &str) -> (String, String) {
    let kind = if raw.contains("WRITE") {
        "写盘"
    } else if raw.contains("READ") {
        "扫盘"
    } else {
        "告警"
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
            parts.push(format!("全盘写 {x:.1} MB/s"));
        }
        if let Some(x) = r {
            parts.push(format!("全盘读 {x:.1} MB/s"));
        }
        if let Some(x) = iops {
            if x > 0.0 {
                parts.push(format!("IOPS {x:.0}"));
            }
        }
        parts.join(" · ")
    };
    if let Some(d) = dur {
        head = format!("{head} · 持续 {d}s");
    }
    let detail = if let Some(c) = &culprit {
        // An ETW app alert is intentionally app-scoped. Physical totals remain
        // in the diagnostic log, but mixing them into the UI makes the alert
        // look like an aggregate-disk threshold fired.
        c.clone()
    } else {
        raw.split("top=")
            .nth(1)
            .map(|s| {
                s.split(',')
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
///   "WRITE scope=app source=etw ETW确认 procName(pid)=X.XMB/s ..."
/// Returns None fields when not a per-app alert.
pub fn parse_culprit(raw: &str) -> (Option<String>, Option<u32>, Option<f64>) {
    if alert_scope(raw) != AlertScope::App {
        return (None, None, None);
    }
    let start = raw
        .find("ETW确认 ")
        .map(|i| i + "ETW确认 ".len())
        .unwrap_or_else(|| raw.find(' ').map(|i| i + 1).unwrap_or(0));
    let tail = &raw[start..];
    let end = tail
        .find(" physical_w=")
        .or_else(|| tail.find(" 全盘"))
        .or_else(|| tail.find(" dur="))
        .unwrap_or(tail.len());
    let seg = tail[..end].trim();
    if seg.is_empty() {
        return (None, None, None);
    }
    // seg = "procName(pid)=X.X MB/s（持续期均值）" or "procName=X.X MB/s（...）" (legacy)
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
    use super::{alert_title, human_alert, parse_culprit};

    #[test]
    fn app_write_alert_uses_app_title_and_clean_process_name() {
        let raw = "WRITE scope=app source=etw ETW确认 msedge.exe(4321)=12.3MB/s（持续期均值） physical_w=14.0MB/s physical_r=0.1MB/s iops=250 dur=3s";

        assert_eq!(alert_title(raw), "单应用高频写盘");
        assert_eq!(
            parse_culprit(raw),
            (Some("msedge.exe".into()), Some(4321), Some(12.3))
        );
        let (head, detail) = human_alert(raw);
        assert!(head.contains("msedge.exe(4321)"));
        assert!(detail.contains("msedge.exe(4321)"));
        assert!(!detail.contains("全盘"));
        assert!(!head.contains("source="));
        assert!(!detail.contains("source="));
    }

    #[test]
    fn aggregate_write_alert_uses_disk_title_and_has_no_culprit() {
        let raw = "WRITE scope=disk source=etw-observed ETW观察来源: msedge.exe(4321)=12.3MB/s physical_w=14.0MB/s physical_r=0.1MB/s iops=250 dur=3s";

        assert_eq!(alert_title(raw), "物理盘高频写入");
        assert_eq!(parse_culprit(raw), (None, None, None));
    }

    #[test]
    fn old_etw_observed_write_alert_is_still_disk_scoped() {
        let raw = "WRITE source=etw-observed ETW观察来源: msedge.exe(4321)=12.3MB/s physical_w=14.0MB/s physical_r=0.1MB/s iops=250 dur=3s";

        assert_eq!(alert_title(raw), "物理盘高频写入");
        assert_eq!(parse_culprit(raw), (None, None, None));
    }
}
