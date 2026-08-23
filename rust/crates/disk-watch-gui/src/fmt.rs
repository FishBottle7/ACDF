//! Number formatting shared across pages, so units read the same everywhere.

use disk_watch_core::tr;

/// Megabytes with a unit that steps up at 1 GB and loses decimals as the
/// magnitude grows — a dashboard should never show `1234.56 MB`.
pub fn fmt_mb(v: f64) -> String {
    if v >= 1024.0 {
        format!("{:.2} GB", v / 1024.0)
    } else if v >= 100.0 {
        format!("{v:.0} MB")
    } else if v >= 10.0 {
        format!("{v:.1} MB")
    } else {
        format!("{v:.2} MB")
    }
}

/// Bytes → MiB with two decimals; used for the guardian's logical counters.
pub fn fmt_mib(bytes: u64) -> String {
    format!("{:.2} MiB", bytes as f64 / 1_048_576.0)
}

/// Compact integer with thin thousands separators.
pub fn fmt_count(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// "12 秒前" / "5 分钟前" / "2 小时前", or "12s ago" / "5 min ago" / "2 h ago".
pub fn fmt_ago(secs: u64) -> String {
    if secs < 60 {
        tr!(format!("{secs} 秒前"), format!("{secs}s ago"))
    } else if secs < 3600 {
        tr!(
            format!("{} 分钟前", secs / 60),
            format!("{} min ago", secs / 60)
        )
    } else {
        tr!(
            format!("{} 小时前", secs / 3600),
            format!("{} h ago", secs / 3600)
        )
    }
}
