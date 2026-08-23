use crate::config::Config;
use crate::sample::{DiskSnapshot, ProcessIo};
use crate::whitelist::Whitelist;
use chrono::{DateTime, Utc};
use std::collections::{HashMap, VecDeque};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlertKind {
    Write,
    Read,
}

/// One alert outcome. `culprit` is set only for an ETW-confirmed process alert.
#[derive(Debug, Clone)]
pub struct TickOutcome {
    pub kind: AlertKind,
    pub avg_write_bps: f64,
    pub avg_read_bps: f64,
    pub avg_write_iops: f64,
    /// Wall-clock seconds actually held when the alert fired (rounded).
    pub duration_sec: u32,
    /// Start of this uninterrupted above-threshold episode. It stays stable
    /// while `duration_sec` continues to grow after the initial notification.
    pub started_at: DateTime<Utc>,
    /// True only for the first outcome of an episode. Later outcomes update the
    /// recent-alert duration without incrementing counters or notifying again.
    pub is_new: bool,
    pub tops: Vec<ProcessIo>,
    pub suppressed: bool,
    /// Per-app offender that triggered this alert, if any.
    pub culprit: Option<(String, u32)>,
}

#[derive(Debug, Clone)]
struct ProcTrack {
    first_hot: Option<DateTime<Utc>>,
    alerted: bool,
    last_duration_sec: u32,
    rate_window: VecDeque<f64>,
}

impl ProcTrack {
    fn new(cap: usize) -> Self {
        let mut q = VecDeque::with_capacity(cap + 1);
        q.resize(cap.max(2), 0.0);
        Self {
            first_hot: None,
            alerted: false,
            last_duration_sec: 0,
            rate_window: q,
        }
    }

    fn start_if_needed(&mut self, now: DateTime<Utc>) {
        if self.first_hot.is_none() {
            self.first_hot = Some(now);
            self.alerted = false;
            self.last_duration_sec = 0;
        }
    }

    fn reset_episode(&mut self) {
        self.first_hot = None;
        self.alerted = false;
        self.last_duration_sec = 0;
    }

    fn duration_sec(&mut self, held_ms: u64) -> u32 {
        let rounded = ((held_ms + 500) / 1000).max(1).min(u64::from(u32::MAX)) as u32;
        self.last_duration_sec = self.last_duration_sec.max(rounded);
        self.last_duration_sec
    }
}

