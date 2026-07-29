use crate::config::Config;
use crate::sample::{DiskSnapshot, ProcessIo};
use crate::whitelist::Whitelist;
use chrono::{DateTime, Utc};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlertKind {
    Write,
    Read,
}

#[derive(Debug, Clone)]
pub struct TickOutcome {
    pub kind: AlertKind,
    pub avg_write_bps: f64,
    pub avg_read_bps: f64,
    pub avg_write_iops: f64,
    /// Wall-clock seconds actually held when the alert fired (rounded).
    pub duration_sec: u32,
    pub tops: Vec<ProcessIo>,
    pub suppressed: bool,
}

#[derive(Debug)]
pub struct AlertState {
    first_write: Option<DateTime<Utc>>,
    first_read: Option<DateTime<Utc>>,
    last_write_alert: Option<DateTime<Utc>>,
    last_read_alert: Option<DateTime<Utc>>,
    write_window: Vec<DiskSnapshot>,
    read_window: Vec<DiskSnapshot>,
}

impl AlertState {
    pub fn new() -> Self {
        Self {
            first_write: None,
            first_read: None,
            last_write_alert: None,
            last_read_alert: None,
            write_window: Vec::new(),
            read_window: Vec::new(),
        }
    }

    pub fn on_tick(
        &mut self,
        cfg: &Config,
        snap: &DiskSnapshot,
        tops_write: &[ProcessIo],
        tops_read: &[ProcessIo],
        wl: &Whitelist,
    ) -> Vec<TickOutcome> {
        let mut out = Vec::new();
        let now = snap.ts;

        // Rolling average window ~ sustain period (in samples), min 2
        let sample_ms = cfg.sample_period_ms().max(200) as u32;
        let w_sustain = cfg.write_sustain_sec.max(1);
        let r_sustain = cfg.read_sustain_sec.max(1);
        let w_win = ((w_sustain * 1000) / sample_ms).max(2) as usize;
        let r_win = ((r_sustain * 1000) / sample_ms).max(2) as usize;

        // --- write ---
        self.write_window.push(snap.clone());
        while self.write_window.len() > w_win {
            self.write_window.remove(0);
        }
        let avg_w = mean(self.write_window.iter().map(|s| s.write_bps));
        let avg_i = mean(self.write_window.iter().map(|s| s.write_iops));
        let avg_r_for_w = mean(self.write_window.iter().map(|s| s.read_bps));

        let write_hot =
            avg_w > cfg.write_bytes_threshold as f64 || avg_i > cfg.write_iops_threshold;
        if write_hot {
            if self.first_write.is_none() {
                self.first_write = Some(now);
            }
            let held_ms = self
                .first_write
                .map(|t| (now - t).num_milliseconds().max(0) as u64)
                .unwrap_or(0);
            let cooled = self
                .last_write_alert
                .map(|t| (now - t).num_seconds() as u32 > cfg.cooldown_sec)
                .unwrap_or(true);

            // Wall-clock sustain (not sample-count): need full sustain_sec of continuous heat
            if held_ms >= u64::from(w_sustain) * 1000 && cooled {
                let non_wl: Vec<_> = tops_write
                    .iter()
                    .filter(|p| !wl.contains(&p.name) && p.write_bps >= 0.1 * 1024.0 * 1024.0)
                    .cloned()
                    .collect();
                let suppressed =
                    !tops_write.is_empty() && tops_write.iter().all(|p| wl.contains(&p.name));
                self.last_write_alert = Some(now);
                self.first_write = None; // require re-hold after alert
                // Real hold time (seconds, rounded); never invent ≥ sustain.
                let dur = ((held_ms + 500) / 1000).max(1) as u32;
                out.push(TickOutcome {
                    kind: AlertKind::Write,
                    avg_write_bps: avg_w,
                    avg_read_bps: avg_r_for_w,
                    avg_write_iops: avg_i,
                    duration_sec: dur,
                    tops: if suppressed {
                        tops_write.to_vec()
                    } else {
                        non_wl
                    },
                    suppressed,
                });
            }
        } else {
            self.first_write = None;
        }

        // --- read (scan) ---
        self.read_window.push(snap.clone());
        while self.read_window.len() > r_win {
            self.read_window.remove(0);
        }
        let avg_r = mean(self.read_window.iter().map(|s| s.read_bps));
        let avg_w2 = mean(self.read_window.iter().map(|s| s.write_bps));
        let ratio = avg_r / avg_w2.max(1.0);

        let read_hot = avg_r > cfg.read_bytes_threshold as f64 && ratio >= cfg.read_write_ratio;
        if read_hot {
            if self.first_read.is_none() {
                self.first_read = Some(now);
            }
            let held_ms = self
                .first_read
                .map(|t| (now - t).num_milliseconds().max(0) as u64)
                .unwrap_or(0);
            let cooled = self
                .last_read_alert
                .map(|t| (now - t).num_seconds() as u32 > cfg.cooldown_sec)
                .unwrap_or(true);

            if held_ms >= u64::from(r_sustain) * 1000 && cooled {
                let non_wl: Vec<_> = tops_read
                    .iter()
                    .filter(|p| !wl.contains(&p.name) && p.read_bps >= 0.1 * 1024.0 * 1024.0)
                    .cloned()
                    .collect();
                let suppressed =
                    !tops_read.is_empty() && tops_read.iter().all(|p| wl.contains(&p.name));
                self.last_read_alert = Some(now);
                self.first_read = None;
                let dur = ((held_ms + 500) / 1000).max(1) as u32;
                out.push(TickOutcome {
                    kind: AlertKind::Read,
                    avg_write_bps: avg_w2,
                    avg_read_bps: avg_r,
                    avg_write_iops: 0.0,
                    duration_sec: dur,
                    tops: if suppressed {
                        tops_read.to_vec()
                    } else {
                        non_wl
                    },
                    suppressed,
                });
            }
        } else {
            self.first_read = None;
        }

        out
    }
}

fn mean(iter: impl Iterator<Item = f64>) -> f64 {
    let v: Vec<f64> = iter.collect();
    if v.is_empty() {
        0.0
    } else {
        v.iter().sum::<f64>() / v.len() as f64
    }
}
