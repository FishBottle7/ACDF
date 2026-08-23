//! Persistent process disk R/W totals (∫ rate · dt). Lightweight JSON.

use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::fs;
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::EtwProcessBytes;

const MAX_PROCS: usize = 40;
const SAVE_EVERY_SECS: u64 = 20;
const RECENT_BUCKET_SECS: i64 = 5 * 60;
const RECENT_RETENTION_SECS: i64 = 7 * 24 * 60 * 60;
const HISTORY_COMPACT_SECS: i64 = 24 * 60 * 60;
/// v1 = raw Process IO; v2 = forced physical attribution; v3 = capped estimate;
/// v4 = modern Kernel-Disk ETW attribution (clears mixed classic/fallback totals).
const SCHEMA: u32 = 4;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RankSnapshot {
    pub disk_w_mb: f64,
    pub disk_r_mb: f64,
    #[serde(default)]
    pub unattributed_w_mb: f64,
    #[serde(default)]
    pub unattributed_r_mb: f64,
    pub procs_w: Vec<RankEntry>,
    pub procs_r: Vec<RankEntry>,
    /// None means the lifetime total; Some is a rolling recent window.
    #[serde(default)]
    pub window_sec: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RankEntry {
    pub name: String,
    pub mb: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct RankFile {
    #[serde(default)]
    schema: u32,
    disk_w_mb: f64,
    disk_r_mb: f64,
    #[serde(default)]
    unattributed_w_mb: f64,
    #[serde(default)]
    unattributed_r_mb: f64,
    procs_w: HashMap<String, f64>,
    procs_r: HashMap<String, f64>,
    updated: Option<String>,
    /// The in-progress five-minute bucket is checkpointed with the cumulative
    /// totals. Completed buckets are append-only in rank-recent.jsonl.
    #[serde(default)]
    current_bucket: Option<RankBucket>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct RankBucket {
    start_unix: i64,
    disk_w_mb: f64,
    disk_r_mb: f64,
    unattributed_w_mb: f64,
    unattributed_r_mb: f64,
    procs_w: HashMap<String, f64>,
    procs_r: HashMap<String, f64>,
}

pub struct RankStore {
    path: PathBuf,
    recent_path: PathBuf,
    data: RankFile,
    recent: VecDeque<RankBucket>,
    last_t: Option<f64>,
    dirty: bool,
    last_save: Instant,
    last_history_compact_unix: i64,
    history_needs_rewrite: bool,
}

impl RankStore {
    pub fn path_for(data_dir: &Path) -> PathBuf {
        data_dir.join("rank.json")
    }

    pub fn recent_path_for(data_dir: &Path) -> PathBuf {
        data_dir.join("rank-recent.jsonl")
    }

    pub fn load(data_dir: &Path) -> Self {
        let path = Self::path_for(data_dir);
        let recent_path = Self::recent_path_for(data_dir);
        let mut data: RankFile = fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_default();
        // Drop pre-attribution totals — they cannot be repaired in place.
        let mut dirty = false;
        if data.schema != SCHEMA {
            data = RankFile {
                schema: SCHEMA,
                ..Default::default()
            };
            dirty = true;
        }
        let (recent, history_needs_rewrite) = load_recent(&recent_path);
        if let Some(current) = data.current_bucket.as_ref() {
            if recent
                .iter()
                .any(|bucket| bucket.start_unix == current.start_unix)
            {
                data.current_bucket = None;
                dirty = true;
            }
        }
        let mut s = Self {
            path,
            recent,
            recent_path,
            data,
            last_t: None,
            dirty,
            last_save: Instant::now(),
            last_history_compact_unix: unix_now(),
            history_needs_rewrite,
        };
        s.prune_recent(unix_now());
        if dirty || s.history_needs_rewrite {
            let _ = s.save();
        }
        s
    }

    pub fn snapshot(&self) -> RankSnapshot {
        RankSnapshot {
            disk_w_mb: self.data.disk_w_mb,
            disk_r_mb: self.data.disk_r_mb,
            unattributed_w_mb: self.data.unattributed_w_mb,
            unattributed_r_mb: self.data.unattributed_r_mb,
            procs_w: top_map(&self.data.procs_w, MAX_PROCS),
            procs_r: top_map(&self.data.procs_r, MAX_PROCS),
            window_sec: None,
        }
    }

    pub fn snapshot_recent(&self, window_sec: u64) -> RankSnapshot {
        let window_sec = window_sec.clamp(RECENT_BUCKET_SECS as u64, RECENT_RETENTION_SECS as u64);
        aggregate_recent(
            self.recent.iter().chain(self.data.current_bucket.iter()),
            window_sec,
            unix_now(),
        )
    }

    /// PDH fallback: cap attribution by both physical bytes and logical Process IO.
    pub fn on_sample(
        &mut self,
        t_unix: f64,
        disk_w_mb_s: f64,
        disk_r_mb_s: f64,
        writers: &[(String, f64)],
        readers: &[(String, f64)],
    ) {
        let dt = self
            .last_t
            .map(|prev| (t_unix - prev).clamp(0.0, 3.0))
            .unwrap_or(1.0);
        self.last_t = Some(t_unix);
        if dt <= 0.0 {
            return;
        }

        let disk_w = disk_w_mb_s.max(0.0) * dt;
        let disk_r = disk_r_mb_s.max(0.0) * dt;
        self.data.disk_w_mb += disk_w;
        self.data.disk_r_mb += disk_r;
        let attributed_w = attribute_disk_capped(&mut self.data.procs_w, writers, disk_w, dt);
        let attributed_r = attribute_disk_capped(&mut self.data.procs_r, readers, disk_r, dt);
        self.data.unattributed_w_mb += (disk_w - attributed_w).max(0.0);
        self.data.unattributed_r_mb += (disk_r - attributed_r).max(0.0);
        self.rotate_recent(t_unix as i64);
        if let Some(bucket) = self.data.current_bucket.as_mut() {
            bucket.disk_w_mb += disk_w;
            bucket.disk_r_mb += disk_r;
            let attributed_w = attribute_disk_capped(&mut bucket.procs_w, writers, disk_w, dt);
            let attributed_r = attribute_disk_capped(&mut bucket.procs_r, readers, disk_r, dt);
            bucket.unattributed_w_mb += (disk_w - attributed_w).max(0.0);
            bucket.unattributed_r_mb += (disk_r - attributed_r).max(0.0);
            trim_bucket(bucket);
        }
        self.mark_dirty_maybe_save();
    }

    /// ETW path: absolute bytes since last sample (already complete-IO totals).
    pub fn on_etw_bytes(
        &mut self,
        t_unix: f64,
        write_bytes: u64,
        read_bytes: u64,
        writers: &[EtwProcessBytes],
        readers: &[EtwProcessBytes],
    ) {
        self.last_t = Some(t_unix);
        let w_mb = write_bytes as f64 / (1024.0 * 1024.0);
        let r_mb = read_bytes as f64 / (1024.0 * 1024.0);
        self.data.disk_w_mb += w_mb;
        self.data.disk_r_mb += r_mb;
        let attributed_w = attribute_exact(&mut self.data.procs_w, writers, w_mb);
        let attributed_r = attribute_exact(&mut self.data.procs_r, readers, r_mb);
        self.data.unattributed_w_mb += (w_mb - attributed_w).max(0.0);
        self.data.unattributed_r_mb += (r_mb - attributed_r).max(0.0);
        self.rotate_recent(t_unix as i64);
        if let Some(bucket) = self.data.current_bucket.as_mut() {
            bucket.disk_w_mb += w_mb;
            bucket.disk_r_mb += r_mb;
            let attributed_w = attribute_exact(&mut bucket.procs_w, writers, w_mb);
            let attributed_r = attribute_exact(&mut bucket.procs_r, readers, r_mb);
            bucket.unattributed_w_mb += (w_mb - attributed_w).max(0.0);
            bucket.unattributed_r_mb += (r_mb - attributed_r).max(0.0);
            trim_bucket(bucket);
        }
        self.mark_dirty_maybe_save();
    }

    fn mark_dirty_maybe_save(&mut self) {
        self.dirty = true;
        self.trim_maps();
        if self.last_save.elapsed().as_secs() >= SAVE_EVERY_SECS {
            let _ = self.save();
        }
    }

    pub fn reset(&mut self) -> std::io::Result<()> {
        self.data = RankFile {
            schema: SCHEMA,
            ..Default::default()
        };
        self.last_t = None;
        self.recent.clear();
        match fs::remove_file(&self.recent_path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        self.dirty = true;
        self.save()
    }

    pub fn save(&mut self) -> std::io::Result<()> {
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        self.data.schema = SCHEMA;
        self.data.updated = Some(chrono::Local::now().to_rfc3339());
        let raw = serde_json::to_string_pretty(&self.data)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
        // Atomic-ish replace so a crash mid-write doesn't leave half JSON
        let tmp = self.path.with_extension("json.tmp");
        fs::write(&tmp, raw)?;
        fs::rename(&tmp, &self.path).or_else(|_| {
            fs::copy(&tmp, &self.path)?;
            fs::remove_file(&tmp)
        })?;
        if self.history_needs_rewrite {
            rewrite_recent(&self.recent_path, &self.recent)?;
            self.history_needs_rewrite = false;
        }
        self.dirty = false;
        self.last_save = Instant::now();
        Ok(())
    }

    pub fn flush_if_dirty(&mut self) {
        if self.dirty {
            let _ = self.save();
        }
    }

    fn trim_maps(&mut self) {
        self.data.unattributed_w_mb += trim_map(&mut self.data.procs_w, MAX_PROCS * 2);
        self.data.unattributed_r_mb += trim_map(&mut self.data.procs_r, MAX_PROCS * 2);
    }

    fn rotate_recent(&mut self, t_unix: i64) {
        let bucket_start = t_unix.div_euclid(RECENT_BUCKET_SECS) * RECENT_BUCKET_SECS;
        let current_start = self
            .data
            .current_bucket
            .as_ref()
            .map(|bucket| bucket.start_unix);
        match current_start {
            None => {
                self.data.current_bucket = Some(RankBucket {
                    start_unix: bucket_start,
                    ..Default::default()
                });
            }
            Some(start) if bucket_start > start => {
                if let Some(completed) = self.data.current_bucket.take() {
                    if append_recent(&self.recent_path, &completed).is_err() {
                        self.history_needs_rewrite = true;
                    }
                    self.recent.push_back(completed);
                }
                self.data.current_bucket = Some(RankBucket {
                    start_unix: bucket_start,
                    ..Default::default()
                });
                self.prune_recent(t_unix);
            }
            Some(_) => {}
        }
    }

    fn prune_recent(&mut self, now_unix: i64) {
        let cutoff = now_unix.saturating_sub(RECENT_RETENTION_SECS);
        let mut removed = false;
        while self
            .recent
            .front()
            .map(|bucket| bucket.start_unix + RECENT_BUCKET_SECS <= cutoff)
            .unwrap_or(false)
        {
            self.recent.pop_front();
            removed = true;
        }
        if removed
            && now_unix.saturating_sub(self.last_history_compact_unix) >= HISTORY_COMPACT_SECS
        {
            if rewrite_recent(&self.recent_path, &self.recent).is_ok() {
                self.last_history_compact_unix = now_unix;
                self.history_needs_rewrite = false;
            } else {
                self.history_needs_rewrite = true;
            }
        }
    }
}

fn unix_now() -> i64 {
    chrono::Utc::now().timestamp()
}

fn load_recent(path: &Path) -> (VecDeque<RankBucket>, bool) {
    let Ok(file) = fs::File::open(path) else {
        return (VecDeque::new(), false);
    };
    let now = unix_now();
    let cutoff = now.saturating_sub(RECENT_RETENTION_SECS);
    let mut by_start = std::collections::BTreeMap::new();
    let mut needs_rewrite = false;
    for line in std::io::BufReader::new(file).lines().map_while(Result::ok) {
        let Ok(bucket) = serde_json::from_str::<RankBucket>(&line) else {
            needs_rewrite = true;
            continue;
        };
        if bucket.start_unix + RECENT_BUCKET_SECS > cutoff
            && bucket.start_unix <= now + RECENT_BUCKET_SECS
        {
            if by_start.insert(bucket.start_unix, bucket).is_some() {
                needs_rewrite = true;
            }
        } else {
            needs_rewrite = true;
        }
    }
    (by_start.into_values().collect(), needs_rewrite)
}

fn append_recent(path: &Path, bucket: &RankBucket) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    serde_json::to_writer(&mut file, bucket)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    file.write_all(b"\n")?;
    file.flush()
}

fn rewrite_recent(path: &Path, buckets: &VecDeque<RankBucket>) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temp = path.with_extension("jsonl.tmp");
    let mut file = fs::File::create(&temp)?;
    for bucket in buckets {
        serde_json::to_writer(&mut file, bucket)
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
        file.write_all(b"\n")?;
    }
    file.sync_all()?;
    drop(file);
    fs::rename(&temp, path).or_else(|_| {
        fs::copy(&temp, path)?;
        fs::remove_file(&temp)
    })
}

fn trim_bucket(bucket: &mut RankBucket) {
    bucket.unattributed_w_mb += trim_map(&mut bucket.procs_w, MAX_PROCS * 2);
    bucket.unattributed_r_mb += trim_map(&mut bucket.procs_r, MAX_PROCS * 2);
}

fn aggregate_recent<'a>(
    buckets: impl Iterator<Item = &'a RankBucket>,
    window_sec: u64,
    now_unix: i64,
) -> RankSnapshot {
    let cutoff = now_unix.saturating_sub(window_sec.min(i64::MAX as u64) as i64);
    let mut disk_w_mb = 0.0;
    let mut disk_r_mb = 0.0;
    let mut unattributed_w_mb = 0.0;
    let mut unattributed_r_mb = 0.0;
    let mut procs_w = HashMap::new();
    let mut procs_r = HashMap::new();
    for bucket in buckets {
        if bucket.start_unix + RECENT_BUCKET_SECS <= cutoff || bucket.start_unix > now_unix {
            continue;
        }
        disk_w_mb += bucket.disk_w_mb;
        disk_r_mb += bucket.disk_r_mb;
        unattributed_w_mb += bucket.unattributed_w_mb;
        unattributed_r_mb += bucket.unattributed_r_mb;
        add_map(&mut procs_w, &bucket.procs_w);
        add_map(&mut procs_r, &bucket.procs_r);
    }
    RankSnapshot {
        disk_w_mb,
        disk_r_mb,
        unattributed_w_mb,
        unattributed_r_mb,
        procs_w: top_map(&procs_w, MAX_PROCS),
        procs_r: top_map(&procs_r, MAX_PROCS),
        window_sec: Some(window_sec),
    }
}

fn add_map(target: &mut HashMap<String, f64>, source: &HashMap<String, f64>) {
    for (name, value) in source {
        *target.entry(name.clone()).or_insert(0.0) += value;
    }
}

/// Attribute at most the observed Process IO. Unexplained physical bytes stay unattributed.
fn attribute_disk_capped(
    map: &mut HashMap<String, f64>,
    rates_mb_s: &[(String, f64)],
    disk_mb: f64,
    dt: f64,
) -> f64 {
    if disk_mb <= 0.0 || dt <= 0.0 {
        return 0.0;
    }
    let logical_mb: f64 = rates_mb_s
        .iter()
        .filter(|(name, rate)| !name.is_empty() && *rate > 0.0)
        .map(|(_, rate)| rate * dt)
        .sum();
    if logical_mb <= 0.0 {
        return 0.0;
    }

    let scale = (disk_mb / logical_mb).min(1.0);
    let mut attributed = 0.0;
    for (name, rate) in rates_mb_s {
        if name.is_empty() || *rate <= 0.0 {
            continue;
        }
        let mb = rate * dt * scale;
        *map.entry(name.clone()).or_insert(0.0) += mb;
        attributed += mb;
    }
    attributed.min(disk_mb)
}

/// ETW bytes are disk IO, but keep the total invariant if an event stream is incomplete.
fn attribute_exact(
    map: &mut HashMap<String, f64>,
    amounts: &[EtwProcessBytes],
    total_mb: f64,
) -> f64 {
    if total_mb <= 0.0 {
        return 0.0;
    }
    let raw_mb: f64 = amounts
        .iter()
        .filter(|process| !process.name.is_empty() && process.bytes > 0)
        .map(|process| process.bytes as f64 / (1024.0 * 1024.0))
        .sum();
    if raw_mb <= 0.0 {
        return 0.0;
    }

    let scale = (total_mb / raw_mb).min(1.0);
    let mut attributed = 0.0;
    for process in amounts {
        if process.name.is_empty() || process.bytes == 0 {
            continue;
        }
        let mb = process.bytes as f64 / (1024.0 * 1024.0) * scale;
        *map.entry(process.name.clone()).or_insert(0.0) += mb;
        attributed += mb;
    }
    attributed.min(total_mb)
}

fn top_map(m: &HashMap<String, f64>, n: usize) -> Vec<RankEntry> {
    let mut v: Vec<_> = m
        .iter()
        .map(|(name, mb)| RankEntry {
            name: name.clone(),
            mb: *mb,
        })
        .collect();
    v.sort_by(|a, b| b.mb.partial_cmp(&a.mb).unwrap_or(std::cmp::Ordering::Equal));
    v.truncate(n);
    v
}

fn trim_map(m: &mut HashMap<String, f64>, keep: usize) -> f64 {
    if m.len() <= keep {
        return 0.0;
    }
    let mut v: Vec<_> = m.iter().map(|(k, v)| (k.clone(), *v)).collect();
    v.sort_by(|a, b| b.1.partial_cmp(&a.1).unwrap_or(std::cmp::Ordering::Equal));
    m.clear();
    let mut dropped = 0.0;
    for (index, (k, val)) in v.into_iter().enumerate() {
        if index >= keep {
            dropped += val;
            continue;
        }
        m.insert(k, val);
    }
    dropped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_never_exceeds_process_logical_io() {
        let mut map = HashMap::new();
        let rates = vec![("edge".into(), 1.0), ("webview".into(), 0.5)];

        let attributed = attribute_disk_capped(&mut map, &rates, 10.0, 2.0);

        assert!((attributed - 3.0).abs() < 1e-9);
        assert!((map["edge"] - 2.0).abs() < 1e-9);
        assert!((map["webview"] - 1.0).abs() < 1e-9);
    }

    #[test]
    fn fallback_never_exceeds_physical_disk_total() {
        let mut map = HashMap::new();
        let rates = vec![("edge".into(), 8.0), ("other".into(), 2.0)];

        let attributed = attribute_disk_capped(&mut map, &rates, 5.0, 1.0);

        assert!((attributed - 5.0).abs() < 1e-9);
        assert!((map["edge"] - 4.0).abs() < 1e-9);
        assert!((map["other"] - 1.0).abs() < 1e-9);
    }

    #[test]
    fn trimmed_totals_become_unattributed() {
        let mut map = HashMap::from([("large".to_string(), 5.0), ("small".to_string(), 1.0)]);

        let dropped = trim_map(&mut map, 1);

        assert_eq!(map.len(), 1);
        assert_eq!(map["large"], 5.0);
        assert_eq!(dropped, 1.0);
    }

    fn bucket(start_unix: i64, name: &str, write_mb: f64, read_mb: f64) -> RankBucket {
        RankBucket {
            start_unix,
            disk_w_mb: write_mb,
            disk_r_mb: read_mb,
            procs_w: HashMap::from([(name.to_string(), write_mb)]),
            procs_r: HashMap::from([(name.to_string(), read_mb)]),
            ..Default::default()
        }
    }

    #[test]
    fn recent_window_excludes_buckets_that_ended_before_cutoff() {
        let now = 10_000;
        let old = bucket(now - 7_200, "old", 50.0, 25.0);
        let recent = bucket(now - 300, "recent", 10.0, 5.0);
        let buckets = [old, recent];

        let snapshot = aggregate_recent(buckets.iter(), 3_600, now);

        assert_eq!(snapshot.disk_w_mb, 10.0);
        assert_eq!(snapshot.disk_r_mb, 5.0);
        assert_eq!(snapshot.procs_w.len(), 1);
        assert_eq!(snapshot.procs_w[0].name, "recent");
        assert_eq!(snapshot.window_sec, Some(3_600));
    }

    #[test]
    fn recent_window_includes_current_unfinished_bucket() {
        let now = 10_000;
        let current = bucket(now - 60, "compiler", 12.0, 30.0);

        let snapshot = aggregate_recent(std::iter::once(&current), 3_600, now);

        assert_eq!(snapshot.disk_w_mb, 12.0);
        assert_eq!(snapshot.disk_r_mb, 30.0);
        assert_eq!(snapshot.procs_r[0].name, "compiler");
    }

    #[test]
    fn rank_file_round_trip_keeps_unfinished_bucket() {
        let file = RankFile {
            schema: SCHEMA,
            current_bucket: Some(bucket(9_900, "compiler", 12.0, 30.0)),
            ..Default::default()
        };

        let encoded = serde_json::to_string(&file).unwrap();
        let decoded: RankFile = serde_json::from_str(&encoded).unwrap();

        assert_eq!(decoded.current_bucket.unwrap().procs_r["compiler"], 30.0);
    }
}