#[derive(Debug)]
pub struct AlertState {
    // Full-disk aggregate (legacy) state
    first_write: Option<DateTime<Utc>>,
    first_read: Option<DateTime<Utc>>,
    last_write_alert: Option<DateTime<Utc>>,
    last_read_alert: Option<DateTime<Utc>>,
    write_window: Vec<DiskSnapshot>,
    read_window: Vec<DiskSnapshot>,
    // ETW process identity must include PID; Edge/WebView commonly have many instances.
    proc_write: HashMap<(String, u32), ProcTrack>,
    proc_read: HashMap<(String, u32), ProcTrack>,
    last_proc_write_alert: Option<DateTime<Utc>>,
    last_proc_read_alert: Option<DateTime<Utc>>,
    write_alerted: bool,
    read_alerted: bool,
    write_suppressed: bool,
    read_suppressed: bool,
    write_duration_sec: u32,
    read_duration_sec: u32,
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
            proc_write: HashMap::new(),
            proc_read: HashMap::new(),
            last_proc_write_alert: None,
            last_proc_read_alert: None,
            write_alerted: false,
            read_alerted: false,
            write_suppressed: false,
            read_suppressed: false,
            write_duration_sec: 0,
            read_duration_sec: 0,
        }
    }

    pub fn on_tick(
        &mut self,
        cfg: &Config,
        snap: &DiskSnapshot,
        tops_write: &[ProcessIo],
        tops_read: &[ProcessIo],
        wl: &Whitelist,
        process_io_exact: bool,
    ) -> Vec<TickOutcome> {
        let mut out = Vec::new();
        let now = snap.ts;

        let sample_ms = cfg.sample_period_ms().max(200) as u32;
        let w_sustain = cfg.write_sustain_sec.max(1);
        let r_sustain = cfg.read_sustain_sec.max(1);
        let w_win = ((w_sustain * 1000) / sample_ms).max(2) as usize;
        let r_win = ((r_sustain * 1000) / sample_ms).max(2) as usize;

        // Per-process alerts require kernel DiskIO bytes. PDH Process IO also
        // contains cached/network/device activity and is only a suspect list.
        if process_io_exact {
            let aw_thr = cfg.app_write_bytes_threshold as f64;
            let mut seen_w = std::collections::HashSet::new();
            for p in tops_write {
                if p.pid <= 4 || wl.contains(&p.name) {
                    continue;
                }
                let key = (p.name.clone(), p.pid);
                seen_w.insert(key.clone());
                let hot = p.write_bps > aw_thr;
                let t = self
                    .proc_write
                    .entry(key.clone())
                    .or_insert_with(|| ProcTrack::new(w_win));
                // push current rate into window (cap length)
                t.rate_window.push_back(p.write_bps);
                while t.rate_window.len() > w_win.max(2) {
                    t.rate_window.pop_front();
                }
                if hot {
                    t.start_if_needed(now);
                    let started_at = t.first_hot.unwrap_or(now);
                    let held_ms = t
                        .first_hot
                        .map(|t0| (now - t0).num_milliseconds().max(0) as u64)
                        .unwrap_or(0);
                    if held_ms >= u64::from(w_sustain) * 1000 {
                        // The UI exposes one cooldown per alert kind, so a
                        // burst of different processes must not bypass it.
                        let cooled = self
                            .last_proc_write_alert
                            .map(|t| cooldown_elapsed(now, t, cfg.cooldown_sec))
                            .unwrap_or(true);
                        if t.alerted || cooled {
                            let is_new = !t.alerted;
                            let avg_w = mean(t.rate_window.iter().copied());
                            if is_new {
                                self.last_proc_write_alert = Some(now);
                                t.alerted = true;
                            }
                            let dur = t.duration_sec(held_ms);
                            out.push(TickOutcome {
                                kind: AlertKind::Write,
                                avg_write_bps: snap.write_bps,
                                avg_read_bps: snap.read_bps,
                                avg_write_iops: snap.write_iops,
                                duration_sec: dur,
                                started_at,
                                is_new,
                                tops: vec![ProcessIo {
                                    name: p.name.clone(),
                                    pid: p.pid,
                                    write_bps: avg_w,
                                    read_bps: 0.0,
                                }],
                                suppressed: false,
                                culprit: Some((p.name.clone(), p.pid)),
                            });
                        }
                    }
                } else {
                    t.reset_episode();
                }
            }
            self.proc_write.retain(|key, _| seen_w.contains(key));

            let ar_thr = cfg.app_read_bytes_threshold as f64;
            let ar_ratio = cfg.app_read_write_ratio.max(0.0);
            let mut seen_r = std::collections::HashSet::new();
            for p in tops_read {
                if p.pid <= 4 || wl.contains(&p.name) {
                    continue;
                }
                let key = (p.name.clone(), p.pid);
                seen_r.insert(key.clone());
                // ratio = read / write; if write tiny, treat ratio as high
                let ratio = p.read_bps / p.write_bps.max(1.0);
                let hot = p.read_bps > ar_thr && ratio >= ar_ratio;
                let t = self
                    .proc_read
                    .entry(key.clone())
                    .or_insert_with(|| ProcTrack::new(r_win));
                t.rate_window.push_back(p.read_bps);
                while t.rate_window.len() > r_win.max(2) {
                    t.rate_window.pop_front();
                }
                if hot {
                    t.start_if_needed(now);
                    let started_at = t.first_hot.unwrap_or(now);
                    let held_ms = t
                        .first_hot
                        .map(|t0| (now - t0).num_milliseconds().max(0) as u64)
                        .unwrap_or(0);
                    if held_ms >= u64::from(r_sustain) * 1000 {
                        let cooled = self
                            .last_proc_read_alert
                            .map(|t| cooldown_elapsed(now, t, cfg.cooldown_sec))
                            .unwrap_or(true);
                        if t.alerted || cooled {
                            let is_new = !t.alerted;
                            let avg_r = mean(t.rate_window.iter().copied());
                            if is_new {
                                self.last_proc_read_alert = Some(now);
                                t.alerted = true;
                            }
                            let dur = t.duration_sec(held_ms);
                            out.push(TickOutcome {
                                kind: AlertKind::Read,
                                avg_write_bps: snap.write_bps,
                                avg_read_bps: snap.read_bps,
                                avg_write_iops: snap.write_iops,
                                duration_sec: dur,
                                started_at,
                                is_new,
                                tops: vec![ProcessIo {
                                    name: p.name.clone(),
                                    pid: p.pid,
                                    write_bps: 0.0,
                                    read_bps: avg_r,
                                }],
                                suppressed: false,
                                culprit: Some((p.name.clone(), p.pid)),
                            });
                        }
                    }
                } else {
                    t.reset_episode();
                }
            }
            self.proc_read.retain(|key, _| seen_r.contains(key));
        } else {
            self.proc_write.clear();
            self.proc_read.clear();
        }

        let app_write_fired = out
            .iter()
            .any(|o| o.kind == AlertKind::Write && o.culprit.is_some());
        let app_read_fired = out
            .iter()
            .any(|o| o.kind == AlertKind::Read && o.culprit.is_some());

        // The aggregate write alarm is optional; ETW per-app alarms above are independent.
        if cfg.full_disk_write_alert {
            self.write_window.push(snap.clone());
        } else {
            self.write_window.clear();
            self.first_write = None;
            self.last_write_alert = None;
            self.write_alerted = false;
            self.write_suppressed = false;
            self.write_duration_sec = 0;
        }
        while self.write_window.len() > w_win {
            self.write_window.remove(0);
        }
        let avg_w = mean(self.write_window.iter().map(|s| s.write_bps));
        let avg_i = mean(self.write_window.iter().map(|s| s.write_iops));
        let avg_r_for_w = mean(self.write_window.iter().map(|s| s.read_bps));

        let write_hot = cfg.full_disk_write_alert
            && (avg_w > cfg.write_bytes_threshold as f64 || avg_i > cfg.write_iops_threshold);
        if write_hot {
            if self.first_write.is_none() {
                self.first_write = Some(now);
                self.write_alerted = false;
                self.write_suppressed = false;
                self.write_duration_sec = 0;
            }
            let started_at = self.first_write.unwrap_or(now);
            let held_ms = self
                .first_write
                .map(|t| (now - t).num_milliseconds().max(0) as u64)
                .unwrap_or(0);
            let cooled = self
                .last_write_alert
                .map(|t| cooldown_elapsed(now, t, cfg.cooldown_sec))
                .unwrap_or(true);

            if held_ms >= u64::from(w_sustain) * 1000 && (self.write_alerted || cooled) {
                let is_new = !self.write_alerted;
                if is_new {
                    let suppressed = (!tops_write.is_empty()
                        && tops_write.iter().all(|p| wl.contains(&p.name)))
                        || app_write_fired;
                    self.last_write_alert = Some(now);
                    self.write_alerted = true;
                    self.write_suppressed = suppressed;
                }
                let non_wl: Vec<_> = tops_write
                    .iter()
                    .filter(|p| !wl.contains(&p.name) && p.write_bps >= 0.1 * 1024.0 * 1024.0)
                    .cloned()
                    .collect();
                let rounded = ((held_ms + 500) / 1000).max(1).min(u64::from(u32::MAX)) as u32;
                self.write_duration_sec = self.write_duration_sec.max(rounded);
                out.push(TickOutcome {
                    kind: AlertKind::Write,
                    avg_write_bps: avg_w,
                    avg_read_bps: avg_r_for_w,
                    avg_write_iops: avg_i,
                    duration_sec: self.write_duration_sec,
                    started_at,
                    is_new,
                    tops: if !tops_write.is_empty()
                        && tops_write.iter().all(|p| wl.contains(&p.name))
                    {
                        tops_write.to_vec()
                    } else {
                        non_wl
                    },
                    suppressed: self.write_suppressed,
                    culprit: None,
                });
            }
        } else {
            self.first_write = None;
            self.write_alerted = false;
            self.write_suppressed = false;
            self.write_duration_sec = 0;
        }

        // Aggregate read alarms are optional. ETW per-app read alarms above
        // remain active when this is disabled.
        if cfg.full_disk_read_alert {
            self.read_window.push(snap.clone());
        } else {
            self.read_window.clear();
            self.first_read = None;
            self.last_read_alert = None;
            self.read_alerted = false;
            self.read_suppressed = false;
            self.read_duration_sec = 0;
        }
        while self.read_window.len() > r_win {
            self.read_window.remove(0);
        }
        let avg_r = mean(self.read_window.iter().map(|s| s.read_bps));
        let avg_w2 = mean(self.read_window.iter().map(|s| s.write_bps));
        let ratio = avg_r / avg_w2.max(1.0);

        let read_hot = cfg.full_disk_read_alert
            && avg_r > cfg.read_bytes_threshold as f64
            && ratio >= cfg.read_write_ratio;
        if read_hot {
            if self.first_read.is_none() {
                self.first_read = Some(now);
                self.read_alerted = false;
                self.read_suppressed = false;
                self.read_duration_sec = 0;
            }
            let started_at = self.first_read.unwrap_or(now);
            let held_ms = self
                .first_read
                .map(|t| (now - t).num_milliseconds().max(0) as u64)
                .unwrap_or(0);
            let cooled = self
                .last_read_alert
                .map(|t| cooldown_elapsed(now, t, cfg.cooldown_sec))
                .unwrap_or(true);

            if held_ms >= u64::from(r_sustain) * 1000 && (self.read_alerted || cooled) {
                let is_new = !self.read_alerted;
                if is_new {
                    let suppressed = (!tops_read.is_empty()
                        && tops_read.iter().all(|p| wl.contains(&p.name)))
                        || app_read_fired;
                    self.last_read_alert = Some(now);
                    self.read_alerted = true;
                    self.read_suppressed = suppressed;
                }
                let non_wl: Vec<_> = tops_read
                    .iter()
                    .filter(|p| !wl.contains(&p.name) && p.read_bps >= 0.1 * 1024.0 * 1024.0)
                    .cloned()
                    .collect();
                let rounded = ((held_ms + 500) / 1000).max(1).min(u64::from(u32::MAX)) as u32;
                self.read_duration_sec = self.read_duration_sec.max(rounded);
                out.push(TickOutcome {
                    kind: AlertKind::Read,
                    avg_write_bps: avg_w2,
                    avg_read_bps: avg_r,
                    avg_write_iops: 0.0,
                    duration_sec: self.read_duration_sec,
                    started_at,
                    is_new,
                    tops: if !tops_read.is_empty() && tops_read.iter().all(|p| wl.contains(&p.name))
                    {
                        tops_read.to_vec()
                    } else {
                        non_wl
                    },
                    suppressed: self.read_suppressed,
                    culprit: None,
                });
            }
        } else {
            self.first_read = None;
            self.read_alerted = false;
            self.read_suppressed = false;
            self.read_duration_sec = 0;
        }

        out
    }
}

fn cooldown_elapsed(now: DateTime<Utc>, last: DateTime<Utc>, cooldown_sec: u32) -> bool {
    (now - last).num_seconds().max(0) as u64 > u64::from(cooldown_sec)
}

fn mean(iter: impl Iterator<Item = f64>) -> f64 {
    let v: Vec<f64> = iter.collect();
    if v.is_empty() {
        0.0
    } else {
        v.iter().sum::<f64>() / v.len() as f64
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot(second: i64, write_bps: f64) -> DiskSnapshot {
        DiskSnapshot {
            ts: DateTime::<Utc>::from_timestamp(second, 0).unwrap(),
            write_bps,
            write_iops: 0.0,
            read_bps: 0.0,
        }
    }

    fn writer(write_bps: f64) -> ProcessIo {
        ProcessIo {
            name: "edge".into(),
            pid: 42,
            write_bps,
            read_bps: 0.0,
        }
    }

    fn reader(read_bps: f64) -> ProcessIo {
        ProcessIo {
            name: "indexer".into(),
            pid: 43,
            write_bps: 0.0,
            read_bps,
        }
    }

    fn read_snapshot(second: i64, read_bps: f64) -> DiskSnapshot {
        DiskSnapshot {
            ts: DateTime::<Utc>::from_timestamp(second, 0).unwrap(),
            write_bps: 0.0,
            write_iops: 0.0,
            read_bps,
        }
    }

    fn quiet_disk_config() -> Config {
        Config {
            write_bytes_threshold: u64::MAX,
            write_iops_threshold: f64::MAX,
            write_sustain_sec: 1,
            app_write_bytes_threshold: 1024 * 1024,
            cooldown_sec: 0,
            ..Config::default()
        }
    }

    #[test]
    fn logical_process_io_cannot_alert_without_etw() {
        let cfg = quiet_disk_config();
        let mut state = AlertState::new();
        let process = writer(100.0 * 1024.0 * 1024.0);
        let wl = Whitelist::default();

        assert!(state
            .on_tick(&cfg, &snapshot(0, 0.0), &[process.clone()], &[], &wl, false)
            .is_empty());
        assert!(state
            .on_tick(&cfg, &snapshot(2, 0.0), &[process], &[], &wl, false)
            .is_empty());
    }

    #[test]
    fn etw_process_io_can_alert_and_keeps_physical_rate_separate() {
        let cfg = quiet_disk_config();
        let mut state = AlertState::new();
        let process = writer(10.0 * 1024.0 * 1024.0);
        let wl = Whitelist::default();

        state.on_tick(
            &cfg,
            &snapshot(0, 0.5 * 1024.0 * 1024.0),
            &[process.clone()],
            &[],
            &wl,
            true,
        );
        let outcomes = state.on_tick(
            &cfg,
            &snapshot(2, 0.5 * 1024.0 * 1024.0),
            &[process],
            &[],
            &wl,
            true,
        );

        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].culprit.as_ref().unwrap().0, "edge");
        assert_eq!(outcomes[0].avg_write_bps, 0.5 * 1024.0 * 1024.0);
        assert!(outcomes[0].tops[0].write_bps > outcomes[0].avg_write_bps);
    }

    #[test]
    fn app_alert_duration_continues_without_realerting() {
        let cfg = quiet_disk_config();
        let mut state = AlertState::new();
        let process = writer(10.0 * 1024.0 * 1024.0);
        let wl = Whitelist::default();

        assert!(state
            .on_tick(&cfg, &snapshot(0, 0.0), &[process.clone()], &[], &wl, true)
            .is_empty());
        let first = state.on_tick(&cfg, &snapshot(2, 0.0), &[process.clone()], &[], &wl, true);
        assert_eq!(first.len(), 1);
        assert!(first[0].is_new);
        assert_eq!(first[0].duration_sec, 2);

        let update = state.on_tick(&cfg, &snapshot(5, 0.0), &[process], &[], &wl, true);
        assert_eq!(update.len(), 1);
        assert!(!update[0].is_new);
        assert_eq!(update[0].duration_sec, 5);
        assert_eq!(update[0].started_at, first[0].started_at);
    }

    #[test]
    fn app_alert_survives_a_transient_sampler_gap_without_realerting() {
        let mut cfg = quiet_disk_config();
        cfg.app_write_bytes_threshold = 1024;
        cfg.write_sustain_sec = 2;
        let wl = Whitelist::default();
        let process = ProcessIo {
            name: "writer".into(),
            pid: 42,
            write_bps: 4096.0,
            read_bps: 0.0,
        };
        let mut state = AlertState::new();

        state.on_tick(&cfg, &snapshot(0, 0.0), &[process.clone()], &[], &wl, true);
        let first = state.on_tick(&cfg, &snapshot(2, 0.0), &[process.clone()], &[], &wl, true);
        let update = state.on_tick(&cfg, &snapshot(7, 0.0), &[process], &[], &wl, true);

        assert!(first[0].is_new);
        assert!(!update[0].is_new);
        assert_eq!(update[0].started_at, first[0].started_at);
        assert_eq!(update[0].duration_sec, 7);
    }

    #[test]
    fn etw_sustain_does_not_cross_same_name_processes() {
        let cfg = quiet_disk_config();
        let mut state = AlertState::new();
        let first = writer(10.0 * 1024.0 * 1024.0);
        let mut second = first.clone();
        second.pid = 43;
        let wl = Whitelist::default();

        state.on_tick(&cfg, &snapshot(0, 0.0), &[first], &[], &wl, true);
        let outcomes = state.on_tick(&cfg, &snapshot(2, 0.0), &[second], &[], &wl, true);

        assert!(outcomes.is_empty());
    }

    #[test]
    fn app_write_cooldown_cannot_be_bypassed_by_another_process() {
        let mut cfg = quiet_disk_config();
        cfg.cooldown_sec = 60;
        let mut state = AlertState::new();
        let first = writer(10.0 * 1024.0 * 1024.0);
        let mut second = first.clone();
        second.name = "worker".into();
        second.pid = 43;
        let wl = Whitelist::default();

        state.on_tick(&cfg, &snapshot(0, 0.0), &[first.clone()], &[], &wl, true);
        assert_eq!(
            state
                .on_tick(&cfg, &snapshot(2, 0.0), &[first], &[], &wl, true)
                .len(),
            1
        );
        state.on_tick(&cfg, &snapshot(3, 0.0), &[second.clone()], &[], &wl, true);
        assert!(state
            .on_tick(&cfg, &snapshot(5, 0.0), &[second], &[], &wl, true)
            .is_empty());
    }

    #[test]
    fn etw_system_io_does_not_raise_app_alert() {
        let cfg = quiet_disk_config();
        let mut state = AlertState::new();
        let mut system = writer(10.0 * 1024.0 * 1024.0);
        system.name = "System".into();
        system.pid = 4;
        let wl = Whitelist::default();

        state.on_tick(&cfg, &snapshot(0, 0.0), &[system.clone()], &[], &wl, true);
        let outcomes = state.on_tick(&cfg, &snapshot(2, 0.0), &[system], &[], &wl, true);

        assert!(outcomes.is_empty());
    }

    #[test]
    fn physical_disk_alert_still_fires_without_etw() {
        let mut cfg = quiet_disk_config();
        cfg.full_disk_write_alert = true;
        cfg.write_bytes_threshold = 1024 * 1024;
        let mut state = AlertState::new();
        let process = writer(2.0 * 1024.0 * 1024.0);
        let wl = Whitelist::default();

        state.on_tick(
            &cfg,
            &snapshot(0, 10.0 * 1024.0 * 1024.0),
            &[process.clone()],
            &[],
            &wl,
            false,
        );
        let outcomes = state.on_tick(
            &cfg,
            &snapshot(2, 10.0 * 1024.0 * 1024.0),
            &[process],
            &[],
            &wl,
            false,
        );

        assert_eq!(outcomes.len(), 1);
        assert!(outcomes[0].culprit.is_none());
        assert!(!outcomes[0].suppressed);
    }

    #[test]
    fn aggregate_alert_duration_continues_after_notification() {
        let mut cfg = quiet_disk_config();
        cfg.full_disk_write_alert = true;
        cfg.write_bytes_threshold = 1024 * 1024;
        let mut state = AlertState::new();
        let process = writer(2.0 * 1024.0 * 1024.0);
        let wl = Whitelist::default();

        state.on_tick(
            &cfg,
            &snapshot(0, 10.0 * 1024.0 * 1024.0),
            &[process.clone()],
            &[],
            &wl,
            false,
        );
        let first = state.on_tick(
            &cfg,
            &snapshot(2, 10.0 * 1024.0 * 1024.0),
            &[process.clone()],
            &[],
            &wl,
            false,
        );
        let update = state.on_tick(
            &cfg,
            &snapshot(5, 10.0 * 1024.0 * 1024.0),
            &[process],
            &[],
            &wl,
            false,
        );
        assert_eq!(first.len(), 1);
        assert!(first[0].is_new);
        assert_eq!(update.len(), 1);
        assert!(!update[0].is_new);
        assert_eq!(update[0].duration_sec, 5);
        assert_eq!(update[0].started_at, first[0].started_at);
    }

    #[test]
    fn physical_disk_write_alert_stays_off_when_disabled() {
        let mut cfg = quiet_disk_config();
        cfg.write_bytes_threshold = 1024 * 1024;
        let mut state = AlertState::new();
        let process = writer(2.0 * 1024.0 * 1024.0);
        let wl = Whitelist::default();

        state.on_tick(
            &cfg,
            &snapshot(0, 10.0 * 1024.0 * 1024.0),
            &[process.clone()],
            &[],
            &wl,
            false,
        );
        let outcomes = state.on_tick(
            &cfg,
            &snapshot(2, 10.0 * 1024.0 * 1024.0),
            &[process],
            &[],
            &wl,
            false,
        );

        assert!(outcomes.is_empty());
    }

    #[test]
    fn etw_read_alert_defaults_to_per_app_only() {
        let mut cfg = quiet_disk_config();
        cfg.read_sustain_sec = 1;
        cfg.read_bytes_threshold = 1024 * 1024;
        cfg.read_write_ratio = 1.0;
        cfg.app_read_bytes_threshold = 1024 * 1024;
        cfg.app_read_write_ratio = 1.0;
        let mut state = AlertState::new();
        let process = reader(10.0 * 1024.0 * 1024.0);
        let wl = Whitelist::default();

        state.on_tick(
            &cfg,
            &read_snapshot(0, 100.0 * 1024.0 * 1024.0),
            &[],
            &[process.clone()],
            &wl,
            true,
        );
        let outcomes = state.on_tick(
            &cfg,
            &read_snapshot(2, 100.0 * 1024.0 * 1024.0),
            &[],
            &[process],
            &wl,
            true,
        );

        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].kind, AlertKind::Read);
        assert_eq!(outcomes[0].culprit.as_ref().unwrap().0, "indexer");
    }

    #[test]
    fn aggregate_read_cannot_alert_when_each_app_is_below_app_threshold() {
        let mut cfg = quiet_disk_config();
        cfg.full_disk_read_alert = false;
        cfg.read_sustain_sec = 1;
        cfg.read_bytes_threshold = 1024 * 1024;
        cfg.app_read_bytes_threshold = 20 * 1024 * 1024;
        cfg.app_read_write_ratio = 1.0;
        let mut state = AlertState::new();
        let mut first = reader(12.0 * 1024.0 * 1024.0);
        first.name = "first".into();
        let mut second = reader(12.0 * 1024.0 * 1024.0);
        second.name = "second".into();
        second.pid = 44;
        let processes = vec![first, second];
        let wl = Whitelist::default();

        for second in [0, 2, 4] {
            let outcomes = state.on_tick(
                &cfg,
                &read_snapshot(second, 200.0 * 1024.0 * 1024.0),
                &[],
                &processes,
                &wl,
                true,
            );
            assert!(outcomes.is_empty());
        }
    }

    #[test]
    fn app_read_must_itself_stay_above_app_threshold() {
        let mut cfg = quiet_disk_config();
        cfg.full_disk_read_alert = false;
        cfg.read_sustain_sec = 1;
        cfg.app_read_bytes_threshold = 20 * 1024 * 1024;
        cfg.app_read_write_ratio = 1.0;
        let mut state = AlertState::new();
        let wl = Whitelist::default();

        assert!(state
            .on_tick(
                &cfg,
                &read_snapshot(0, 200.0 * 1024.0 * 1024.0),
                &[],
                &[reader(19.0 * 1024.0 * 1024.0)],
                &wl,
                true,
            )
            .is_empty());
        assert!(state
            .on_tick(
                &cfg,
                &read_snapshot(2, 200.0 * 1024.0 * 1024.0),
                &[],
                &[reader(21.0 * 1024.0 * 1024.0)],
                &wl,
                true,
            )
            .is_empty());
        let outcomes = state.on_tick(
            &cfg,
            &read_snapshot(4, 200.0 * 1024.0 * 1024.0),
            &[],
            &[reader(21.0 * 1024.0 * 1024.0)],
            &wl,
            true,
        );
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].culprit.as_ref().unwrap().0, "indexer");
        assert!(outcomes[0].tops[0].read_bps > cfg.app_read_bytes_threshold as f64);
    }

    #[test]
    fn app_read_ratio_uses_that_apps_own_write_rate() {
        let mut cfg = quiet_disk_config();
        cfg.full_disk_read_alert = false;
        cfg.read_sustain_sec = 1;
        cfg.app_read_bytes_threshold = 20 * 1024 * 1024;
        cfg.app_read_write_ratio = 5.0;
        let process = ProcessIo {
            name: "indexer".into(),
            pid: 43,
            write_bps: 10.0 * 1024.0 * 1024.0,
            read_bps: 30.0 * 1024.0 * 1024.0,
        };
        let mut state = AlertState::new();
        let wl = Whitelist::default();

        for second in [0, 2, 4] {
            assert!(state
                .on_tick(
                    &cfg,
                    &read_snapshot(second, 100.0 * 1024.0 * 1024.0),
                    &[],
                    &[process.clone()],
                    &wl,
                    true,
                )
                .is_empty());
        }
    }

    #[test]
    fn physical_disk_read_alert_requires_its_switch() {
        let mut cfg = quiet_disk_config();
        cfg.read_sustain_sec = 1;
        cfg.read_bytes_threshold = 1024 * 1024;
        cfg.read_write_ratio = 1.0;
        let mut state = AlertState::new();
        let wl = Whitelist::default();

        state.on_tick(
            &cfg,
            &read_snapshot(0, 10.0 * 1024.0 * 1024.0),
            &[],
            &[],
            &wl,
            false,
        );
        assert!(state
            .on_tick(
                &cfg,
                &read_snapshot(2, 10.0 * 1024.0 * 1024.0),
                &[],
                &[],
                &wl,
                false,
            )
            .is_empty());

        cfg.full_disk_read_alert = true;
        state.on_tick(
            &cfg,
            &read_snapshot(3, 10.0 * 1024.0 * 1024.0),
            &[],
            &[],
            &wl,
            false,
        );
        let outcomes = state.on_tick(
            &cfg,
            &read_snapshot(5, 10.0 * 1024.0 * 1024.0),
            &[],
            &[],
            &wl,
            false,
        );
        assert_eq!(outcomes.len(), 1);
        assert_eq!(outcomes[0].kind, AlertKind::Read);
        assert!(outcomes[0].culprit.is_none());
    }

    #[test]
    fn clock_rollback_does_not_bypass_cooldown() {
        let last = DateTime::<Utc>::from_timestamp(100, 0).unwrap();
        let now = DateTime::<Utc>::from_timestamp(90, 0).unwrap();
        assert!(!cooldown_elapsed(now, last, 60));
    }
}
